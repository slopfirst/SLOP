//! `slop build <node|bench>`: builds the fixed ESP-IDF project of one board and
//! copies its images and a manifest to `out/<board>/`.
//!
//! The steps:
//! 1. Find `idf.py` and `IDF_PATH`, so a shell without ESP-IDF fails at once.
//! 2. Take the build lock of the project, so two builds of one project never
//!    run at the same time.
//! 3. Read the banner of the generated logic files and compare its spec hash
//!    with the spec and its imports. A build of stale logic would not match the
//!    spec, so it is refused.
//! 4. `idf.py -C <project> build merge-bin` in the project itself, with a
//!    timeout. Its output goes to stderr line by line and to `build.log`. It
//!    never cleans, so a rebuild after a logic change takes seconds.
//! 5. Check the images named in `build/flasher_args.json` against the merged
//!    image and the partition table, then copy them. `manifest.json` comes last.
//!
//! Steps 4 and 5 write to `out/<board>.tmp/`. Only a build that passes every
//! check replaces `out/<board>/`, so a failure never destroys the last good
//! output. A failed build leaves `build.log` and `errors.json` in
//! `out/<board>.tmp/`.
//!
//! Only C boards build. A Rust node needs the Rust emitter first.
//!
//! Not done: the stale check compares the spec hash in the banner, not the
//! generator version. `slop gen --check` covers the generator.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use md5::Md5;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{Lang, Project, Target, need_target};
use crate::exit::{self, Code};
use crate::proc;

const IDF_BIN: &str = if cfg!(windows) {
    "idf.py.exe"
} else {
    "idf.py"
};
const IDF_HINT: &str = "Run `. ~/esp/esp-idf/export.sh` (ESP-IDF v5.5.6) in this shell first";
/// The merged image, in the build folder. `idf.py merge-bin` writes it there.
const MERGED: &str = "merged.bin";
/// Format version of `manifest.json`.
const MANIFEST_VERSION: u32 = 1;
/// At most this many errors go to `errors.json`.
const MAX_ERRORS: usize = 50;
/// Seconds `idf.py` may run, unless `SLOP_BUILD_TIMEOUT` says otherwise. A
/// first build of a project with LVGL takes a few minutes on a laptop.
const DEFAULT_TIMEOUT_SECS: u64 = 30 * 60;
/// Replaces [`DEFAULT_TIMEOUT_SECS`]: a whole number of seconds, above 0.
const TIMEOUT_VAR: &str = "SLOP_BUILD_TIMEOUT";
/// The lock file, in the build folder of the project. It holds the PID of the build.
const LOCK_FILE: &str = "slop-build.lock";
/// How long idf.py gets between SIGTERM and SIGKILL when it is stopped.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// How `slop build` reports its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Messages on stderr only.
    Text,
    /// One JSON object on stdout too: the manifest, or the failure.
    Json,
}

/// One board to build: a node from slop.toml, or the bench.
#[derive(Debug, PartialEq, Eq)]
pub struct Board {
    pub name: String,
    pub target: Target,
    pub project: PathBuf,
}

/// `out/<board>/manifest.json`, a version 0 interface. The signed report and
/// the app read it, so its format must not change.
#[derive(Debug, Serialize)]
pub struct BuildManifest {
    pub version: u32,
    /// Node name, or `bench`.
    pub node: String,
    pub target: String,
    pub project: String,
    /// `git describe` of ESP-IDF, from `project_description.json`.
    pub idf_version: String,
    /// Hash of the system spec and every file it imports, as in the report.
    pub spec_sha256: String,
    /// Hash of the generated logic files of the board (the plant files for the bench).
    pub logic_sha256: String,
    /// Hash of the board's KiCad schematic and PCB files, when `hardware` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_sha256: Option<String>,
    pub flash: FlashSettings,
    /// Size of the app partition at the app offset, from the partition table.
    pub app_partition_size: u64,
    /// The images in flash order. Exactly one has the role `app`.
    pub images: Vec<Image>,
    /// Every image in one file, flashed at offset 0. esptool-js writes this one.
    pub merged: Image,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashSettings {
    pub flash_mode: String,
    pub flash_size: String,
    pub flash_freq: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Image {
    /// `bootloader`, `partition-table`, `otadata`, `app`, `other` or `merged`.
    pub role: String,
    /// File name in `out/<board>/`.
    pub file: String,
    /// Flash offset in bytes.
    pub offset: u32,
    pub size: u64,
    pub sha256: String,
    pub md5: String,
}

/// The hashes that tie a build to the spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    pub spec_sha256: String,
    pub logic_sha256: String,
    pub hardware_sha256: Option<String>,
}

/// One error from the build log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    pub message: String,
}

/// Where a run failed. It is attached as context, so `--json` can name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The build ran, but its output failed a check. Nothing was replaced.
    Check,
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stage::Check => f.write_str("the build finished, but its output failed a check"),
        }
    }
}

/// A build that ran and failed. `slop` exits with the code of `idf.py`, or
/// with 3 (no verdict) when the timeout or a cancel stopped it.
#[derive(Debug)]
pub struct BuildFailed {
    /// The exit code of `idf.py`. `None` when it was stopped.
    pub code: Option<i32>,
    pub errors: Vec<Diagnostic>,
    /// The last lines of the log, for a failure without a known error line.
    pub tail: Vec<String>,
    pub message: String,
}

impl fmt::Display for BuildFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BuildFailed {}

/// Runs `slop build`.
pub fn command(
    project: &Project,
    spec_override: Option<&Path>,
    name: &str,
    output: Output,
) -> Result<()> {
    // idf.py runs in its own process group so a timeout can kill ninja and the
    // compilers with it. Ctrl-C then reaches only slop, which passes it on.
    // The handler also catches SIGTERM and SIGHUP, so a closed terminal or a
    // kill of slop does not leave idf.py building behind a lock that looks stale.
    proc::manage();
    if let Err(e) = ctrlc::set_handler(|| proc::terminate(STOP_GRACE)) {
        eprintln!(
            "slop: warning: cannot catch Ctrl-C, SIGTERM and SIGHUP ({e}). They may leave \
             idf.py running"
        );
    }
    let result = run(project, spec_override, name);
    if output == Output::Json {
        let object = match &result {
            Ok(manifest) => json!({ "ok": true, "manifest": manifest }),
            Err(err) => failure_json(name, err),
        };
        println!("{object}");
    }
    result.map(|_| ()).map_err(with_exit_code)
}

/// Gives a failed `idf.py` its exit code: the code of `idf.py`, or 3 (no
/// verdict) when it was stopped. Every other error exits 1.
fn with_exit_code(err: anyhow::Error) -> anyhow::Error {
    let Some(failed) = err.downcast_ref::<BuildFailed>() else {
        return err;
    };
    let code = failed
        .code
        .map_or(Code::NoVerdict, |c| Code::from_child(Some(c)));
    exit::error(code, failed.message.clone())
}

/// The `--json` object of a failed run. AGENTS.md documents its shape.
/// The stage at which `slop build` failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FailedStage {
    /// Before idf.py ran: no board, no idf.py, stale logic. Nothing was written.
    Setup,
    /// idf.py failed. The log is in `out/<board>.tmp/`.
    Build,
    /// The build ran, but its output failed a check.
    Check,
}

/// The `--json` report of a failed build.
#[derive(Debug, Serialize)]
pub struct Failure {
    pub ok: bool,
    pub node: String,
    pub stage: FailedStage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
    pub errors: Vec<Diagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<Vec<String>>,
}

pub fn failure(name: &str, err: &anyhow::Error) -> Failure {
    let log = slash(&staging_dir(name).join("build.log"));
    let message_only = |message: String| {
        vec![Diagnostic {
            file: None,
            line: None,
            column: None,
            message,
        }]
    };
    let mut failure = Failure {
        ok: false,
        node: name.to_string(),
        stage: FailedStage::Setup,
        exit_code: None,
        log: None,
        errors: message_only(format!("{err:#}")),
        tail: None,
    };
    if let Some(failed) = err.downcast_ref::<BuildFailed>() {
        failure.stage = FailedStage::Build;
        failure.exit_code = failed.code;
        failure.log = Some(log);
        failure.errors = failed.errors.clone();
        failure.tail = Some(failed.tail.clone());
    } else if err.downcast_ref::<Stage>().is_some() {
        failure.stage = FailedStage::Check;
        failure.log = Some(log);
    }
    failure
}

