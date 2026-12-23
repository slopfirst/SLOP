use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};

use crate::RunArgs;
use crate::config::{Project, QuintSettings};
use crate::exit;
use crate::generate;
use crate::json_out::JsonVerdict;

const BIN: &str = if cfg!(windows) { "quint.cmd" } else { "quint" };
const INSTALL_HINT: &str = "Run `pnpm install` at the repo root, or set QUINT to the quint binary";
pub const TRACE_DIR: &str = "quint/traces";
/// Seed of `slop trace` when nothing sets one: the same spec always gives the same trace.
const TRACE_SEED: u64 = 1;

static QUIET_STDOUT: AtomicBool = AtomicBool::new(false);

/// Redirects forwarded Quint stdout to stderr for the remainder of the process
/// (used by `--json` commands that delegate through helpers like `larp::script`).
pub fn set_quiet_stdout(quiet: bool) {
    QUIET_STDOUT.store(quiet, Ordering::Relaxed);
}

/// The simulator ran to the end, with the verdict the command did not want:
/// `slop check` found a violation, or `slop trace` found none. `slop` exits with 1.
#[derive(Debug)]
pub struct Verdict {
    #[allow(dead_code)] // Read by MCP and future JSON output.
    pub outcome: Outcome,
    pub message: String,
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for Verdict {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Holds,
    Violated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimulateOptions {
    pub settings: QuintSettings,
    pub seed: Option<u64>,
    pub mbt: bool,
    pub verbose: bool,
}

/// How `quint verify --backend=veil` checks an invariant.
/// `--symbolic` is bounded, so it is not a proof and is left out on purpose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VeilMode {
    Inductive,
    Synthesize,
    /// A Lean proof file, relative to the project root or absolute.
    Proofs(PathBuf),
}

/// Outcome of one `quint verify --backend=veil` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VeilOutcome {
    /// Lean checked the property (exit 0).
    Proved,
    /// Lean ran and rejected the property: a counterexample, an unproved goal,
    /// or proofs that Lean could not check or audit.
    Rejected,
    /// Veil refused the spec, could not decide, or hit a tool or setup error.
    Failed { code: Option<i32> },
}

pub struct Quint {
    program: PathBuf,
    root: PathBuf,
    quiet_stdout: bool,
    memo: Mutex<Memo>,
}

/// What this run already asked Quint, keyed by canonical path and spec hash.
#[derive(Default)]
struct Memo {
    typechecked: HashMap<PathBuf, String>,
    parsed: HashMap<PathBuf, (String, (String, String))>,
}

impl Quint {
    /// Finds quint for the project in `root`. Quint runs with `root` as its working directory.
    pub fn find(root: &Path) -> Result<Self> {
        let program = locate(env::var_os("QUINT"), root, env::var_os("PATH"))?;
        Ok(Self {
            program,
            root: root.to_path_buf(),
            quiet_stdout: QUIET_STDOUT.load(Ordering::Relaxed),
            memo: Mutex::default(),
        })
    }

    /// Redirects forwarded Quint stdout to stderr so `--json` stdout stays a
    /// single valid JSON object.
    pub fn with_quiet_stdout(mut self, quiet: bool) -> Self {
        self.quiet_stdout = quiet;
        self
    }

    pub fn typecheck(&self, spec: &Path, verbose: bool) -> Result<()> {
        let key = self.memo_key(spec);
        let args = vec!["typecheck".into(), spec.into()];
        self.run_expect_success(args, verbose, || {
            format!("quint typecheck failed on {}", spec.display())
        })?;
        if let Some((path, hash)) = key {
            self.memo().typechecked.insert(path, hash);
        }
        Ok(())
    }

    /// Canonical path and content hash of `spec` and its imports, or `None` if
    /// any file cannot be read (so Quint runs uncached and reports the error).
    fn memo_key(&self, spec: &Path) -> Option<(PathBuf, String)> {
        let path = self.root.join(spec).canonicalize().ok()?;
        let files = crate::build::spec_files(&self.root, &path).ok()?;
        Some((path, crate::build::listing_sha256(&files)))
    }

    fn memo(&self) -> std::sync::MutexGuard<'_, Memo> {
        self.memo.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Like `typecheck`, but asks Quint once per spec state in this run.
    pub fn typecheck_once(&self, spec: &Path) -> Result<()> {
        if let Some((path, hash)) = self.memo_key(spec)
            && self.memo().typechecked.get(&path) == Some(&hash)
        {
            return Ok(());
        }
        self.typecheck(spec, false)
    }

