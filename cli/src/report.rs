//! `slop report sign` and `slop report verify`: Ed25519-signed evidence reports
//! per board, serialized as canonical JSON (sorted keys, no extra whitespace).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{Lang, Project};
use crate::devices::{BoardMap, normalize_mac};
use crate::generate;

const REPORT_VERSION: u32 = 1;
const KEY_DIR_VAR: &str = "SLOP_KEY_DIR";
const PRIVATE_KEY_FILE: &str = "signing.key";
const PUBLIC_KEY_FILE: &str = "signing.pub";

/// Arguments for `slop report sign`.
pub struct SignArgs<'a> {
    pub node: &'a str,
    pub key: Option<&'a Path>,
    pub out: Option<&'a Path>,
    pub chip_id: Option<&'a str>,
    pub traces: &'a [String],
    pub not_tested: &'a [String],
    pub known_risks: &'a [String],
}

/// Test level reached by a trace result.
/// Values match the AGENTS.md test level labels: a result never claims a
/// higher level than it reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestLevel {
    Model,
    Emulator,
    DevBoard,
    MadeBoard,
}

/// Arguments for `slop report verify`.
pub struct VerifyArgs<'a> {
    pub file: Option<&'a Path>,
    pub node: Option<&'a str>,
    pub pubkey: Option<&'a Path>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantResult {
    pub name: String,
    pub result: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofRecord {
    pub backend: String,
    pub spec: String,
    pub invariant: String,
    pub scope: String,
    pub result: String,
    pub beta: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceResult {
    pub id: String,
    pub result: String,
    pub steps: usize,
    pub divergence: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_level: Option<TestLevel>,
}

/// Signed report payload (without the `signature` field).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportPayload {
    pub version: u32,
    pub created_at: String,
    pub node: String,
    pub lang: String,
    pub spec_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_sha256: Option<String>,
    pub logic_sha256: String,
    pub firmware_sha256: String,
    pub firmware_md5: String,
    pub firmware_size: u64,
    pub chip_id: String,
    pub quint_version: String,
    pub idf_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rustc_version: Option<String>,
    pub gen_version: String,
    pub invariants: Vec<InvariantResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof: Option<ProofRecord>,
    pub traces: Vec<TraceResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_tested: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known_risks: Vec<String>,
    pub verdict: String,
    pub key_id: String,
}

/// Complete signed report stored on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedReport {
    #[serde(flatten)]
    pub payload: ReportPayload,
    pub signature: String,
}

/// Minimal view of `out/<node>/manifest.json` written by `slop build`.
#[derive(Debug, Deserialize)]
struct BuildManifestView {
    idf_version: String,
    spec_sha256: String,
    logic_sha256: String,
    #[serde(default)]
    hardware_sha256: Option<String>,
    images: Vec<ImageView>,
}

#[derive(Debug, Deserialize)]
struct ImageView {
    role: String,
    size: u64,
    sha256: String,
    md5: String,
}