pub fn failure_json(name: &str, err: &anyhow::Error) -> Value {
    json!(failure(name, err))
}

pub fn run(project: &Project, spec_override: Option<&Path>, name: &str) -> Result<BuildManifest> {
    let board = board(project, name)?;
    let idf = find_idf(env::var_os("PATH"), env::var_os("IDF_PATH"))?;
    let timeout = timeout(env::var_os(TIMEOUT_VAR))?;

    let project_dir = project.root.join(&board.project);
    ensure!(
        project_dir.is_dir(),
        "the project {} of `{name}` does not exist",
        slash(&board.project)
    );
    let _lock = BuildLock::acquire(&project_dir.join("build"))?;

    let spec = project.spec(spec_override)?;
    let sources = fresh_sources(project, &spec, &board)?;

    let staging_rel = staging_dir(name);
    let staging = project.root.join(&staging_rel);
    remove_dir_if_present(&staging)?;
    fs::create_dir_all(&staging)
        .with_context(|| format!("cannot create {}", slash(&staging_rel)))?;

    let started = Instant::now();
    idf_build(&idf, &project_dir, &staging, &staging_rel, timeout)?;
    let seconds = started.elapsed().as_secs_f64();

    let manifest =
        collect(&board, &sources, &project_dir.join("build"), &staging).context(Stage::Check)?;
    let out_rel = out_dir(name);
    publish(&staging, &project.root.join(&out_rel))
        .with_context(|| format!("cannot move {} to {}", slash(&staging_rel), slash(&out_rel)))?;
    print_summary(&manifest, &out_rel, seconds);
    Ok(manifest)
}

/// Reads the generated files of the board, refuses them when their banner names
/// another spec hash, and hashes them.
fn fresh_sources(project: &Project, spec: &Path, board: &Board) -> Result<Sources> {
    let root = &project.root;
    // The hash names each spec file by its path in the project, as `slop gen`
    // does, so the spec must lie inside the project.
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", root.display()))?;
    let spec_full = root
        .join(spec)
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", spec.display()))?;
    let spec_rel = spec_full.strip_prefix(&canonical_root).map_err(|_| {
        anyhow!(
            "spec file {} lies outside the project {}",
            spec_full.display(),
            canonical_root.display()
        )
    })?;
    let spec_sha256 = spec_sha256(&canonical_root, spec_rel)?;
    let name = &board.name;
    let mut files: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for rel in logic_files(board) {
        let bytes = fs::read(root.join(&rel)).with_context(|| {
            format!(
                "cannot read {}. Run `slop gen` to write the logic of `{name}`",
                slash(&rel)
            )
        })?;
        let banner =
            String::from_utf8_lossy(bytes.split(|&b| b == b'\n').next().unwrap_or_default())
                .into_owned();
        match banner_spec_sha256(&banner) {
            Some(hash) if hash == spec_sha256 => {}
            found => bail!(
                "the logic of `{name}` is not up to date, so it is not built: {} was generated \
                 from spec sha256 {}, but {} and its imports hash to {spec_sha256}. Run `slop gen`",
                slash(&rel),
                found.unwrap_or("(none, the first line has no spec hash)"),
                slash(spec_rel)
            ),
        }
        files.push((rel, bytes));
    }
    let hardware_sha256 = project
        .manifest
        .nodes
        .iter()
        .find(|n| n.name == *name)
        .and_then(|n| n.hardware.as_deref())
        .map(|hw_dir| hardware_sha256(root, hw_dir))
        .transpose()?;
    Ok(Sources {
        spec_sha256,
        logic_sha256: listing_sha256(&files),
        hardware_sha256,
    })
}

/// The generated files of a board, relative to the project root: the logic of
/// a C node, or the plant model for the bench.
fn logic_files(board: &Board) -> Vec<PathBuf> {
    let (dir, stem) = if board.name == "bench" {
        ("plant", "plant")
    } else {
        ("logic", "logic")
    };
    ["c", "h"]
        .iter()
        .map(|ext| {
            board
                .project
                .join("components")
                .join(dir)
                .join(format!("{stem}.{ext}"))
        })
        .collect()
}

/// The hash after `spec sha256 ` in the first line of a generated file.
fn banner_spec_sha256(banner: &str) -> Option<&str> {
    let (_, rest) = banner.split_once("spec sha256 ")?;
    let hash = rest.get(..64)?;
    hash.bytes().all(|b| b.is_ascii_hexdigit()).then_some(hash)
}

/// The hash of the system spec and every file it imports: the output of
/// `sha256sum <files> | sha256sum`, with the paths relative to the project root.
fn spec_sha256(root: &Path, spec_rel: &Path) -> Result<String> {
    Ok(listing_sha256(&spec_files(root, spec_rel)?))
}

/// The spec and every file it imports, with paths relative to `root`.
pub fn spec_files(root: &Path, spec_rel: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut queue = vec![normalize(spec_rel)];
    while let Some(rel) = queue.pop() {
        if seen.contains(&rel) {
            continue;
        }
        let text = fs::read_to_string(root.join(&rel))
            .with_context(|| format!("cannot read {}", slash(&rel)))?;
        let dir = rel.parent().unwrap_or(Path::new(""));
        for import in imports(&text) {
            let mut path = dir.join(import);
            if path.extension().is_none() {
                path.set_extension("qnt");
            }
            queue.push(normalize(&path));
        }
        seen.push(rel);
    }
    seen.into_iter()
        .map(|rel| {
            let bytes = fs::read(root.join(&rel))
                .with_context(|| format!("cannot read {}", slash(&rel)))?;
            Ok((rel, bytes))
        })
        .collect()
}

/// The paths in `import ... from "<path>"` and `export ... from "<path>"`.
fn imports(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("import ") || line.starts_with("export "))
        .filter_map(|line| {
            let (_, rest) = line.split_once(" from \"")?;
            rest.split_once('"').map(|(path, _)| path)
        })
        .collect()
}

/// Removes `.` and folds `..` into its parent, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if out.file_name().is_some() => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The hash of the board's KiCad schematic and PCB files, sorted by path.
fn hardware_sha256(root: &Path, hw_dir: &Path) -> Result<String> {
    fn walk(dir: &Path, rel: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) -> Result<()> {
        let entries =
            fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let rel = rel.join(entry.file_name());
            if path.is_dir() {
                walk(&path, &rel, out)?;
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("kicad_sch" | "kicad_pcb")
            ) {
                out.push((rel, read(&path)?));
            }
        }
        Ok(())
    }
    let full = root.join(hw_dir);
    ensure!(
        full.is_dir(),
        "hardware folder {} does not exist",
        slash(hw_dir)
    );
    let mut files = Vec::new();
    walk(&full, hw_dir, &mut files)?;
    ensure!(
        !files.is_empty(),
        "no .kicad_sch or .kicad_pcb files in {}",
        slash(hw_dir)
    );
    Ok(listing_sha256(&files))
}

/// SHA-256 over the lines `<sha256 of file>  <path>`, sorted by path: the output of
/// `sha256sum <files> | sha256sum`, the same scheme as `spec_sha256`.
pub fn listing_sha256(files: &[(PathBuf, Vec<u8>)]) -> String {
    let mut lines: Vec<(String, String)> = files
        .iter()
        .map(|(path, content)| (slash(path), hex(&Sha256::digest(content))))
        .collect();
    lines.sort();
    let listing: String = lines
        .iter()
        .map(|(path, hash)| format!("{hash}  {path}\n"))
        .collect();
    hex(&Sha256::digest(listing.as_bytes()))
}

