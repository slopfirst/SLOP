//! `slop prove`: checks one invariant with Lean through Quint's Veil backend.
//!
//! Every result is beta. The proof is about the model, not the firmware.
//! `slop prove` never installs Lean or Veil: when `quint veil status` says they
//! are missing, it writes a `skipped` record and exits 3 (no verdict).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::build::{listing_sha256, spec_files, write_atomic};
use crate::config::Project;
use crate::exit::{self, Code};
use crate::generate::slash;
use crate::quint::{Quint, VeilMode, VeilOutcome};

/// Where `slop prove` writes its record, relative to the project root.
pub const PROOF_JSON: &str = "out/proof.json";

/// The command line of `slop prove`.
pub struct ProveArgs<'a> {
    pub config: Option<&'a Path>,
    pub spec: Option<&'a Path>,
    pub invariant: Option<&'a str>,
    pub proofs: Option<&'a Path>,
    pub inductive: bool,
    pub synthesize: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofResult {
    Proved,
    NotProved,
    /// Lean/Veil is not installed, so nothing was checked.
    Skipped,
}

/// The content of `out/proof.json`. Field order is the key order: sorted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProofRecord {
    pub backend: &'static str,
    pub beta: bool,
    pub invariant: String,
    pub result: ProofResult,
    pub scope: String,
    pub spec: String,
    /// SHA-256 of the `sha256sum` listing of the spec, its imports and the
    /// Lean proof file if one is used. A report shows a proof of an older spec as stale.
    pub spec_sha256: String,
}

pub fn run(args: &ProveArgs) -> Result<()> {
    let project = Project::load(args.config)?;
    let settings = project.manifest.prove.clone().unwrap_or_default();
    let spec = project.spec(args.spec.or(settings.spec.as_deref()))?;
    let invariant = args
        .invariant
        .map(str::to_owned)
        .or(settings.invariant.clone())
        .unwrap_or_else(|| project.manifest.invariant.clone());
    let toml_proofs = match (&settings.proofs, args.spec) {
        // `[prove] proofs` belongs to `[prove] spec` only: a Lean file for
        // another spec could make a false "proved".
        (Some(proofs), Some(_)) => {
            let paired = settings.spec.as_ref().map(|p| project.root.join(p));
            (spec == project.spec(paired.as_deref())?).then_some(proofs.as_path())
        }
        (proofs, _) => proofs.as_deref(),
    };
    let mode = resolve_mode(args, settings.proofs.is_some(), toml_proofs)?;
    crate::ledger::note_mode(match &mode {
        VeilMode::Proofs(_) => "proofs",
        VeilMode::Inductive => "inductive",
        VeilMode::Synthesize => "synthesize",
    });
    // From here on any error must not leave an old record that looks like this run's.
    crate::quint::remove_if_present(&project.root.join(PROOF_JSON))?;
    let mode = match mode {
        VeilMode::Proofs(path) => VeilMode::Proofs(relative_file(&project.root, &path)?),
        other => other,
    };
    let proofs = match &mode {
        VeilMode::Proofs(path) => Some(path.as_path()),
        _ => None,
    };
    let hash = proof_sha256(&project.root, &spec, proofs)?;
    let scope = proof_scope(&project, &spec, &invariant);
    let record = |result| ProofRecord {
        backend: "veil",
        beta: true,
        invariant: invariant.clone(),
        result,
        scope: scope.clone(),
        spec: slash(&spec),
        spec_sha256: hash.clone(),
    };

    let quint = Quint::find(&project.root)?;
    if !quint.veil_ready()? {
        write_record(&project.root, &record(ProofResult::Skipped))?;
        return Err(exit::error(
            Code::NoVerdict,
            "skipped: Lean/Veil not available, run `pnpm exec quint veil install` \
             (ask the machine owner first)",
        ));
    }

    eprintln!("slop prove (beta): {invariant} in {}", slash(&spec));
    match quint.verify_veil(&spec, &invariant, &mode)? {
        VeilOutcome::Proved => {
            write_record(&project.root, &record(ProofResult::Proved))?;
            println!("proved (beta): {invariant}, {scope}. Wrote {PROOF_JSON}");
            Ok(())
        }
        VeilOutcome::Rejected => {
            write_record(&project.root, &record(ProofResult::NotProved))?;
            Err(exit::error(
                Code::Fail,
                format!("not proved (beta): {invariant}. Wrote {PROOF_JSON}"),
            ))
        }
        VeilOutcome::Failed { code } => Err(no_verdict(code)),
    }
}

/// A Veil tool error or an unsupported spec decides nothing, so it exits 3
/// (no verdict), not 1, which means "not proved". The child's exit code stays
/// in the message.
fn no_verdict(code: Option<i32>) -> anyhow::Error {
    let status = code.map_or_else(|| "no exit code".to_owned(), |c| format!("exit code {c}"));
    exit::error(
        Code::NoVerdict,
        format!(
            "quint verify --backend=veil gave no verdict (tool error or unsupported spec, {status})"
        ),
    )
}

/// At most one of `--proofs`, `--inductive` and `--synthesize`. Without any,
/// `[prove] proofs` is used, and without that the inductive check. A `--spec`
/// other than `[prove] spec` needs an explicit mode when `[prove] proofs` is set.
/// The proof path is returned as given.
fn resolve_mode(
    args: &ProveArgs,
    has_toml_proofs: bool,
    toml_proofs: Option<&Path>,
) -> Result<VeilMode> {
    let chosen = [args.proofs.is_some(), args.inductive, args.synthesize]
        .iter()
        .filter(|on| **on)
        .count();
    if chosen > 1 {
        return Err(exit::error(
            Code::Usage,
            "use at most one of --proofs, --inductive and --synthesize",
        ));
    }
    if args.inductive {
        return Ok(VeilMode::Inductive);
    }
    if args.synthesize {
        return Ok(VeilMode::Synthesize);
    }
    match args.proofs.or(toml_proofs) {
        Some(path) => Ok(VeilMode::Proofs(path.to_path_buf())),
        None if has_toml_proofs => Err(exit::error(
            Code::Usage,
            "[prove] proofs belongs to [prove] spec, not to this --spec: \
             pass --proofs <file> or --inductive",
        )),
        None => Ok(VeilMode::Inductive),
    }
}