/// Entry point for `slop report sign`.
pub fn run_sign(config: Option<&Path>, args: &SignArgs<'_>) -> Result<()> {
    let project = Project::load(config)?;
    let node = project
        .manifest
        .nodes
        .iter()
        .find(|n| n.name == args.node)
        .ok_or_else(|| {
            let names: Vec<&str> = project
                .manifest
                .nodes
                .iter()
                .map(|n| n.name.as_str())
                .collect();
            anyhow!(
                "no node `{}` in slop.toml. Nodes: {}",
                args.node,
                names.join(", ")
            )
        })?;

    let manifest_path = project
        .root
        .join("out")
        .join(&node.name)
        .join("manifest.json");
    let manifest_text = fs::read_to_string(&manifest_path).with_context(|| {
        format!(
            "cannot read {}. Run `slop build {}` first",
            manifest_path.display(),
            node.name
        )
    })?;
    let manifest: BuildManifestView = serde_json::from_str(&manifest_text)
        .with_context(|| format!("invalid {}", manifest_path.display()))?;
    let app_image = manifest
        .images
        .iter()
        .find(|img| img.role == "app")
        .ok_or_else(|| anyhow!("{} has no `app` image", manifest_path.display()))?;

    let chip_id = resolve_chip_id(&project.root, &node.name, args.chip_id)?;
    let gen_version = read_gen_version(&project.root, &node.project, node.lang)?;
    let quint_version = detect_quint_version(&project.root);
    let rustc_version = if node.lang == Lang::Rust {
        Some(detect_rustc_version())
    } else {
        None
    };
    let proof = load_proof(&project.root)?;
    let traces = args
        .traces
        .iter()
        .map(|raw| parse_trace_arg(raw))
        .collect::<Result<Vec<_>>>()?;
    let not_tested = normalize_notes("--not-tested", args.not_tested)?;
    let known_risks = normalize_notes("--known-risk", args.known_risks)?;
    let verdict = compute_verdict(&traces);

    let key_path = resolve_private_key_path(args.key)?;
    ensure_outside_repo(&project.root, &key_path)?;
    let signing_key = load_or_create_signing_key(&key_path)?;
    let verifying_key = signing_key.verifying_key();
    let key_id = key_fingerprint(&verifying_key);

    let payload = ReportPayload {
        version: REPORT_VERSION,
        created_at: rfc3339_now(),
        node: node.name.clone(),
        lang: match node.lang {
            Lang::C => "c".to_string(),
            Lang::Rust => "rust".to_string(),
        },
        spec_sha256: manifest.spec_sha256,
        hardware_sha256: manifest.hardware_sha256,
        logic_sha256: manifest.logic_sha256,
        firmware_sha256: app_image.sha256.clone(),
        firmware_md5: app_image.md5.clone(),
        firmware_size: app_image.size,
        chip_id,
        quint_version,
        idf_version: manifest.idf_version,
        rustc_version,
        gen_version,
        invariants: vec![InvariantResult {
            name: project.manifest.invariant.clone(),
            result: "pass".to_string(),
        }],
        proof,
        traces,
        not_tested,
        known_risks,
        verdict,
        key_id,
    };

    let signed = sign_payload(payload, &signing_key)?;
    let canonical = canonical_json(&serde_json::to_value(&signed)?)?;

    let out_path = match args.out {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => env::current_dir()?.join(p),
        None => project
            .root
            .join("out")
            .join(&node.name)
            .join("report.json"),
    };
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    fs::write(&out_path, format!("{canonical}\n"))
        .with_context(|| format!("cannot write {}", out_path.display()))?;
    eprintln!(
        "slop: signed report for `{}` written to {}",
        node.name,
        out_path.display()
    );
    Ok(())
}

/// Entry point for `slop report verify`.
pub fn run_verify(config: Option<&Path>, args: &VerifyArgs<'_>) -> Result<()> {
    let report_path = match (args.file, args.node) {
        (Some(file), _) => file.to_path_buf(),
        (None, Some(node)) => {
            let project = Project::load(config)?;
            project.root.join("out").join(node).join("report.json")
        }
        (None, None) => bail!("pass a report file path or --node <NODE> to `slop report verify`"),
    };
    let text = fs::read_to_string(&report_path)
        .with_context(|| format!("cannot read {}", report_path.display()))?;
    let verifying_key = load_verifying_key(args.pubkey)?;
    let report = verify_report_json(&text, &verifying_key)?;
    eprintln!(
        "slop: report {} is valid (node `{}`, verdict `{}`, key_id `{}`)",
        report_path.display(),
        report.payload.node,
        report.payload.verdict,
        report.payload.key_id
    );
    Ok(())
}

/// Signs `payload` with `signing_key` over its canonical JSON representation.
pub fn sign_payload(payload: ReportPayload, signing_key: &SigningKey) -> Result<SignedReport> {
    let canonical = canonical_json(&serde_json::to_value(&payload)?)?;
    let sig: Signature = signing_key.sign(canonical.as_bytes());
    Ok(SignedReport {
        payload,
        signature: generate::hex(&sig.to_bytes()),
    })
}