/// Finds the board called `name`. Fails for a Rust node.
pub fn board(project: &Project, name: &str) -> Result<Board> {
    let manifest = &project.manifest;
    if name == "bench" {
        let Some(bench) = &manifest.bench else {
            bail!("no [bench] table in slop.toml");
        };
        return Ok(Board {
            name: name.to_string(),
            target: need_target(name, bench.target)?,
            project: bench.project.clone(),
        });
    }
    let Some(node) = manifest.nodes.iter().find(|n| n.name == name) else {
        let mut names: Vec<&str> = manifest.nodes.iter().map(|n| n.name.as_str()).collect();
        if manifest.bench.is_some() {
            names.push("bench");
        }
        bail!(
            "no node `{name}` in slop.toml. Boards: {}",
            names.join(", ")
        );
    };
    if node.lang == Lang::Rust {
        bail!(
            "node `{name}` has lang = \"rust\". slop build supports only C nodes for now: \
             Rust nodes need the Rust emitter first"
        );
    }
    Ok(Board {
        name: name.to_string(),
        target: need_target(name, node.target)?,
        project: node.project.clone(),
    })
}

/// Finds `idf.py` on `path_var`. `idf_path` must be set too: the projects read it.
fn find_idf(path_var: Option<OsString>, idf_path: Option<OsString>) -> Result<PathBuf> {
    let found = path_var.and_then(|paths| {
        env::split_paths(&paths)
            // An empty entry means the working directory. Never run an idf.py from there.
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(IDF_BIN))
            .find(|path| path.is_file())
    });
    let Some(idf) = found else {
        bail!("ESP-IDF is not set up: {IDF_BIN} is not on PATH. {IDF_HINT}");
    };
    ensure!(
        idf_path.is_some_and(|v| !v.is_empty()),
        "ESP-IDF is not set up: IDF_PATH is not set. {IDF_HINT}"
    );
    Ok(idf)
}

/// Reads `SLOP_BUILD_TIMEOUT`: whole seconds, above 0.
fn timeout(value: Option<OsString>) -> Result<Duration> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(Duration::from_secs(DEFAULT_TIMEOUT_SECS));
    };
    let text = value.to_string_lossy();
    match text.trim().parse::<u64>() {
        Ok(secs) if secs > 0 => Ok(Duration::from_secs(secs)),
        _ => bail!("{TIMEOUT_VAR} is `{text}`, but it must be a whole number of seconds above 0"),
    }
}

/// The build lock of one project: a file in its build folder that holds the
/// PID of the build. Dropping it removes the file.
#[derive(Debug)]
struct BuildLock {
    path: PathBuf,
    pid: String,
}

impl BuildLock {
    /// Takes the lock in `build_dir`, or refuses when a live process holds it.
    /// A lock left by a process that is gone is removed.
    fn acquire(build_dir: &Path) -> Result<Self> {
        fs::create_dir_all(build_dir)
            .with_context(|| format!("cannot create {}", build_dir.display()))?;
        let path = build_dir.join(LOCK_FILE);
        let pid = std::process::id().to_string();
        // Write the PID to a file of our own, then link it to the lock name. A
        // link fails when the name exists, so only one build gets the lock, and
        // no reader sees a lock without its PID.
        let temp = build_dir.join(format!("{LOCK_FILE}.{pid}"));
        fs::write(&temp, &pid).with_context(|| format!("cannot write {}", temp.display()))?;
        let result = Self::link(&temp, &path, &pid);
        let _ = fs::remove_file(&temp);
        result
    }

    fn link(temp: &Path, path: &Path, pid: &str) -> Result<Self> {
        for _ in 0..3 {
            match fs::hard_link(temp, path) {
                Ok(()) => {
                    return Ok(Self {
                        path: path.to_path_buf(),
                        pid: pid.to_string(),
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("cannot create {}", path.display()));
                }
            }
            let holder = fs::read_to_string(path).unwrap_or_default();
            let holder = holder.trim();
            match holder.parse::<u32>() {
                Ok(other) if process_alive(other) => bail!(
                    "another slop build (PID {other}) is building this project now, so this \
                     build is refused. Wait for it to finish. If no build runs, delete {}",
                    path.display()
                ),
                _ => {
                    eprintln!(
                        "slop: removing the stale build lock {} (PID {} is gone)",
                        path.display(),
                        if holder.is_empty() { "?" } else { holder }
                    );
                    remove_stale_lock(path, holder, pid)?;
                }
            }
        }
        bail!("cannot take the build lock {}", path.display())
    }
}

/// Removes the lock at `path` if it still holds `seen`, the PID of a dead
/// build. Two builds may both find the same stale lock. The lock is renamed
/// aside first, which is atomic, and checked there: if another build took
/// the lock in between, it is linked back, so that build keeps it.
fn remove_stale_lock(path: &Path, seen: &str, own_pid: &str) -> Result<()> {
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".stale.{own_pid}"));
    let aside = PathBuf::from(aside);
    match fs::rename(path, &aside) {
        Ok(()) => {}
        // Another build removed it already.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("cannot move {}", path.display())),
    }
    let held = fs::read_to_string(&aside).unwrap_or_default();
    if held.trim() != seen {
        // A live build's lock: give it back. A link fails if a third build
        // took the name meanwhile; that build holds the lock then.
        let _ = fs::hard_link(&aside, path);
    }
    let _ = fs::remove_file(&aside);
    Ok(())
}

impl Drop for BuildLock {
    fn drop(&mut self) {
        // Remove only our own lock, never one another build took after a stale removal.
        if fs::read_to_string(&self.path).is_ok_and(|held| held.trim() == self.pid) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// True if a process with this PID runs, also one of another user.
#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    use rustix::process::{Pid, test_kill_process};
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return false;
    };
    match test_kill_process(pid) {
        Ok(()) => true,
        Err(e) => e == rustix::io::Errno::PERM,
    }
}

/// Without a way to ask, every holder counts as alive: the lock refuses, and
/// the message names the file to delete.
#[cfg(not(unix))]
fn process_alive(_pid: u32) -> bool {
    true
}

fn idf_build(
    idf: &Path,
    project_dir: &Path,
    staging: &Path,
    staging_rel: &Path,
    timeout: Duration,
) -> Result<()> {
    let log_path = staging.join("build.log");
    let log_rel = slash(&staging_rel.join("build.log"));
    let log = fs::File::create(&log_path).with_context(|| format!("cannot create {log_rel}"))?;
    let args: Vec<OsString> = vec![
        "-C".into(),
        project_dir.into(),
        "build".into(),
        "merge-bin".into(),
        "-o".into(),
        MERGED.into(),
    ];
    let shown: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    eprintln!(
        "slop: idf.py {} (log in {log_rel}, timeout {} s)",
        shown.join(" "),
        timeout.as_secs()
    );
    let (reader, writer) = io::pipe().context("cannot open a pipe for the build output")?;
    let mut command = Command::new(idf);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(writer.try_clone().context("cannot share the build pipe")?)
        .stderr(writer);
    let tee = thread::spawn(move || tee_lines(reader, log));

    // The timer stops the child when the timeout ends first. proc signals its
    // whole process group: idf.py, cmake, ninja and the compilers. SIGTERM
    // first, SIGKILL after STOP_GRACE. A child that succeeded before the timer
    // fired keeps its success: proc reports it as such.
    let timed_out = Arc::new(AtomicBool::new(false));
    let (done, done_rx) = mpsc::channel::<()>();
    let timer = {
        let timed_out = Arc::clone(&timed_out);
        thread::spawn(move || {
            if done_rx.recv_timeout(timeout) == Err(mpsc::RecvTimeoutError::Timeout) {
                timed_out.store(true, Ordering::SeqCst);
                proc::terminate(STOP_GRACE);
            }
        })
    };
    let status = proc::status(&mut command);
    let _ = done.send(());
    let _ = timer.join();
    // The command holds the write ends of the pipe. Close them, or the tee never ends.
    drop(command);
    if let Err(e) = tee.join().unwrap_or(Ok(())) {
        eprintln!("slop: warning: cannot write {log_rel}: {e}");
    }

    let status = match status {
        Ok(status) => status,
        Err(e) if proc::is_cancelled(&e) => {
            let why = if timed_out.load(Ordering::SeqCst) {
                format!(
                    "idf.py did not finish within {} s and was stopped. Set {TIMEOUT_VAR} \
                     to allow more seconds",
                    timeout.as_secs()
                )
            } else {
                "idf.py was cancelled".to_string()
            };
            let why = format!(
                "{why}. A compiler it killed may have left a half-written file in the build \
                 folder: run `idf.py -C {} fullclean` if the next build fails oddly",
                project_dir.display()
            );
            return Err(stopped(why, &log_path, &log_rel, staging_rel));
        }
        Err(e) => return Err(proc::run_error(&e, idf, IDF_HINT)),
    };
    if status.success() {
        return Ok(());
    }

    let text = String::from_utf8_lossy(&fs::read(&log_path).unwrap_or_default()).into_owned();
    let errors = diagnostics(&text);
    let tail = last_lines(&text);
    let errors_rel = slash(&staging_rel.join("errors.json"));
    let report = json!({ "errors": errors, "tail": tail });
    let written = serde_json::to_string_pretty(&report)
        .map_err(io::Error::other)
        .and_then(|text| write_atomic(&staging.join("errors.json"), (text + "\n").as_bytes()));
    if let Err(e) = written {
        // Keep the build error and its exit code. The log still has everything.
        eprintln!("slop: warning: cannot write {errors_rel}: {e}");
    }

    let mut message = format!(
        "idf.py build failed for {}{}. See {errors_rel} and {log_rel}. {} is unchanged",
        project_dir.display(),
        error_count(errors.len()),
        slash(&out_dir_of(staging_rel))
    );
    for error in errors.iter().take(5) {
        message.push_str("\n  ");
        message.push_str(&show(error));
    }
    Err(BuildFailed {
        code: Some(status.code().filter(|&c| c != 0).unwrap_or(1)),
        errors,
        tail,
        message,
    }
    .into())
}