    /// The IR and the source map of `spec` as JSON text. Asks Quint once per spec state in this run.
    pub fn parse_texts(&self, spec: &Path) -> Result<(String, String)> {
        let key = self.memo_key(spec);
        if let Some((path, hash)) = &key
            && let Some((cached_hash, texts)) = self.memo().parsed.get(path)
            && cached_hash == hash
        {
            return Ok(texts.clone());
        }
        // A fresh private folder, removed on drop: a shared path could be planted.
        let scratch = tempfile::tempdir().context("cannot create a temporary folder")?;
        let ir_path = scratch.path().join("ir.json");
        let map_path = scratch.path().join("map.json");
        self.parse(spec, &ir_path, &map_path)?;
        let read = |path: &Path| {
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
        };
        let texts = (read(&ir_path)?, read(&map_path)?);
        if let Some((path, hash)) = key {
            self.memo().parsed.insert(path, (hash, texts.clone()));
        }
        Ok(texts)
    }

    /// Writes the IR of `spec` to `ir` and its source map to `map`.
    /// Both paths may be relative to the project root or absolute.
    pub fn parse(&self, spec: &Path, ir: &Path, map: &Path) -> Result<()> {
        let mut out = OsString::from("--out=");
        out.push(ir);
        let mut source_map = OsString::from("--source-map=");
        source_map.push(map);
        let args = vec!["parse".into(), out, source_map, spec.into()];
        self.run_expect_success(args, false, || {
            format!("quint parse failed on {}", spec.display())
        })
    }

    pub fn test(&self, spec: &Path, verbose: bool) -> Result<()> {
        let args = vec!["test".into(), spec.into()];
        self.run_expect_success(args, verbose, || {
            format!("quint test failed on {}", spec.display())
        })
    }

    /// Runs the random simulator. `itf` is relative to the project root (or absolute)
    /// and receives a trace on a violation. Pass `seed: Some(s)` for a reproducible run;
    /// `None` lets Quint run multi-threaded.
    pub fn simulate(
        &self,
        spec: &Path,
        invariant: &str,
        options: SimulateOptions,
        itf: &Path,
    ) -> Result<Outcome> {
        let itf_path = self.root.join(itf);
        remove_if_present(&itf_path)?;
        let mut args: Vec<OsString> = vec![
            "run".into(),
            spec.into(),
            format!("--invariant={invariant}").into(),
            format!("--max-samples={}", options.settings.max_samples).into(),
            format!("--max-steps={}", options.settings.max_steps).into(),
        ];
        if let Some(seed) = options.seed {
            args.push(format!("--seed={seed}").into());
        }
        if options.mbt {
            args.push("--mbt".into());
        }
        let mut out_itf = OsString::from("--out-itf=");
        out_itf.push(itf);
        args.push(out_itf);

        if options.verbose {
            log_command(&args);
        }
        let output = self.run_captured(args)?;
        if output.status.success() {
            if options.verbose {
                self.forward_output(&output);
            }
            Ok(Outcome::Holds)
        } else if itf_path.is_file() && is_invariant_violation(&output.stderr) {
            if options.verbose {
                self.forward_output(&output);
            }
            Ok(Outcome::Violated)
        } else {
            // Do not leave a runtime-error trace behind as if it were a violation.
            let _ = remove_if_present(&itf_path);
            self.forward_output(&output);
            Err(exit::child_failed(
                output.status.code(),
                format!(
                    "quint run failed while checking invariant `{invariant}` on {}",
                    spec.display()
                ),
            ))
        }
    }

    /// True if `quint veil status` says Lean and Veil are installed. Installs nothing.
    pub fn veil_ready(&self) -> Result<bool> {
        let output = self.run_captured(vec!["veil".into(), "status".into()])?;
        Ok(output.status.success())
    }