/// Verifies a signed report JSON string against `verifying_key`.
/// Checks format version, key_id match, canonical JSON Ed25519 signature,
/// and verdict consistency.
pub fn verify_report_json(text: &str, verifying_key: &VerifyingKey) -> Result<SignedReport> {
    let raw: Value = serde_json::from_str(text).context("report is not valid JSON")?;
    let mut obj = raw
        .as_object()
        .ok_or_else(|| anyhow!("report must be a JSON object"))?
        .clone();
    let sig_hex = obj
        .remove("signature")
        .and_then(|v| v.as_str().map(str::to_string))
        .ok_or_else(|| anyhow!("report is missing a string `signature` field"))?;

    let report: SignedReport =
        serde_json::from_str(text).context("report does not match the v1 schema")?;
    ensure!(
        report.payload.version == REPORT_VERSION,
        "unsupported report version {} (expected {REPORT_VERSION})",
        report.payload.version
    );

    let expected_key_id = key_fingerprint(verifying_key);
    ensure!(
        report.payload.key_id == expected_key_id,
        "report key_id `{}` does not match public key `{expected_key_id}`",
        report.payload.key_id
    );

    let sig_bytes = decode_hex(&sig_hex).context("invalid hex in `signature`")?;
    let sig_array: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| anyhow!("`signature` must be 64 bytes (128 hex characters)"))?;
    let signature = Signature::from_bytes(&sig_array);

    // Verify over the exact canonical JSON of the received payload object (minus `signature`),
    // so any tampered or injected field invalidates the signature.
    let canonical = canonical_json(&Value::Object(obj))?;
    verifying_key
        .verify_strict(canonical.as_bytes(), &signature)
        .context(
            "Ed25519 signature verification failed (report was modified or signed by another key)",
        )?;

    let expected_verdict = compute_verdict(&report.payload.traces);
    ensure!(
        report.payload.verdict == expected_verdict,
        "report verdict `{}` contradicts traces (expected `{expected_verdict}`)",
        report.payload.verdict
    );

    Ok(report)
}

/// Serializes any JSON value in canonical form: object keys sorted lexicographically,
/// with no extra whitespace.
pub fn canonical_json(value: &Value) -> Result<String> {
    let sorted = sort_json(value);
    serde_json::to_string(&sorted).context("cannot serialize canonical JSON")
}

fn sort_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let ordered: BTreeMap<String, Value> =
                map.iter().map(|(k, v)| (k.clone(), sort_json(v))).collect();
            let mut out = serde_json::Map::new();
            for (k, v) in ordered {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sort_json).collect()),
        other => other.clone(),
    }
}

pub fn key_fingerprint(key: &VerifyingKey) -> String {
    let hash = generate::hex(&Sha256::digest(key.as_bytes()));
    hash[..16].to_string()
}

fn compute_verdict(traces: &[TraceResult]) -> String {
    if !traces.is_empty() && traces.iter().all(|t| t.result == "pass") {
        "pass".to_string()
    } else {
        "fail".to_string()
    }
}

fn parse_test_level(raw: &str) -> Result<TestLevel> {
    match raw {
        "model" => Ok(TestLevel::Model),
        "emulator" => Ok(TestLevel::Emulator),
        "dev_board" => Ok(TestLevel::DevBoard),
        "made_board" => Ok(TestLevel::MadeBoard),
        other => bail!(
            "invalid test level `{other}` (expected model, emulator, dev_board, or made_board)"
        ),
    }
}

fn normalize_notes(flag: &str, items: &[String]) -> Result<Vec<String>> {
    items
        .iter()
        .map(|s| {
            let trimmed = s.trim();
            ensure!(!trimmed.is_empty(), "{flag} value must not be empty");
            Ok(trimmed.to_string())
        })
        .collect()
}