/// Copies each line of the build output to stderr, as it comes, and to the log.
fn tee_lines(reader: impl io::Read, mut log: fs::File) -> io::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut log_result = Ok(());
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            line.push(b'\n');
        }
        // stderr may be closed. The log matters more, so keep reading.
        let _ = io::stderr().lock().write_all(&line);
        if log_result.is_ok() {
            log_result = log.write_all(&line);
        }
    }
    log_result.and_then(|()| log.flush())
}

/// The failure of an `idf.py` run that the timeout or a cancel stopped.
fn stopped(why: String, log_path: &Path, log_rel: &str, staging_rel: &Path) -> anyhow::Error {
    let text = String::from_utf8_lossy(&fs::read(log_path).unwrap_or_default()).into_owned();
    BuildFailed {
        code: None,
        errors: vec![Diagnostic {
            file: None,
            line: None,
            column: None,
            message: why.clone(),
        }],
        tail: last_lines(&text),
        message: format!(
            "{why}. See {log_rel}. {} is unchanged",
            slash(&out_dir_of(staging_rel))
        ),
    }
    .into()
}

/// The last 20 lines of a log.
fn last_lines(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(20)..]
        .iter()
        .map(|l| (*l).to_string())
        .collect()
}

/// `: 1 error`, `: 3 errors`, or nothing when the log shows no known error line.
fn error_count(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => ": 1 error".to_string(),
        MAX_ERRORS => format!(": {MAX_ERRORS} errors or more, the first {MAX_ERRORS} kept"),
        n => format!(": {n} errors"),
    }
}

fn show(d: &Diagnostic) -> String {
    match (&d.file, d.line, d.column) {
        (Some(file), Some(line), Some(col)) => format!("{file}:{line}:{col}: {}", d.message),
        (Some(file), Some(line), None) => format!("{file}:{line}: {}", d.message),
        (Some(file), None, _) => format!("{file}: {}", d.message),
        _ => d.message.clone(),
    }
}

/// The compiler, linker and CMake errors in a build log, in order, without repeats.
pub fn diagnostics(log: &str) -> Vec<Diagnostic> {
    let mut found: Vec<Diagnostic> = Vec::new();
    for line in log.lines().map(str::trim_end) {
        let diagnostic = if let Some((place, message)) = split_compiler_error(line) {
            let (file, line_no, column) = location(place);
            Some(Diagnostic {
                file: Some(file),
                line: line_no,
                column,
                message: message.to_string(),
            })
        } else if line.starts_with("CMake Error")
            || line.contains("undefined reference to")
            || line.contains("will not fit in region `")
            || (line.contains("region `") && line.contains("' overflowed by"))
        {
            Some(Diagnostic {
                file: None,
                line: None,
                column: None,
                message: line.trim().to_string(),
            })
        } else {
            None
        };
        if let Some(d) = diagnostic.filter(|d| !found.contains(d)) {
            found.push(d);
            if found.len() == MAX_ERRORS {
                break;
            }
        }
    }
    found
}

/// Splits `<place>: error: <message>` or `<place>: fatal error: <message>`.
/// The place is a file with a line number, which may hold spaces, or one word such as `collect2`.
fn split_compiler_error(line: &str) -> Option<(&str, &str)> {
    for marker in [": fatal error: ", ": error: "] {
        if let Some(at) = line.find(marker) {
            let place = &line[..at];
            let has_line = location(place).1.is_some();
            if !place.is_empty() && (has_line || !place.contains(' ')) {
                return Some((place, &line[at + marker.len()..]));
            }
        }
    }
    None
}

/// `file:line:col`, `file:line` or `file`.
fn location(place: &str) -> (String, Option<u32>, Option<u32>) {
    let mut parts = place.rsplitn(3, ':');
    let last = parts.next().unwrap_or_default();
    let middle = parts.next();
    let first = parts.next();
    match (
        first,
        middle.and_then(|m| m.parse().ok()),
        last.parse().ok(),
    ) {
        (Some(file), Some(line), Some(col)) => (file.to_string(), Some(line), Some(col)),
        _ => match place.rsplit_once(':') {
            Some((file, line)) if line.parse::<u32>().is_ok() => {
                (file.to_string(), line.parse().ok(), None)
            }
            _ => (place.to_string(), None, None),
        },
    }
}

/// The parts of `build/flasher_args.json` that slop reads.
#[derive(Debug, Deserialize)]
struct FlasherArgs {
    flash_settings: FlashSettings,
    /// Hex offset to a path relative to the build folder.
    flash_files: BTreeMap<String, String>,
    app: Part,
    bootloader: Option<Part>,
    #[serde(rename = "partition-table")]
    partition_table: Part,
    otadata: Option<Part>,
}

#[derive(Debug, Deserialize)]
struct Part {
    offset: String,
    file: String,
}

/// The parts of `build/project_description.json` that slop reads.
#[derive(Debug, Deserialize)]
struct ProjectDescription {
    target: String,
    git_revision: String,
}

/// One image of `flasher_args.json`, before it is copied.
#[derive(Debug, PartialEq, Eq)]
struct FlashFile {
    role: String,
    offset: u32,
    /// Relative to the build folder.
    path: PathBuf,
}

fn parse_offset(text: &str) -> Result<u32> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .ok_or_else(|| anyhow!("flash offset `{text}` is not a hex number"))?;
    u32::from_str_radix(digits, 16)
        .map_err(|_| anyhow!("flash offset `{text}` is not a hex number"))
}

/// A path in flasher_args.json must stay inside the build folder.
fn build_relative(text: &str) -> Result<PathBuf> {
    let path = PathBuf::from(text);
    let inside = !text.is_empty()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    ensure!(
        inside,
        "flasher_args.json names `{text}`, which is not a path inside the build folder"
    );
    Ok(path)
}