    /// Runs `quint verify --backend=veil` in a Lean-checked mode and forwards
    /// its output, so the user sees Lean's diagnostics.
    pub fn verify_veil(
        &self,
        spec: &Path,
        invariant: &str,
        mode: &VeilMode,
    ) -> Result<VeilOutcome> {
        let mut args: Vec<OsString> = vec!["verify".into(), spec.into(), "--backend=veil".into()];
        match mode {
            VeilMode::Inductive => args.push(format!("--inductive-invariant={invariant}").into()),
            VeilMode::Synthesize => {
                args.push(format!("--synthesize-invariant={invariant}").into());
            }
            VeilMode::Proofs(proofs) => {
                let mut flag = OsString::from("--proofs=");
                flag.push(proofs);
                args.push(flag);
                args.push(format!("--invariant={invariant}").into());
            }
        }
        log_command(&args);
        let output = self.run_captured(args)?;
        self.forward_output(&output);
        Ok(classify_veil_output(
            output.status.success(),
            output.status.code(),
            &output.stdout,
            &output.stderr,
        ))
    }

    /// Runs bounded exhaustive model checking with `quint verify` (Apalache, needs JDK 21+).
    pub fn verify(
        &self,
        spec: &Path,
        invariant: &str,
        max_steps: u32,
        verbose: bool,
        itf: &Path,
    ) -> Result<Outcome> {
        let itf_path = self.root.join(itf);
        remove_if_present(&itf_path)?;
        let mut out_itf = OsString::from("--out-itf=");
        out_itf.push(itf);
        let args: Vec<OsString> = vec![
            "verify".into(),
            spec.into(),
            format!("--invariant={invariant}").into(),
            format!("--max-steps={max_steps}").into(),
            out_itf,
        ];
        if verbose {
            log_command(&args);
        }
        let output = self.run_captured(args)?;
        if output.status.success() {
            if verbose {
                self.forward_output(&output);
            }
            Ok(Outcome::Holds)
        } else if is_verify_violation(&output.stdout, &output.stderr, &itf_path) {
            if verbose {
                self.forward_output(&output);
            }
            Ok(Outcome::Violated)
        } else {
            let _ = remove_if_present(&itf_path);
            self.forward_output(&output);
            Err(exit::child_failed(
                output.status.code(),
                format!(
                    "quint verify failed while checking invariant `{invariant}` on {} \
                     (Apalache requires JDK 21+)",
                    spec.display()
                ),
            ))
        }
    }

    fn run_expect_success(
        &self,
        args: Vec<OsString>,
        verbose: bool,
        message: impl FnOnce() -> String,
    ) -> Result<()> {
        let (status, captured) = self.run_step(args, verbose)?;
        if status.success() {
            if verbose && let Some(output) = captured {
                self.forward_output(&output);
            }
            return Ok(());
        }
        if let Some(output) = captured {
            self.forward_output(&output);
        }
        Err(exit::child_failed(status.code(), message()))
    }

    fn run_step(&self, args: Vec<OsString>, verbose: bool) -> Result<(ExitStatus, Option<Output>)> {
        if verbose && !self.quiet_stdout {
            let status = self.run_streaming(args)?;
            Ok((status, None))
        } else {
            if verbose {
                log_command(&args);
            }
            let output = self.run_captured(args)?;
            let status = output.status;
            Ok((status, Some(output)))
        }
    }

    fn forward_output(&self, output: &Output) {
        if self.quiet_stdout {
            let _ = io::stderr().write_all(&output.stdout);
            let _ = io::stderr().write_all(&output.stderr);
            let _ = io::stderr().flush();
        } else {
            let _ = io::stdout().write_all(&output.stdout);
            let _ = io::stdout().flush();
            let _ = io::stderr().write_all(&output.stderr);
            let _ = io::stderr().flush();
        }
    }

    fn run_captured(&self, args: Vec<OsString>) -> Result<Output> {
        let mut command = Command::new(&self.program);
        command.args(&args).current_dir(&self.root);
        crate::proc::output(&mut command)
            .map_err(|e| crate::proc::run_error(&e, &self.program, INSTALL_HINT))
    }

    fn run_streaming(&self, args: Vec<OsString>) -> Result<ExitStatus> {
        log_command(&args);
        let mut command = Command::new(&self.program);
        command.args(&args).current_dir(&self.root);
        crate::proc::status(&mut command)
            .map_err(|e| crate::proc::run_error(&e, &self.program, INSTALL_HINT))
    }
}

fn log_command(args: &[OsString]) {
    let shown: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    eprintln!("slop: quint {}", shown.join(" "));
}

fn is_invariant_violation(stderr: &[u8]) -> bool {
    let stderr = String::from_utf8_lossy(stderr);
    stderr.contains("error: Invariant violated") && !stderr.contains("error: Runtime error")
}