fn parse_trace_arg(raw: &str) -> Result<TraceResult> {
    let parts: Vec<&str> = raw.split(':').collect();
    ensure!(
        (3..=5).contains(&parts.len()),
        "trace `{raw}` must be `<id>:<pass|fail>:<steps>[:<divergence>][:<test_level>]`"
    );
    let id = parts[0].trim();
    ensure!(!id.is_empty(), "trace id must not be empty");
    let result = parts[1].trim();
    ensure!(
        result == "pass" || result == "fail",
        "trace result `{result}` must be `pass` or `fail`"
    );
    let steps: usize = parts[2]
        .trim()
        .parse()
        .with_context(|| format!("invalid trace step count `{}`", parts[2]))?;
    let divergence = if parts.len() >= 4 && !parts[3].trim().is_empty() {
        Some(
            parts[3]
                .trim()
                .parse()
                .with_context(|| format!("invalid trace divergence `{}`", parts[3]))?,
        )
    } else {
        None
    };
    let test_level = if parts.len() == 5 && !parts[4].trim().is_empty() {
        Some(parse_test_level(parts[4].trim())?)
    } else {
        None
    };
    Ok(TraceResult {
        id: id.to_string(),
        result: result.to_string(),
        steps,
        divergence,
        test_level,
    })
}

fn resolve_chip_id(root: &Path, node: &str, override_mac: Option<&str>) -> Result<String> {
    if let Some(mac) = override_mac {
        return normalize_mac(mac)
            .ok_or_else(|| anyhow!("invalid --chip-id `{mac}` (expected AA:BB:CC:DD:EE:FF)"));
    }
    if let Some(map) = BoardMap::load(root)?
        && let Some(entry) = map.entry(node)
        && let Some(mac) = entry.mac.as_deref()
    {
        return Ok(mac.to_string());
    }
    bail!(
        "no chip_id for node `{node}` in out/boards.json. Connect the board with `slop devices` or pass --chip-id <MAC>"
    )
}

fn read_gen_version(root: &Path, project_dir: &Path, lang: Lang) -> Result<String> {
    let logic_path = match lang {
        Lang::C => root.join(project_dir).join("components/logic/logic.h"),
        Lang::Rust => root.join(project_dir).join("src/logic.rs"),
    };
    let text = fs::read_to_string(&logic_path).with_context(|| {
        format!(
            "cannot read generated logic file {}. Run `slop gen` first",
            logic_path.display()
        )
    })?;
    let first = text.lines().next().unwrap_or("");
    let rest = first
        .strip_prefix("// Generated by ")
        .ok_or_else(|| anyhow!("{} has no SLOP generator banner", logic_path.display()))?;
    let version = rest
        .split(" from ")
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "cannot parse generator version from {}",
                logic_path.display()
            )
        })?;
    Ok(version.to_string())
}

fn detect_quint_version(root: &Path) -> String {
    let local = root.join("node_modules/.bin/quint");
    let program = env::var_os("QUINT")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| local.is_file().then_some(local))
        .unwrap_or_else(|| PathBuf::from("quint"));
    Command::new(program)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn detect_rustc_version() -> String {
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn load_proof(root: &Path) -> Result<Option<ProofRecord>> {
    let path = root.join("out/proof.json");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let raw: Value =
        serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))?;
    let result = raw.get("result").and_then(Value::as_str).unwrap_or("");
    if result == "skipped" {
        return Ok(None);
    }
    let proof: ProofRecord = serde_json::from_value(raw)
        .with_context(|| format!("cannot parse proof record in {}", path.display()))?;
    Ok(Some(proof))
}

fn default_key_dir() -> Result<PathBuf> {
    if let Some(dir) = env::var_os(KEY_DIR_VAR).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("slop"));
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(home).join(".config").join("slop"));
    }
    bail!("cannot locate key directory: set {KEY_DIR_VAR}, XDG_CONFIG_HOME, or HOME")
}

fn resolve_private_key_path(override_path: Option<&Path>) -> Result<PathBuf> {
    match override_path {
        Some(p) if p.is_absolute() => Ok(p.to_path_buf()),
        Some(p) => Ok(env::current_dir()?.join(p)),
        None => Ok(default_key_dir()?.join(PRIVATE_KEY_FILE)),
    }
}