/// The images to flash, sorted by offset, each with its role.
fn flash_files(args: &FlasherArgs) -> Result<Vec<FlashFile>> {
    let roles: Vec<(&str, &Part)> = [
        Some(("app", &args.app)),
        args.bootloader.as_ref().map(|p| ("bootloader", p)),
        Some(("partition-table", &args.partition_table)),
        args.otadata.as_ref().map(|p| ("otadata", p)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut files = Vec::new();
    for (offset_text, path) in &args.flash_files {
        let offset = parse_offset(offset_text)?;
        ensure!(
            offset % 0x1000 == 0,
            "flash offset {offset_text} of {path} is not aligned to 4 KB"
        );
        let role = roles
            .iter()
            .find(|(_, part)| part.file == *path && parse_offset(&part.offset).ok() == Some(offset))
            .map_or("other", |(role, _)| role);
        files.push(FlashFile {
            role: role.to_string(),
            offset,
            path: build_relative(path)?,
        });
    }
    files.sort_by_key(|f| f.offset);
    match files.iter().filter(|f| f.role == "app").count() {
        1 => Ok(files),
        0 => bail!("flasher_args.json lists no app image in flash_files"),
        n => bail!("flasher_args.json lists {n} app images in flash_files, expected one"),
    }
}

/// One entry of an ESP-IDF partition table.
#[derive(Debug, PartialEq, Eq)]
struct Partition {
    kind: u8,
    offset: u32,
    size: u32,
}

/// Reads the binary partition table: 32-byte entries that start with the
/// magic 0x50AA. An entry with another magic (the MD5 entry or 0xFFFF) ends it.
fn partitions(bytes: &[u8]) -> Vec<Partition> {
    bytes
        .as_chunks::<32>()
        .0
        .iter()
        .take_while(|e| u16::from_le_bytes([e[0], e[1]]) == 0x50AA)
        .map(|e| Partition {
            kind: e[2],
            offset: u32::from_le_bytes([e[4], e[5], e[6], e[7]]),
            size: u32::from_le_bytes([e[8], e[9], e[10], e[11]]),
        })
        .collect()
}

/// True if the merged image holds `bytes` at `offset`. For the bootloader,
/// esptool may rewrite the flash mode and size (header bytes 2 and 3) and
/// then the appended SHA-256 (the last 32 bytes), so those may differ.
fn merged_holds(merged: &[u8], offset: u32, bytes: &[u8], bootloader: bool) -> bool {
    let start = offset as usize;
    let Some(slice) = merged.get(start..start + bytes.len()) else {
        return false;
    };
    if !bootloader {
        return slice == bytes;
    }
    let digest_start = bytes.len().saturating_sub(32);
    slice
        .iter()
        .zip(bytes)
        .enumerate()
        .all(|(i, (a, b))| a == b || i == 2 || i == 3 || i >= digest_start)
}

/// One image read from the build folder and checked.
struct Loaded {
    role: String,
    name: String,
    offset: u32,
    bytes: Vec<u8>,
}

/// Checks the images of a finished build in `build_dir`, then copies them to
/// `out` and writes `manifest.json` last. It needs no ESP-IDF. When a check
/// fails, it writes nothing.
pub fn collect(
    board: &Board,
    sources: &Sources,
    build_dir: &Path,
    out: &Path,
) -> Result<BuildManifest> {
    let read_json = |name: &str| -> Result<String> {
        let path = build_dir.join(name);
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))
    };
    let description: ProjectDescription =
        serde_json::from_str(&read_json("project_description.json")?)
            .context("cannot parse project_description.json")?;
    ensure!(
        description.target == board.target.to_string(),
        "{} builds for {}, but slop.toml gives target \"{}\" for `{}`. \
         Fix the target in sdkconfig.defaults or in slop.toml",
        slash(&board.project),
        description.target,
        board.target,
        board.name
    );
    let args: FlasherArgs = serde_json::from_str(&read_json("flasher_args.json")?)
        .context("cannot parse flasher_args.json")?;
    let files = flash_files(&args)?;

    // Check everything before anything is written.
    let merged = read(&build_dir.join(MERGED))?;
    let mut loaded: Vec<Loaded> = Vec::new();
    for file in &files {
        let bytes = read(&build_dir.join(&file.path))?;
        let name = file
            .path
            .file_name()
            .context("an image path has no file name")?
            .to_string_lossy()
            .into_owned();
        ensure!(
            loaded.iter().all(|l| l.name != name),
            "two images are called {name}"
        );
        ensure!(
            merged_holds(&merged, file.offset, &bytes, file.role == "bootloader"),
            "the merged image does not hold {name} at {:#x}",
            file.offset
        );
        loaded.push(Loaded {
            role: file.role.clone(),
            name,
            offset: file.offset,
            bytes,
        });
    }
    let app = loaded
        .iter()
        .find(|l| l.role == "app")
        .context("no app image")?;
    let table = loaded
        .iter()
        .find(|l| l.role == "partition-table")
        .context("flasher_args.json lists no partition table")?;
    let slot = partitions(&table.bytes)
        .into_iter()
        .find(|p| p.kind == 0 && p.offset == app.offset)
        .with_context(|| {
            format!(
                "the partition table has no app partition at {:#x}",
                app.offset
            )
        })?;
    ensure!(
        app.bytes.len() as u64 <= u64::from(slot.size),
        "the app is {} bytes, larger than its {} byte partition",
        app.bytes.len(),
        slot.size
    );
    let merged_name = format!("{}_merged.bin", app.name.trim_end_matches(".bin"));

    for l in &loaded {
        fs::write(out.join(&l.name), &l.bytes)
            .with_context(|| format!("cannot write {}", l.name))?;
    }
    fs::write(out.join(&merged_name), &merged)
        .with_context(|| format!("cannot write {merged_name}"))?;

    let manifest = BuildManifest {
        version: MANIFEST_VERSION,
        node: board.name.clone(),
        target: board.target.to_string(),
        project: slash(&board.project),
        idf_version: description.git_revision,
        spec_sha256: sources.spec_sha256.clone(),
        logic_sha256: sources.logic_sha256.clone(),
        hardware_sha256: sources.hardware_sha256.clone(),
        flash: args.flash_settings,
        app_partition_size: u64::from(slot.size),
        merged: image("merged", merged_name, 0, &merged),
        images: loaded
            .iter()
            .map(|l| image(&l.role, l.name.clone(), l.offset, &l.bytes))
            .collect(),
    };
    write_atomic(
        &out.join("manifest.json"),
        (serde_json::to_string_pretty(&manifest)? + "\n").as_bytes(),
    )
    .context("cannot write manifest.json")?;
    Ok(manifest)
}

/// Replaces `out` with `staging`. The old output moves aside first and is
/// removed only after the new one is in place.
fn publish(staging: &Path, out: &Path) -> Result<()> {
    let mut old_name = out.as_os_str().to_owned();
    old_name.push(".old");
    let old = PathBuf::from(old_name);
    remove_dir_if_present(&old)?;
    let had_old = out.exists();
    if had_old {
        fs::rename(out, &old)?;
    }
    if let Err(e) = fs::rename(staging, out) {
        if had_old {
            let _ = fs::rename(&old, out);
        }
        return Err(e.into());
    }
    // The new output is in place. A leftover old copy is only clutter.
    if let Err(e) = remove_dir_if_present(&old) {
        eprintln!("slop: warning: {e:#}");
    }
    Ok(())
}

fn remove_dir_if_present(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("cannot read {}", path.display()))
}

fn image(role: &str, file: String, offset: u32, bytes: &[u8]) -> Image {
    Image {
        role: role.to_string(),
        file,
        offset,
        size: bytes.len() as u64,
        sha256: hex(&Sha256::digest(bytes)),
        md5: hex(&Md5::digest(bytes)),
    }
}

fn print_summary(manifest: &BuildManifest, out: &Path, seconds: f64) {
    eprintln!(
        "slop: built `{}` for {} with ESP-IDF {} in {seconds:.1} s",
        manifest.node, manifest.target, manifest.idf_version
    );
    for image in manifest.images.iter().chain([&manifest.merged]) {
        eprintln!(
            "slop:   {:#08x}  {:>8} B  {:<16} {}",
            image.offset,
            image.size,
            image.role,
            slash(&out.join(&image.file))
        );
    }
    if let Some(app) = manifest.images.iter().find(|i| i.role == "app") {
        let slot = manifest.app_partition_size;
        let free = slot.saturating_sub(app.size) * 100 / slot.max(1);
        eprintln!(
            "slop: app uses {} of {slot} bytes in its slot, {free}% free",
            app.size
        );
    }
    eprintln!(
        "slop: flash {} at 0x0 with esptool-js. Manifest: {}",
        slash(&out.join(&manifest.merged.file)),
        slash(&out.join("manifest.json"))
    );
}