fn is_verify_violation(stdout: &[u8], stderr: &[u8], itf_path: &Path) -> bool {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let has_runtime_error = stderr.contains("error: Runtime error");
    let mentions_violation = stderr.contains("error: Invariant violated")
        || stderr.contains("Invariant violated")
        || stdout.contains("Invariant violated")
        || stdout.contains("[violation]");
    !has_runtime_error && (mentions_violation || itf_path.is_file())
}

/// Entry point for `slop check`.
pub fn run_check(
    config: Option<&Path>,
    spec_override: Option<&Path>,
    args: &RunArgs,
    exhaustive: bool,
    verbose: bool,
    json: bool,
) -> Result<()> {
    let mut spec_label = None;
    let mut invariant = None;
    let mut resolved_settings = None;
    let result = (|| -> Result<()> {
        let project = args.project(config)?;
        invariant = Some(project.manifest.invariant.clone());
        let spec = project.spec(spec_override)?;
        spec_label = Some(generate::slash(&spec));
        let quint = Quint::find(&project.root)?.with_quiet_stdout(json);
        let settings = args.settings(project.manifest.quint);
        resolved_settings = Some(settings);
        check_with_mode(&project, &quint, &spec, settings, exhaustive, verbose)
    })();
    if json {
        let mode = if exhaustive { "exhaustive" } else { "simulate" };
        let mut payload = match &result {
            Ok(()) => JsonVerdict::ok("check", "holds"),
            Err(err)
                if err
                    .downcast_ref::<Verdict>()
                    .is_some_and(|v| v.outcome == Outcome::Violated) =>
            {
                JsonVerdict::fail("check", "violated", err)
            }
            Err(err) => JsonVerdict::fail("check", "error", err),
        }
        .spec(spec_label)
        .invariant(invariant)
        .field("mode", serde_json::json!(mode));
        if let Some(settings) = resolved_settings {
            payload = payload.field("max_steps", serde_json::json!(settings.max_steps));
            if !exhaustive {
                payload = payload.field("max_samples", serde_json::json!(settings.max_samples));
            }
        }
        payload.print();
    }
    result
}

/// Runs `typecheck`, optional `test`, and `run --invariant` for one spec.
#[allow(dead_code)]
pub fn check(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    settings: QuintSettings,
    verbose: bool,
) -> Result<()> {
    check_with_mode(project, quint, spec, settings, false, verbose)
}

fn check_with_mode(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    settings: QuintSettings,
    exhaustive: bool,
    verbose: bool,
) -> Result<()> {
    let invariant = &project.manifest.invariant;

    if verbose {
        quint.typecheck(spec, true)?;
    } else {
        quint.typecheck_once(spec)?;
    }
    // Quint accepts more than the generator. Say so now, not after the model is done.
    if let Err(err) = generate::render(project, quint, spec, None) {
        eprintln!("slop: warning: `slop gen` does not accept this spec: {err:#}");
    }
    let text = fs::read_to_string(project.root.join(spec))
        .with_context(|| format!("cannot read {}", spec.display()))?;
    warn_constants_above_budget(&text, settings.max_steps);
    if has_tests(&text) {
        quint.test(spec, verbose)?;
    } else if verbose {
        eprintln!(
            "slop: {} defines no name that ends with `Test`, so quint test is skipped",
            spec.display()
        );
    }

    // A private folder, removed on drop, so no other user can plant the file.
    let scratch = tempfile::tempdir().context("cannot create a temporary folder")?;
    let itf = scratch.path().join("check.itf.json");
    let outcome = if exhaustive {
        quint.verify(spec, invariant, settings.max_steps, verbose, &itf)?
    } else {
        let options = SimulateOptions {
            settings,
            seed: settings.seed,
            mbt: false,
            verbose,
        };
        quint.simulate(spec, invariant, options, &itf)?
    };
    match outcome {
        Outcome::Holds => {
            if exhaustive {
                eprintln!(
                    "slop: invariant `{invariant}` holds on {} (exhaustive up to {} steps via Apalache)",
                    spec.display(),
                    settings.max_steps
                );
            } else {
                eprintln!(
                    "slop: invariant `{invariant}` holds on {} (simulated {} samples, up to {} steps — not a proof)",
                    spec.display(),
                    settings.max_samples,
                    settings.max_steps
                );
            }
            Ok(())
        }
        Outcome::Violated => Err(Verdict {
            outcome: Outcome::Violated,
            message: format!(
                "invariant `{invariant}` is violated on {}. Run `slop trace` with the same spec and invariant to write the trace",
                spec.display()
            ),
        }
        .into()),
    }
}