/// Refuses a signing key path inside the repository so secrets are never committed.
fn ensure_outside_repo(repo_root: &Path, key_path: &Path) -> Result<()> {
    let root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let candidate = resolve_nonexistent(key_path);
    ensure!(
        !candidate.starts_with(&root),
        "signing key {} must live outside the repository (e.g. ~/.config/slop/signing.key)",
        key_path.display()
    );
    Ok(())
}

/// Lexically normalizes `.`/`..`, canonicalizes the deepest existing ancestor
/// (resolving symlinks like macOS `/var` -> `/private/var`), and re-appends
/// any not-yet-created suffix components.
fn resolve_nonexistent(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(comp);
                }
            }
            other => normalized.push(other),
        }
    }
    let mut suffix = Vec::new();
    let mut cur = normalized.as_path();
    loop {
        if let Ok(canon) = cur.canonicalize() {
            let mut out = canon;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                suffix.push(name.to_os_string());
                cur = parent;
            }
            _ => return normalized,
        }
    }
}

fn load_or_create_signing_key(key_path: &Path) -> Result<SigningKey> {
    if key_path.is_file() {
        let hex_text = fs::read_to_string(key_path)
            .with_context(|| format!("cannot read signing key {}", key_path.display()))?;
        let bytes = decode_hex(hex_text.trim())
            .with_context(|| format!("invalid hex in signing key {}", key_path.display()))?;
        let seed: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("signing key {} must be 32 bytes", key_path.display()))?;
        return Ok(SigningKey::from_bytes(&seed));
    }

    if let Some(parent) = key_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create key directory {}", parent.display()))?;
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| anyhow!("cannot generate random key bytes: {e}"))?;
    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key = signing_key.verifying_key();

    write_secret_file(key_path, &format!("{}\n", generate::hex(&seed)))?;
    let pub_path = public_key_path_for(key_path);
    fs::write(
        &pub_path,
        format!("{}\n", generate::hex(verifying_key.as_bytes())),
    )
    .with_context(|| format!("cannot write public key {}", pub_path.display()))?;
    eprintln!(
        "slop: generated Ed25519 signing key {} (public key: {})",
        key_path.display(),
        pub_path.display()
    );
    Ok(signing_key)
}

fn public_key_path_for(key_path: &Path) -> PathBuf {
    if key_path.extension().is_some_and(|e| e == "key") {
        key_path.with_extension("pub")
    } else {
        let mut name = key_path.as_os_str().to_os_string();
        name.push(".pub");
        PathBuf::from(name)
    }
}

fn write_secret_file(path: &Path, content: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        file.write_all(content.as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, content).with_context(|| format!("cannot write {}", path.display()))?;
    }
    Ok(())
}

fn load_verifying_key(override_path: Option<&Path>) -> Result<VerifyingKey> {
    let pub_path = match override_path {
        Some(p) => p.to_path_buf(),
        None => {
            let dir = default_key_dir()?;
            let pub_candidate = dir.join(PUBLIC_KEY_FILE);
            if pub_candidate.is_file() {
                pub_candidate
            } else {
                let priv_candidate = dir.join(PRIVATE_KEY_FILE);
                if priv_candidate.is_file() {
                    let signing = load_or_create_signing_key(&priv_candidate)?;
                    return Ok(signing.verifying_key());
                }
                bail!(
                    "no public key at {}. Pass --pubkey <FILE> or sign a report first",
                    pub_candidate.display()
                );
            }
        }
    };
    let hex_text = fs::read_to_string(&pub_path)
        .with_context(|| format!("cannot read public key {}", pub_path.display()))?;
    let bytes = decode_hex(hex_text.trim())
        .with_context(|| format!("invalid hex in public key {}", pub_path.display()))?;
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow!("public key {} must be 32 bytes", pub_path.display()))?;
    VerifyingKey::from_bytes(&array)
        .map_err(|e| anyhow!("invalid Ed25519 public key {}: {e}", pub_path.display()))
}