/// Lower-case hex of `bytes`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A path with `/` between its parts on every system, as in the manifest.
fn slash(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// `out/<board>`, relative to the project root.
fn out_dir(name: &str) -> PathBuf {
    Path::new("out").join(name)
}

/// `out/<board>.tmp`: where a build writes until it passes every check.
fn staging_dir(name: &str) -> PathBuf {
    Path::new("out").join(format!("{name}.tmp"))
}

/// `out/<board>` for `out/<board>.tmp`.
fn out_dir_of(staging_rel: &Path) -> PathBuf {
    let name = staging_rel
        .file_name()
        .map(|n| n.to_string_lossy().trim_end_matches(".tmp").to_string())
        .unwrap_or_default();
    staging_rel.with_file_name(name)
}

/// Writes a sibling temporary file, then renames it, so a reader never sees half a file.
pub fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    let temp = path.with_extension("slop-tmp");
    let result = fs::write(&temp, content).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Manifest as SlopToml;

    const FLASHER_ARGS: &str = include_str!("../tests/fixtures/idf_build/flasher_args.json");
    const BUILD_LOG: &str = include_str!("../tests/fixtures/idf_build/failed.log");

    /// A manifest like the demo one, with the nodes this module reads.
    const SLOP_TOML: &str = r#"
spec = "quint/tank_pump/system_v2.qnt"
invariant = "safe"

[[node]]
name = "controller"
id = 3
target = "esp32s3"
lang = "c"
project = "firmware/controller"

[[node]]
name = "tank"
id = 1
target = "esp32c3"
lang = "c"
project = "firmware/tank"

[[node]]
name = "cistern"
id = 2
target = "esp32c3"
lang = "c"
project = "firmware/cistern"

[bench]
id = 4
module = "plant"
target = "esp32s3"
project = "firmware/bench"
"#;

    fn project(toml: &str) -> Project {
        Project {
            root: PathBuf::from("/repo"),
            manifest: SlopToml::parse(toml).unwrap(),
        }
    }

    fn tank() -> Board {
        Board {
            name: "tank".into(),
            target: Target::Esp32c3,
            project: "firmware/tank".into(),
        }
    }

    fn sources() -> Sources {
        Sources {
            spec_sha256: "spec".into(),
            logic_sha256: "logic".into(),
            hardware_sha256: None,
        }
    }

    #[test]
    fn finds_nodes_and_the_bench() {
        let project = project(SLOP_TOML);
        assert_eq!(board(&project, "tank").unwrap(), tank());
        let bench = board(&project, "bench").unwrap();
        assert_eq!(bench.target, Target::Esp32s3);
        assert_eq!(bench.project, Path::new("firmware/bench"));
        let err = board(&project, "pump").unwrap_err().to_string();
        assert!(
            err.contains("Boards: controller, tank, cistern, bench"),
            "{err}"
        );
    }

    #[test]
    fn refuses_a_board_without_a_target() {
        let toml = SLOP_TOML
            .replace("target = \"esp32s3\"\n", "")
            .replace("target = \"esp32c3\"\n", "");
        for name in ["tank", "bench"] {
            let err = board(&project(&toml), name).unwrap_err().to_string();
            let want = format!("`{name}` has no `target` in slop.toml");
            assert!(err.contains(&want), "{err}");
        }
    }

    #[test]
    fn refuses_a_rust_node() {
        let toml = SLOP_TOML.replacen(
            "lang = \"c\"\nproject = \"firmware/tank\"",
            "lang = \"rust\"\nproject = \"firmware/tank\"",
            1,
        );
        let err = board(&project(&toml), "tank").unwrap_err().to_string();
        assert!(err.contains("supports only C nodes"), "{err}");
    }

    #[test]
    fn asks_for_export_sh_without_idf() {
        let dir = tempfile::tempdir().unwrap();
        let err = find_idf(Some(dir.path().into()), Some("/idf".into()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("idf.py is not on PATH") && err.contains("export.sh"),
            "{err}"
        );

        fs::write(dir.path().join(IDF_BIN), "").unwrap();
        let err = find_idf(Some(dir.path().into()), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("IDF_PATH is not set"), "{err}");
        assert_eq!(
            find_idf(Some(dir.path().into()), Some("/idf".into())).unwrap(),
            dir.path().join(IDF_BIN)
        );
    }

    #[test]
    fn hashes_a_listing_sorted_by_path() {
        let h = (PathBuf::from("b/logic.h"), b"h".to_vec());
        let c = (PathBuf::from("b/logic.c"), b"c".to_vec());
        let both = listing_sha256(&[h.clone(), c.clone()]);
        assert_eq!(both, listing_sha256(&[c.clone(), h]));
        // `sha256sum b/logic.c b/logic.h | sha256sum`, with contents "c" and "h".
        let listing = format!(
            "{}  b/logic.c\n{}  b/logic.h\n",
            hex(&Sha256::digest(b"c")),
            hex(&Sha256::digest(b"h"))
        );
        assert_eq!(both, hex(&Sha256::digest(listing.as_bytes())));
        assert_ne!(both, listing_sha256(&[c]));
    }

    #[test]
    fn reads_offsets_and_roles_from_flasher_args() {
        let args: FlasherArgs = serde_json::from_str(FLASHER_ARGS).unwrap();
        let files = flash_files(&args).unwrap();
        let got: Vec<(&str, u32, &str)> = files
            .iter()
            .map(|f| (f.role.as_str(), f.offset, f.path.to_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("bootloader", 0x0, "bootloader/bootloader.bin"),
                (
                    "partition-table",
                    0x8000,
                    "partition_table/partition-table.bin"
                ),
                ("otadata", 0xf000, "ota_data_initial.bin"),
                ("app", 0x20000, "slop_tank.bin"),
            ]
        );
        assert_eq!(args.flash_settings.flash_size, "4MB");
    }

    fn flash_files_error(args: &FlasherArgs) -> String {
        flash_files(args).unwrap_err().to_string()
    }

    fn args_with(from: &str, to: &str) -> FlasherArgs {
        let text = FLASHER_ARGS.replace(from, to);
        assert_ne!(text, FLASHER_ARGS, "`{from}` is not in the fixture");
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn rejects_bad_offsets_and_paths() {
        assert!(parse_offset("20000").is_err());
        assert!(parse_offset("0xzz").is_err());
        assert_eq!(parse_offset("0x8000").unwrap(), 0x8000);
        let args = args_with("\"0xf000\" : \"ota", "\"0xf001\" : \"ota");
        assert!(flash_files_error(&args).contains("not aligned"));
        for bad in ["../../secret.bin", "/etc/passwd"] {
            let args = args_with(
                "\"0xf000\" : \"ota_data_initial.bin\"",
                &format!("\"0xf000\" : \"{bad}\""),
            );
            assert!(
                flash_files_error(&args).contains("not a path inside the build folder"),
                "{bad}"
            );
        }
    }

    #[test]
    fn tells_no_app_image_from_several() {
        let args = args_with("\"0x20000\" : \"slop_tank.bin\",", "");
        assert!(flash_files_error(&args).contains("lists no app image"));
        let mut args: FlasherArgs = serde_json::from_str(FLASHER_ARGS).unwrap();
        args.flash_files
            .insert("0x0020000".into(), "slop_tank.bin".into());
        assert!(flash_files_error(&args).contains("lists 2 app images"));
    }

    fn entry(kind: u8, subtype: u8, offset: u32, size: u32) -> Vec<u8> {
        let mut e = vec![0xAA, 0x50, kind, subtype];
        e.extend(offset.to_le_bytes());
        e.extend(size.to_le_bytes());
        e.resize(32, 0);
        e
    }

    fn table_with(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = entries.concat();
        let mut md5 = vec![0xEB, 0xEB];
        md5.resize(32, 0xFF);
        bytes.extend(md5);
        bytes.resize(0xC00, 0xFF);
        bytes
    }

    fn table() -> Vec<u8> {
        table_with(&[
            entry(1, 2, 0x9000, 0x6000),
            entry(1, 0, 0xf000, 0x2000),
            entry(0, 0x10, 0x20000, 0x1e0000),
            entry(0, 0x11, 0x200000, 0x1e0000),
        ])
    }

    #[test]
    fn reads_the_partition_table_up_to_the_md5_entry() {
        let parts = partitions(&table());
        assert_eq!(parts.len(), 4);
        assert_eq!(
            parts[2],
            Partition {
                kind: 0,
                offset: 0x20000,
                size: 0x1e0000
            }
        );
    }

    /// A build folder like the one `idf.py build merge-bin` leaves, with tiny images.
    fn fake_build(dir: &Path, app: &[u8], table: Vec<u8>) {
        let images: [(&str, u32, Vec<u8>); 4] = [
            ("bootloader/bootloader.bin", 0x0, vec![0xE9; 100]),
            ("partition_table/partition-table.bin", 0x8000, table),
            ("ota_data_initial.bin", 0xf000, vec![0xFF; 0x2000]),
            ("slop_tank.bin", 0x20000, app.to_vec()),
        ];
        let mut merged = Vec::new();
        for (path, offset, bytes) in &images {
            let full = dir.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, bytes).unwrap();
            merged.resize(*offset as usize, 0xFF);
            merged.extend(bytes);
        }
        fs::write(dir.join(MERGED), merged).unwrap();
        fs::write(dir.join("flasher_args.json"), FLASHER_ARGS).unwrap();
        fs::write(
            dir.join("project_description.json"),
            r#"{"target": "esp32c3", "git_revision": "v5.5.6", "app_bin": "slop_tank.bin"}"#,
        )
        .unwrap();
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn copies_images_and_writes_the_manifest() {
        let build = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        fake_build(build.path(), b"app bytes", table());
        let manifest = collect(&tank(), &sources(), build.path(), out.path()).unwrap();

        assert_eq!(
            names(out.path()),
            [
                "bootloader.bin",
                "manifest.json",
                "ota_data_initial.bin",
                "partition-table.bin",
                "slop_tank.bin",
                "slop_tank_merged.bin",
            ]
        );
        let app = &manifest.images[3];
        assert_eq!(
            (app.role.as_str(), app.offset, app.size),
            ("app", 0x20000, 9)
        );
        assert_eq!(app.md5, hex(&Md5::digest(b"app bytes")));
        assert_eq!(app.sha256, hex(&Sha256::digest(b"app bytes")));
        assert_eq!(manifest.app_partition_size, 0x1e0000);
        assert_eq!(manifest.merged.offset, 0);
        assert_eq!(manifest.idf_version, "v5.5.6");

        let written: Value =
            serde_json::from_str(&fs::read_to_string(out.path().join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(written["images"][3]["file"], "slop_tank.bin");
        assert_eq!(written["merged"]["file"], "slop_tank_merged.bin");
        assert_eq!(written["flash"]["flash_mode"], "dio");
        assert_eq!(written["spec_sha256"], "spec");
        assert_eq!(written["logic_sha256"], "logic");
    }

    /// `collect` fails with `expected` and writes nothing.
    fn assert_collect_fails(build: &Path, board: &Board, expected: &str) {
        let out = tempfile::tempdir().unwrap();
        let err = format!(
            "{:#}",
            collect(board, &sources(), build, out.path()).unwrap_err()
        );
        assert!(err.contains(expected), "{err}");
        assert!(names(out.path()).is_empty(), "{:?}", names(out.path()));
    }

    #[test]
    fn rejects_a_merged_image_with_other_app_bytes() {
        let build = tempfile::tempdir().unwrap();
        fake_build(build.path(), b"app bytes", table());
        fs::write(build.path().join("slop_tank.bin"), b"new app!!").unwrap();
        assert_collect_fails(
            build.path(),
            &tank(),
            "does not hold slop_tank.bin at 0x20000",
        );
    }

    #[test]
    fn allows_esptool_to_rewrite_the_bootloader_flash_settings() {
        let boot = [0xE9u8; 100];
        let mut merged = boot.to_vec();
        merged[2] = 0x02;
        merged[3] = 0x2f;
        merged[90] = 0x00;
        assert!(merged_holds(&merged, 0, &boot, true));
        assert!(!merged_holds(&merged, 0, &boot, false));
        merged[10] = 0x00;
        assert!(!merged_holds(&merged, 0, &boot, true));
        assert!(!merged_holds(&merged[..50], 0, &boot, true));
    }

    #[test]
    fn rejects_an_app_larger_than_its_partition() {
        let build = tempfile::tempdir().unwrap();
        let small = table_with(&[entry(0, 0x10, 0x20000, 8)]);
        fake_build(build.path(), b"app bytes", small);
        assert_collect_fails(
            build.path(),
            &tank(),
            "the app is 9 bytes, larger than its 8 byte partition",
        );
    }

    #[test]
    fn rejects_a_table_without_the_app_partition() {
        let build = tempfile::tempdir().unwrap();
        let no_app = table_with(&[
            entry(1, 2, 0x9000, 0x6000),
            entry(0, 0x11, 0x200000, 0x1000),
        ]);
        fake_build(build.path(), b"app bytes", no_app);
        assert_collect_fails(
            build.path(),
            &tank(),
            "the partition table has no app partition at 0x20000",
        );
    }

    #[test]
    fn rejects_a_target_that_differs_from_slop_toml() {
        let build = tempfile::tempdir().unwrap();
        fake_build(build.path(), b"app", table());
        let mut board = tank();
        board.target = Target::Esp32s3;
        assert_collect_fails(
            build.path(),
            &board,
            "builds for esp32c3, but slop.toml gives target \"esp32s3\"",
        );
    }

    #[test]
    fn publish_replaces_the_output_and_keeps_it_on_failure() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("tank");
        let staging = root.path().join("tank.tmp");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("manifest.json"), "old").unwrap();

        // No staging folder: the rename fails, and the old output comes back.
        assert!(publish(&staging, &out).is_err());
        assert_eq!(
            fs::read_to_string(out.join("manifest.json")).unwrap(),
            "old"
        );

        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("manifest.json"), "new").unwrap();
        publish(&staging, &out).unwrap();
        assert_eq!(
            fs::read_to_string(out.join("manifest.json")).unwrap(),
            "new"
        );
        assert_eq!(names(root.path()), ["tank"]);
    }

    #[test]
    fn counts_errors_in_words() {
        assert_eq!(error_count(0), "");
        assert_eq!(error_count(1), ": 1 error");
        assert_eq!(error_count(3), ": 3 errors");
        assert_eq!(
            error_count(MAX_ERRORS),
            ": 50 errors or more, the first 50 kept"
        );
        assert_eq!(out_dir_of(&staging_dir("tank")), Path::new("out/tank"));
    }

    #[test]
    fn names_the_stage_of_a_failure() {
        let setup = failure_json("tank", &anyhow!("no idf"));
        assert_eq!(setup["stage"], "setup");
        assert!(setup.get("log").is_none());
        let check = failure_json("tank", &anyhow!("bad image").context(Stage::Check));
        assert_eq!(check["stage"], "check");
        assert_eq!(check["log"], "out/tank.tmp/build.log");
        let build = failure_json(
            "tank",
            &BuildFailed {
                code: Some(2),
                errors: vec![],
                tail: vec!["x".into()],
                message: "failed".into(),
            }
            .into(),
        );
        assert_eq!(build["stage"], "build");
        assert_eq!(build["exit_code"], 2);
    }

    #[test]
    fn extracts_compiler_linker_and_cmake_errors() {
        let errors = diagnostics(BUILD_LOG);
        let shown: Vec<String> = errors.iter().map(show).collect();
        assert_eq!(
            shown,
            [
                "/repo/firmware/tank/components/logic/logic.c:12:5: 'x' undeclared (first use in this function)",
                "/repo/my firmware/tank/main/main.c:3:10: logic.h: No such file or directory",
                "main.c:20:(.text.app_main+0x8): undefined reference to `logic_step'",
                "/opt/ld: slop_tank.elf section `.iram0.text' will not fit in region `iram0_0_seg'",
                "/opt/ld: region `iram0_0_seg' overflowed by 1024 bytes",
                "collect2: ld returned 1 exit status",
                "CMake Error at CMakeLists.txt:4 (project):",
            ]
        );
        let quiet = "all good\nninja: no work to do.\nsome text: error: in prose\n";
        assert!(diagnostics(quiet).is_empty());
    }

    /// `manifest.json` is a version 0 interface: this pins its exact bytes.
    #[test]
    fn writes_the_manifest_in_the_v0_format() {
        let build = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        fake_build(build.path(), b"app bytes", table());
        collect(&tank(), &sources(), build.path(), out.path()).unwrap();

        let file = |name: &str| fs::read(out.path().join(name)).unwrap();
        let image = |role: &str, name: &str, offset: u32| {
            let bytes = file(name);
            format!(
                "    {{\n      \"role\": \"{role}\",\n      \"file\": \"{name}\",\n      \
                 \"offset\": {offset},\n      \"size\": {},\n      \"sha256\": \"{}\",\n      \
                 \"md5\": \"{}\"\n    }}",
                bytes.len(),
                hex(&Sha256::digest(&bytes)),
                hex(&Md5::digest(&bytes))
            )
        };
        let merged = image("merged", "slop_tank_merged.bin", 0).replace("\n  ", "\n");
        let expected = format!(
            "{{\n  \"version\": 1,\n  \"node\": \"tank\",\n  \"target\": \"esp32c3\",\n  \
             \"project\": \"firmware/tank\",\n  \"idf_version\": \"v5.5.6\",\n  \
             \"spec_sha256\": \"spec\",\n  \"logic_sha256\": \"logic\",\n  \"flash\": {{\n    \
             \"flash_mode\": \"dio\",\n    \"flash_size\": \"4MB\",\n    \"flash_freq\": \"80m\"\n  \
             }},\n  \"app_partition_size\": 1966080,\n  \"images\": [\n{},\n{},\n{},\n{}\n  ],\n  \
             \"merged\": {}\n}}\n",
            image("bootloader", "bootloader.bin", 0),
            image("partition-table", "partition-table.bin", 0x8000),
            image("otadata", "ota_data_initial.bin", 0xf000),
            image("app", "slop_tank.bin", 0x20000),
            merged.trim_start()
        );
        assert_eq!(String::from_utf8(file("manifest.json")).unwrap(), expected);

        // A board with a KiCad project adds `hardware_sha256` after `logic_sha256`.
        let with_hw = Sources {
            hardware_sha256: Some("hw".into()),
            ..sources()
        };
        let out = tempfile::tempdir().unwrap();
        collect(&tank(), &with_hw, build.path(), out.path()).unwrap();
        let text = fs::read_to_string(out.path().join("manifest.json")).unwrap();
        assert!(
            text.contains(
                "\"logic_sha256\": \"logic\",\n  \"hardware_sha256\": \"hw\",\n  \"flash\""
            ),
            "{text}"
        );
    }

    #[test]
    fn writes_the_manifest_last() {
        let build = tempfile::tempdir().unwrap();
        fake_build(build.path(), b"app bytes", table());

        // The app image cannot be written: no manifest may appear.
        let out = tempfile::tempdir().unwrap();
        fs::create_dir(out.path().join("slop_tank.bin")).unwrap();
        let err = format!(
            "{:#}",
            collect(&tank(), &sources(), build.path(), out.path()).unwrap_err()
        );
        assert!(err.contains("cannot write slop_tank.bin"), "{err}");
        assert!(!out.path().join("manifest.json").exists());

        // The merged image cannot be written: still no manifest.
        let out = tempfile::tempdir().unwrap();
        fs::create_dir(out.path().join("slop_tank_merged.bin")).unwrap();
        assert!(collect(&tank(), &sources(), build.path(), out.path()).is_err());
        assert!(!out.path().join("manifest.json").exists());

        // A good run leaves the manifest and no temporary file.
        let out = tempfile::tempdir().unwrap();
        collect(&tank(), &sources(), build.path(), out.path()).unwrap();
        assert!(out.path().join("manifest.json").is_file());
        assert!(!names(out.path()).iter().any(|n| n.ends_with(".slop-tmp")));
    }

    #[test]
    fn refuses_a_second_build_and_removes_a_stale_lock() {
        let dir = tempfile::tempdir().unwrap();
        let build = dir.path().join("build");
        let lock_path = build.join(LOCK_FILE);

        let first = BuildLock::acquire(&build).unwrap();
        assert_eq!(
            fs::read_to_string(&lock_path).unwrap(),
            std::process::id().to_string()
        );
        let err = BuildLock::acquire(&build).unwrap_err().to_string();
        assert!(
            err.contains(&format!(
                "another slop build (PID {}) is building this project now",
                std::process::id()
            )) && err.contains(&lock_path.display().to_string()),
            "{err}"
        );
        drop(first);
        assert!(!lock_path.exists());

        // A lock of a process that is gone is removed, and the build goes on.
        let mut gone = Command::new("true").spawn().unwrap();
        let gone_pid = gone.id();
        gone.wait().unwrap();
        fs::write(&lock_path, gone_pid.to_string()).unwrap();
        let lock = BuildLock::acquire(&build).unwrap();
        assert_eq!(
            fs::read_to_string(&lock_path).unwrap(),
            std::process::id().to_string()
        );

        // Dropping a lock never removes a lock that another build holds now.
        fs::write(&lock_path, "1").unwrap();
        drop(lock);
        assert_eq!(fs::read_to_string(&lock_path).unwrap(), "1");
        assert_eq!(names(&build), [LOCK_FILE]);
    }

    #[test]
    fn a_stale_lock_removal_never_takes_a_lock_another_build_holds() {
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join(LOCK_FILE);

        // Build B saw the stale lock of PID 7, but build A replaced it first.
        fs::write(&lock_path, "8").unwrap();
        remove_stale_lock(&lock_path, "7", "9").unwrap();
        assert_eq!(fs::read_to_string(&lock_path).unwrap(), "8");
        assert_eq!(names(dir.path()), [LOCK_FILE]);

        // The lock is still the stale one: it goes.
        fs::write(&lock_path, "7").unwrap();
        remove_stale_lock(&lock_path, "7", "9").unwrap();
        assert!(names(dir.path()).is_empty());

        // Another build removed it already: nothing to do.
        remove_stale_lock(&lock_path, "7", "9").unwrap();
    }

    #[test]
    fn reads_the_timeout_from_the_environment() {
        assert_eq!(
            timeout(None).unwrap(),
            Duration::from_secs(DEFAULT_TIMEOUT_SECS)
        );
        assert_eq!(timeout(Some("90".into())).unwrap(), Duration::from_secs(90));
        for bad in ["0", "-5", "1.5", "soon"] {
            let err = timeout(Some(bad.into())).unwrap_err().to_string();
            assert!(err.contains("SLOP_BUILD_TIMEOUT"), "{err}");
        }
    }

    /// A fake idf.py that prints a line, starts a grandchild and hangs. The
    /// timeout must kill both and keep the line in the log.
    #[cfg(unix)]
    #[test]
    fn stops_idf_py_and_its_children_at_the_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let idf = dir.path().join(IDF_BIN);
        let grandchild = dir.path().join("grandchild.pid");
        fs::write(
            &idf,
            format!(
                // The group ignores SIGTERM, so only the SIGKILL after the grace ends it.
                "#!/bin/sh\ntrap '' TERM\necho 'fake build started'\nsleep 60 &\necho $! > '{}'\nwait\n",
                grandchild.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&idf, fs::Permissions::from_mode(0o755)).unwrap();
        let staging = dir.path().join("out/tank.tmp");
        fs::create_dir_all(&staging).unwrap();

        let _serial = proc::CANCEL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        struct ResetCancel;
        impl Drop for ResetCancel {
            fn drop(&mut self) {
                proc::begin();
            }
        }
        let _reset = ResetCancel;
        proc::manage();
        proc::begin();
        let started = Instant::now();
        let err = idf_build(
            &idf,
            dir.path(),
            &staging,
            Path::new("out/tank.tmp"),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(20));

        let failed = err.downcast_ref::<BuildFailed>().unwrap();
        assert_eq!(failed.code, None);
        assert!(
            failed.message.contains("did not finish within 1 s")
                && failed.message.contains("SLOP_BUILD_TIMEOUT")
                && failed.message.contains("fullclean"),
            "{}",
            failed.message
        );
        assert_eq!(failed.tail, ["fake build started"]);
        assert_eq!(
            fs::read_to_string(staging.join("build.log")).unwrap(),
            "fake build started\n"
        );
        let json = failure_json("tank", &err);
        assert_eq!(json["stage"], "build");
        assert!(json.get("exit_code").is_none());
        assert_eq!(exit::code(&with_exit_code(err)), Code::NoVerdict);

        // The grandchild in the process group is gone too.
        let pid: u32 = fs::read_to_string(&grandchild)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_alive(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!process_alive(pid), "grandchild {pid} still runs");
    }
}