/// Warns when a step/pulse/cycle/count constant in `spec_text` exceeds `max_steps`,
/// since a bounded check cannot reach that threshold.
fn warn_constants_above_budget(spec_text: &str, max_steps: u32) {
    for (name, value) in step_constants_above_budget(spec_text, max_steps) {
        eprintln!(
            "slop: warning: constant `{name} = {value}` exceeds max_steps ({max_steps}); \
             raise --max-steps or [quint].max_steps to reach it"
        );
    }
}

fn step_constants_above_budget(spec_text: &str, max_steps: u32) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    for line in spec_text.lines() {
        let code = line.split_once("//").map_or(line, |(c, _)| c).trim();
        let Some(rest) = code
            .strip_prefix("pure val ")
            .or_else(|| code.strip_prefix("val "))
        else {
            continue;
        };
        let Some((lhs, rhs)) = rest.split_once('=') else {
            continue;
        };
        let name = lhs.split(':').next().unwrap_or("").trim();
        let upper = name.to_ascii_uppercase();
        if upper.ends_with("_MS") || upper == "MS" {
            continue;
        }
        let is_step_counter = ["PULSE", "TICK", "STEP", "CYCLE", "COUNT"]
            .iter()
            .any(|kw| upper.contains(kw));
        if !is_step_counter {
            continue;
        }
        if let Ok(value) = rhs.trim().parse::<u64>()
            && value > u64::from(max_steps)
        {
            out.push((name.to_string(), value));
        }
    }
    out
}

/// Entry point for `slop trace` (without `--itf`).
pub fn run_trace(
    config: Option<&Path>,
    spec_override: Option<&Path>,
    args: &RunArgs,
    out: Option<&Path>,
) -> Result<()> {
    let project = args.project(config)?;
    let spec = project.spec(spec_override)?;
    let quint = Quint::find(&project.root)?;
    let settings = args.settings(project.manifest.quint);
    let itf = trace_path(&project, &spec, args, out)?;
    let _ = trace(&project, &quint, &spec, settings, Some(&itf))?;
    Ok(())
}

/// Runs seeded simulation with `--mbt`, normalizes `#meta` for byte-for-byte
/// reproducibility, and writes the violating ITF trace.
pub fn trace(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    settings: QuintSettings,
    out: Option<&Path>,
) -> Result<PathBuf> {
    let invariant = &project.manifest.invariant;
    let seed = settings.seed.unwrap_or(TRACE_SEED);
    let itf = match out {
        Some(path) => {
            validate_out_path(path)?;
            path.to_path_buf()
        }
        None => default_trace_path(project, spec)?,
    };
    let itf_abs = project.root.join(&itf);
    if itf_abs.is_dir() {
        anyhow::bail!("trace output {} is a directory", itf.display());
    }

    quint.typecheck(spec, false)?;
    // Stage Quint's raw ITF in a private tempdir so a Hold, error, or `{seq}` in
    // `--out` never leaves empty parent directories or un-normalized files behind.
    let scratch = tempfile::tempdir().context("cannot create a temporary folder")?;
    let raw_itf = scratch.path().join("trace.itf.json");
    let options = SimulateOptions {
        settings,
        seed: Some(seed),
        mbt: true,
        verbose: false,
    };

    match quint.simulate(spec, invariant, options, &raw_itf)? {
        Outcome::Violated => {
            let normalized = normalize_itf(&raw_itf)?;
            if let Some(parent) = itf_abs.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)
                    .with_context(|| format!("cannot create {}", parent.display()))?;
            }
            fs::write(&itf_abs, normalized)
                .with_context(|| format!("cannot write {}", itf.display()))?;
            eprintln!(
                "slop: invariant `{invariant}` is violated (seed {seed}). Trace written to {}",
                itf.display()
            );
            Ok(itf)
        }
        Outcome::Holds => {
            remove_if_present(&itf_abs)?;
            Err(Verdict {
                outcome: Outcome::Holds,
                message: format!(
                    "no violation of `{invariant}` found on {} in {} runs of up to {} steps (seed {seed}), so no trace was written. \
                     Raise --max-samples or --max-steps if the spec should fail",
                    spec.display(),
                    settings.max_samples,
                    settings.max_steps
                ),
            }
            .into())
        }
    }
}