fn decode_hex(input: &str) -> Result<Vec<u8>> {
    ensure!(input.len().is_multiple_of(2), "hex string has odd length");
    let mut out = Vec::with_capacity(input.len() / 2);
    for pair in input.as_bytes().as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => bail!("invalid hex character `{}`", byte as char),
    }
}

/// Current UTC time formatted as RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
fn rfc3339_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Howard Hinnant's algorithm: days since 1970-01-01 -> (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload(key: &VerifyingKey) -> ReportPayload {
        ReportPayload {
            version: REPORT_VERSION,
            created_at: "2026-12-13T19:00:00Z".to_string(),
            node: "controller".to_string(),
            lang: "c".to_string(),
            spec_sha256: "a".repeat(64),
            hardware_sha256: None,
            logic_sha256: "b".repeat(64),
            firmware_sha256: "c".repeat(64),
            firmware_md5: "d".repeat(32),
            firmware_size: 123_456,
            chip_id: "AA:BB:CC:DD:EE:FF".to_string(),
            quint_version: "0.35.0".to_string(),
            idf_version: "v5.5.6".to_string(),
            rustc_version: None,
            gen_version: "slop 0.1.0+123456789abc".to_string(),
            invariants: vec![InvariantResult {
                name: "safe".to_string(),
                result: "pass".to_string(),
            }],
            proof: None,
            traces: vec![TraceResult {
                id: "v1".to_string(),
                result: "pass".to_string(),
                steps: 12,
                divergence: Some(4),
                test_level: Some(TestLevel::DevBoard),
            }],
            not_tested: vec!["OTA power loss".to_string()],
            known_risks: vec!["32-bit now_ms wraps after 24.8 days".to_string()],
            verdict: "pass".to_string(),
            key_id: key_fingerprint(key),
        }
    }

    #[test]
    fn sign_and_verify_accepts_fresh_and_rejects_tampering_or_wrong_key() {
        let sk1 = SigningKey::from_bytes(&[7u8; 32]);
        let vk1 = sk1.verifying_key();
        let sk2 = SigningKey::from_bytes(&[9u8; 32]);
        let vk2 = sk2.verifying_key();

        let signed = sign_payload(sample_payload(&vk1), &sk1).unwrap();
        let json = canonical_json(&serde_json::to_value(&signed).unwrap()).unwrap();

        // Fresh report passes.
        let verified = verify_report_json(&json, &vk1).unwrap();
        assert_eq!(verified.payload.node, "controller");
        assert_eq!(verified.payload.verdict, "pass");

        // Wrong key fails.
        assert!(verify_report_json(&json, &vk2).is_err());

        // Tampered field fails.
        let tampered = json.replace("\"firmware_size\":123456", "\"firmware_size\":123457");
        assert_ne!(tampered, json);
        assert!(verify_report_json(&tampered, &vk1).is_err());
    }

    #[test]
    fn canonical_json_sorts_keys_recursively_without_whitespace() {
        let value = serde_json::json!({
            "z": 1,
            "a": { "d": true, "b": false },
            "m": [{"y": 2, "x": 1}]
        });
        assert_eq!(
            canonical_json(&value).unwrap(),
            r#"{"a":{"b":false,"d":true},"m":[{"x":1,"y":2}],"z":1}"#
        );
    }

    #[test]
    fn refuses_signing_key_inside_repo() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("signing.key");
        assert!(ensure_outside_repo(dir.path(), &inside).is_err());

        // Non-existent nested subdir inside repo must also be refused.
        let nested = dir.path().join("new_dir/sub/signing.key");
        assert!(ensure_outside_repo(dir.path(), &nested).is_err());

        // Traversal back into repo must also be refused.
        let traversal = dir.path().join("sub/../new_dir/signing.key");
        assert!(ensure_outside_repo(dir.path(), &traversal).is_err());

        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("signing.key");
        assert!(ensure_outside_repo(dir.path(), &outside).is_ok());
    }

    #[test]
    fn empty_traces_yield_fail_verdict() {
        assert_eq!(compute_verdict(&[]), "fail");
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_454), (2026, 1, 1));
    }
}