/// Resolves a file inside the project to a path relative to its root.
fn relative_file(root: &Path, path: &Path) -> Result<PathBuf> {
    let full = root
        .join(path)
        .canonicalize()
        .with_context(|| format!("proof file {} does not exist", path.display()))?;
    let root = root.canonicalize()?;
    match full.strip_prefix(&root) {
        Ok(rel) => Ok(rel.to_path_buf()),
        Err(_) => bail!("proof file {} is outside the project", path.display()),
    }
}

/// The hash of the spec, every file it imports and the proof file, as
/// `sha256sum <files> | sha256sum` with the files sorted by path.
pub fn proof_sha256(root: &Path, spec: &Path, proofs: Option<&Path>) -> Result<String> {
    let mut files = spec_files(root, spec)?;
    if let Some(proofs) = proofs {
        let bytes = std::fs::read(root.join(proofs))
            .with_context(|| format!("cannot read {}", slash(proofs)))?;
        files.push((proofs.to_path_buf(), bytes));
    }
    Ok(listing_sha256(&files))
}

/// What the proof covers. Only the system spec with its invariant is about the
/// system; a proof wrapper covers one property of one node.
fn proof_scope(project: &Project, spec: &Path, invariant: &str) -> String {
    if spec == project.manifest.spec && invariant == project.manifest.invariant {
        "model of the system invariant only, not the firmware".into()
    } else {
        "model property only, not the system invariant or the firmware".into()
    }
}

/// Writes `out/proof.json` atomically: sorted keys, no extra whitespace.
pub fn write_record(root: &Path, record: &ProofRecord) -> Result<()> {
    let path = root.join(PROOF_JSON);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let mut json = serde_json::to_vec(record)?;
    json.push(b'\n');
    write_atomic(&path, &json).with_context(|| format!("cannot write {PROOF_JSON}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn record(result: ProofResult) -> ProofRecord {
        ProofRecord {
            backend: "veil",
            beta: true,
            invariant: "pump_fresh".into(),
            result,
            scope: "model property only".into(),
            spec: "quint/p.qnt".into(),
            spec_sha256: "ab".into(),
        }
    }

    #[test]
    fn veil_tool_error_exits_no_verdict_not_fail() {
        for child in [Some(1), Some(2), Some(42), None] {
            let err = no_verdict(child);
            assert_eq!(exit::code(&err), Code::NoVerdict, "{child:?}");
            assert_eq!(exit::code(&err).as_u8(), 3);
            assert!(err.to_string().contains("gave no verdict"), "{err}");
        }
        assert!(no_verdict(Some(2)).to_string().contains("exit code 2"));
        assert!(no_verdict(None).to_string().contains("no exit code"));
    }

    #[test]
    fn record_json_has_sorted_keys_and_beta() {
        let json = serde_json::to_string(&record(ProofResult::NotProved)).unwrap();
        assert_eq!(
            json,
            r#"{"backend":"veil","beta":true,"invariant":"pump_fresh","result":"not_proved","scope":"model property only","spec":"quint/p.qnt","spec_sha256":"ab"}"#
        );
        let skipped = serde_json::to_string(&record(ProofResult::Skipped)).unwrap();
        assert!(skipped.contains(r#""result":"skipped""#), "{skipped}");
    }

    #[test]
    fn write_record_replaces_the_file_atomically() {
        let dir = tempfile::tempdir().unwrap();
        write_record(dir.path(), &record(ProofResult::Proved)).unwrap();
        write_record(dir.path(), &record(ProofResult::Skipped)).unwrap();
        let text = std::fs::read_to_string(dir.path().join(PROOF_JSON)).unwrap();
        assert!(text.contains(r#""result":"skipped""#), "{text}");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("out"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("proof.json")]);
    }

    #[test]
    fn hash_covers_spec_imports_and_proof_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("q")).unwrap();
        let wrapper = "module w {\n  import c as C from \"./c\"\n}\n";
        let node = "module c {}\n";
        let lean = "theorem t : True := trivial\n";
        std::fs::write(root.join("q/w.qnt"), wrapper).unwrap();
        std::fs::write(root.join("q/c.qnt"), node).unwrap();
        std::fs::write(root.join("q/w.lean"), lean).unwrap();

        // `sha256sum q/c.qnt q/w.lean q/w.qnt | sha256sum`
        let listing = format!(
            "{}  q/c.qnt\n{}  q/w.lean\n{}  q/w.qnt\n",
            hex(node.as_bytes()),
            hex(lean.as_bytes()),
            hex(wrapper.as_bytes())
        );
        let with_proofs =
            proof_sha256(root, Path::new("q/w.qnt"), Some(Path::new("q/w.lean"))).unwrap();
        assert_eq!(with_proofs, hex(listing.as_bytes()));

        let without = proof_sha256(root, Path::new("q/w.qnt"), None).unwrap();
        assert_ne!(without, with_proofs);

        // A changed proof file changes the hash, so an old proof shows as stale.
        std::fs::write(root.join("q/w.lean"), "theorem t : 1 = 1 := rfl\n").unwrap();
        let changed =
            proof_sha256(root, Path::new("q/w.qnt"), Some(Path::new("q/w.lean"))).unwrap();
        assert_ne!(changed, with_proofs);
    }
}