/// Where `slop trace` writes: `--out`, or the default path. A trace of `--invariant` gets
/// its own file, so it never replaces or removes the trace of another invariant.
pub(crate) fn trace_path(
    project: &Project,
    spec: &Path,
    args: &RunArgs,
    out: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = out {
        return resolve_cli_out(&project.root, path);
    }
    let path = default_trace_path(project, spec)?;
    let Some(invariant) = &args.invariant else {
        return Ok(path);
    };
    // The invariant can be any Quint expression.
    let name = invariant.replace(|c: char| !c.is_alphanumeric() && c != '_', "_");
    Ok(path
        .with_extension("")
        .with_extension(format!("{name}.itf.json")))
}

/// `quint/traces/<system folder>/<spec stem>.itf.json`, so two systems never share a file.
pub(crate) fn default_trace_path(project: &Project, spec: &Path) -> Result<PathBuf> {
    let stem = spec
        .file_stem()
        .context("the spec path has no file name")?
        .to_string_lossy();
    let mut dir = project.out_path(Path::new(TRACE_DIR));
    if let Some(folder) = spec.parent().and_then(Path::file_name) {
        dir.push(folder);
    }
    Ok(dir.join(format!("{stem}.itf.json")))
}

pub(crate) fn resolve_cli_out(root: &Path, path: &Path) -> Result<PathBuf> {
    validate_out_path(path)?;
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()?.join(path)
    };
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    Ok(abs
        .strip_prefix(&canonical_root)
        .or_else(|_| abs.strip_prefix(root))
        .map(Path::to_path_buf)
        .unwrap_or(abs))
}

fn validate_out_path(path: &Path) -> Result<()> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        anyhow::bail!("--out path must not be empty");
    }
    let has_trailing_sep = raw
        .to_string_lossy()
        .ends_with(['/', std::path::MAIN_SEPARATOR]);
    if has_trailing_sep || path.file_name().is_none() {
        anyhow::bail!("--out {} must name a file, not a directory", path.display());
    }
    Ok(())
}

/// Strips non-deterministic wall-clock fields (`description`, `timestamp`) from
/// `#meta` so two seeded `slop trace` runs produce byte-for-byte identical files.
fn normalize_itf(path: &Path) -> Result<String> {
    let text =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mut json: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("trace {} is not valid JSON", path.display()))?;
    if let Some(meta) = json
        .get_mut("#meta")
        .and_then(serde_json::Value::as_object_mut)
    {
        meta.remove("description");
        meta.remove("timestamp");
    }
    Ok(serde_json::to_string(&json)? + "\n")
}

/// Order: the QUINT variable, then `node_modules/.bin` in `root` or a parent, then PATH.
fn locate(env_var: Option<OsString>, root: &Path, path_var: Option<OsString>) -> Result<PathBuf> {
    let local = root.ancestors().map(|dir| dir.join("node_modules/.bin"));
    crate::proc::locate(BIN, "QUINT", env_var, local, path_var, INSTALL_HINT)
}

/// True if the spec defines a name that `quint test` runs: one that ends with `Test`.
pub fn has_tests(spec_text: &str) -> bool {
    let stripped: String = spec_text
        .lines()
        .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join("\n");
    let words: Vec<&str> = stripped
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    words.windows(2).any(|pair| {
        matches!(pair[0], "run" | "val" | "def" | "action" | "temporal")
            && pair[1].ends_with("Test")
    })
}

/// Tells a Lean rejection (`not_proved`) apart from a Veil refusal, a missing
/// setup or an undecided run, so `slop prove` writes `not_proved` only when
/// Lean actually checked the property and said no.
pub fn classify_veil_output(
    success: bool,
    code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> VeilOutcome {
    if success {
        return VeilOutcome::Proved;
    }
    let mut combined = String::from_utf8_lossy(stdout).into_owned();
    combined.push('\n');
    combined.push_str(&String::from_utf8_lossy(stderr));

    // The markers are not yet checked against a real Veil run (quint 0.35.0,
    // Lean not installed here). Check them on the first Lean run.

    // Lean ran on the property and did not accept it. Checked first, so a
    // rejection never turns into a tool error.
    const REJECTION_MARKERS: &[&str] = &[
        "Veil could not check the proofs",
        "Veil could not audit the proofs",
        "[violation]",
        "the inductive invariant fails",
        "Veil found no inductive invariant",
        "is not proved",
    ];
    if REJECTION_MARKERS.iter().any(|m| combined.contains(m)) {
        return VeilOutcome::Rejected;
    }

    // Veil never reached Lean, or Lean could not decide: a tool error, not a
    // verdict. Any other failure is one too; the list names the known cases.
    const REFUSAL_MARKERS: &[&str] = &[
        "Veil could not check the spec",
        "Veil could not decide",
        "quint_module:",
        "Unknown argument", // this quint has no `veil` support
        "the proof file",   // missing --proofs file
        "not installed",
        "loads no spec",
        "loads more than one spec",
        "no frame opened",
    ];
    if REFUSAL_MARKERS.iter().any(|m| combined.contains(m)) {
        return VeilOutcome::Failed { code };
    }
    VeilOutcome::Failed { code }
}

pub fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_trace_path_names_the_system_folder() {
        let project = Project::load(Some(Path::new("../slop.toml"))).unwrap();
        let a = default_trace_path(&project, Path::new("quint/tank_pump/system_v1.qnt")).unwrap();
        let b = default_trace_path(&project, Path::new("quint/bldc/system_v1.qnt")).unwrap();
        assert_eq!(a, Path::new("quint/traces/tank_pump/system_v1.itf.json"));
        assert_ne!(a, b);
    }

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    }

    #[test]
    fn prefers_the_quint_variable() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("my-quint");
        touch(&program);
        touch(&dir.path().join("node_modules/.bin").join(BIN));
        let found = locate(Some(program.clone().into()), dir.path(), None).unwrap();
        assert_eq!(found, program.canonicalize().unwrap());
    }

    #[test]
    fn keeps_a_bare_command_name_in_the_quint_variable() {
        let found = locate(Some("quint-dev".into()), Path::new("/"), None).unwrap();
        assert_eq!(found, Path::new("quint-dev"));
    }

    #[test]
    fn rejects_a_missing_quint_variable_path() {
        let err = locate(Some("./no/such/quint".into()), Path::new("/"), None).unwrap_err();
        assert!(err.to_string().contains("QUINT is set to"), "{err}");
    }

    #[test]
    fn finds_node_modules_in_a_parent_of_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("node_modules/.bin").join(BIN);
        touch(&program);
        let root = dir.path().join("systems/demo");
        fs::create_dir_all(&root).unwrap();
        assert_eq!(locate(None, &root, None).unwrap(), program);
    }

    #[test]
    fn falls_back_to_path() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        touch(&bin.join(BIN));
        let root = dir.path().join("project");
        fs::create_dir_all(&root).unwrap();
        let path_var = env::join_paths([dir.path().join("empty"), bin.clone()]).unwrap();
        assert_eq!(locate(None, &root, Some(path_var)).unwrap(), bin.join(BIN));
    }

    #[test]
    fn tells_the_user_to_install_quint() {
        let dir = tempfile::tempdir().unwrap();
        let err = locate(None, dir.path(), None).unwrap_err().to_string();
        assert!(err.contains("pnpm install"), "{err}");
    }

    #[test]
    fn classifies_veil_output() {
        let classify = |ok: bool, out: &str| classify_veil_output(ok, Some(1), out.as_bytes(), b"");
        assert_eq!(
            classify_veil_output(true, Some(0), b"", b""),
            VeilOutcome::Proved
        );
        for phrase in [
            "error: Veil could not check the proofs in controller_proof_v1.lean",
            "error: Veil could not audit the proofs: sorry in pump_fresh_holds",
            "[violation] pump_fresh",
            "the inductive invariant fails on step",
        ] {
            assert_eq!(classify(false, phrase), VeilOutcome::Rejected, "{phrase}");
        }
        // A rejection phrase on stderr counts too.
        assert_eq!(
            classify_veil_output(false, Some(1), b"", b"Veil could not audit the proofs"),
            VeilOutcome::Rejected
        );
        for phrase in [
            "Veil could not check the spec: nondet over Int set",
            "lean: not installed",
            "Segmentation fault",
            "",
        ] {
            assert_eq!(
                classify(false, phrase),
                VeilOutcome::Failed { code: Some(1) },
                "{phrase}"
            );
        }
        // A rejection wins over any refusal text in the same output.
        assert_eq!(
            classify(
                false,
                "Veil could not check the proofs\nmodule m does not exist"
            ),
            VeilOutcome::Rejected
        );
        assert_eq!(
            classify(false, "the proof file p.lean does not exist"),
            VeilOutcome::Failed { code: Some(1) }
        );
        assert_eq!(
            classify_veil_output(false, None, b"killed", b""),
            VeilOutcome::Failed { code: None }
        );
    }

    #[test]
    fn detects_test_definitions() {
        assert!(has_tests("module m {\n  run initTest = init\n}"));
        assert!(has_tests("pure val sumTest = 1 + 1 == 2"));
        assert!(!has_tests(
            "module m {\n  val safe = x < 3\n  action TestStep = x' = 1\n}"
        ));
        assert!(!has_tests(
            "module m {\n  // run ignoredCommentTest = init\n  val safe = true\n}"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn memo_normalizes_paths_and_invalidates_on_spec_or_import_edit() {
        use std::os::unix::fs::PermissionsExt;

        let _serial = crate::proc::CANCEL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let log = root.join("calls.log");
        let fail_flag = root.join("fail");
        let fake_quint = root.join("fake-quint");
        fs::write(
            &fake_quint,
            format!(
                "#!/bin/sh\n\
                 echo \"$1\" >> '{}'\n\
                 if [ -f '{}' ]; then exit 1; fi\n\
                 if [ \"$1\" = \"parse\" ]; then\n\
                   out=\"\"\n\
                   map=\"\"\n\
                   spec=\"\"\n\
                   for arg in \"$@\"; do\n\
                     case \"$arg\" in\n\
                       --out=*) out=\"${{arg#--out=}}\" ;;\n\
                       --source-map=*) map=\"${{arg#--source-map=}}\" ;;\n\
                       parse) ;;\n\
                       *) spec=\"$arg\" ;;\n\
                     esac\n\
                   done\n\
                   cat \"$spec\" > \"$out\"\n\
                   cat \"$(dirname \"$spec\")/dep.qnt\" > \"$map\"\n\
                 fi\n",
                log.display(),
                fail_flag.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_quint, fs::Permissions::from_mode(0o755)).unwrap();

        let dep = root.join("quint/dep.qnt");
        let spec_abs = root.join("quint/sys.qnt");
        fs::create_dir_all(spec_abs.parent().unwrap()).unwrap();
        fs::write(&dep, "module dep { pure val v = 1 }\n").unwrap();
        fs::write(
            &spec_abs,
            "module sys {\n  import dep as D from \"./dep\"\n}\n",
        )
        .unwrap();

        let quint = Quint {
            program: fake_quint,
            root: root.to_path_buf(),
            quiet_stdout: false,
            memo: Mutex::default(),
        };
        let rel = Path::new("quint/sys.qnt");
        let dot_rel = Path::new("./quint/sys.qnt");
        let canonical = spec_abs.canonicalize().unwrap();
        let calls = || {
            fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>()
        };

        // Failed typecheck is not memoized.
        fs::write(&fail_flag, "").unwrap();
        assert!(quint.typecheck_once(rel).is_err());
        fs::remove_file(&fail_flag).unwrap();
        quint.typecheck_once(rel).unwrap();
        assert_eq!(calls(), vec!["typecheck", "typecheck"]);

        // Relative, dot-relative, and canonical absolute paths share one memo entry.
        quint.typecheck_once(dot_rel).unwrap();
        quint.typecheck_once(&canonical).unwrap();
        let first = quint.parse_texts(rel).unwrap();
        assert_eq!(quint.parse_texts(dot_rel).unwrap(), first);
        assert_eq!(quint.parse_texts(&canonical).unwrap(), first);
        assert_eq!(calls(), vec!["typecheck", "typecheck", "parse"]);

        // Editing the spec invalidates both typecheck and parse memos.
        fs::write(
            &spec_abs,
            "module sys {\n  import dep as D from \"./dep\"\n  pure val x = 2\n}\n",
        )
        .unwrap();
        quint.typecheck_once(rel).unwrap();
        let second = quint.parse_texts(rel).unwrap();
        assert_ne!(second.0, first.0);
        assert_eq!(
            calls(),
            vec!["typecheck", "typecheck", "parse", "typecheck", "parse"]
        );

        // Editing an imported file also invalidates both memos.
        fs::write(&dep, "module dep { pure val v = 2 }\n").unwrap();
        quint.typecheck_once(rel).unwrap();
        let third = quint.parse_texts(rel).unwrap();
        assert_ne!(third.1, second.1);
        assert_eq!(
            calls(),
            vec![
                "typecheck",
                "typecheck",
                "parse",
                "typecheck",
                "parse",
                "typecheck",
                "parse"
            ]
        );
    }
}
