//! `slop gen`: writes the logic of every node, the bench plant model and the
//! state diagrams from the spec.
//!
//! The steps:
//! 1. `quint typecheck` checks the whole system spec.
//! 2. `quint parse --source-map` gives the IR with ids and the source map.
//!    The source map also lists every file of the spec, for the spec hash.
//! 3. `model` reads one module and checks it against the subset.
//! 4. An `Emitter` writes C or Rust files.
//! 5. `dot` draws one diagram per node and one of the system to `out/gen/`.
//!    Git ignores `out/`, so `--check` skips the diagrams. Their golden
//!    copies for tests live in `cli/tests/fixtures/diagrams/`. Only `slop gen`
//!    draws, and a diagram it cannot draw or write is a warning: a diagram
//!    never stops logic generation, `--check`, `slop build` or `slop replay`.

mod c;
mod dot;
pub mod model;
pub mod pins;
pub(crate) mod rust;

use std::error::Error;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{Lang, Project};
use crate::json_out::JsonVerdict;
use crate::quint::Quint;
use model::{Module, SourceMap};

/// One or more committed generated files are missing, stale, or unreadable.
#[derive(Debug)]
pub struct Stale {
    pub items: Vec<String>,
    pub message: String,
}

impl fmt::Display for Stale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for Stale {}

/// Turns a checked module into files. Each file is a name and its content.
pub trait Emitter {
    fn emit(&self, module: &Module, banner: &str) -> Vec<(String, String)>;
}

/// The source of the generator. Its hash is part of the generator version, so
/// a change to any emitter (including `pins.rs`) makes every generated file
/// stale. A test checks that every `.rs` file in this folder is listed.
const GENERATOR_SOURCES: &[&str] = &[
    include_str!("mod.rs"),
    include_str!("model.rs"),
    include_str!("c.rs"),
    include_str!("dot.rs"),
    include_str!("pins.rs"),
    include_str!("rust.rs"),
];

/// `slop <crate version>+<first 12 hex digits of the SHA-256 of the generator source>`.
/// It does not use the git commit: a file generated before a commit would be
/// stale after it.
pub fn version() -> String {
    let mut hasher = Sha256::new();
    for source in GENERATOR_SOURCES {
        hasher.update(source.as_bytes());
    }
    let hash = hex(&hasher.finalize());
    format!("slop {}+{}", env!("CARGO_PKG_VERSION"), &hash[..12])
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// One module to generate and where its files go.
struct Target {
    /// Node name, or `bench`.
    label: String,
    module: String,
    /// Output folder, relative to the project root.
    dir: PathBuf,
    lang: Lang,
    emitter: Box<dyn Emitter>,
    /// A node, not the plant: see `model::load`.
    node: bool,
}

/// The files of one target, before they are written.
#[allow(dead_code)] // Read by `slop replay host` (A7) and `slop build`.
pub struct Rendered {
    /// Node name, or `bench`.
    pub label: String,
    pub module: Module,
    /// Each path is relative to the project root.
    pub files: Vec<(PathBuf, String)>,
    /// The spec hash in the banner of every file.
    pub spec_sha256: String,
}

/// Folder of the diagrams, relative to the project root.
const DIAGRAM_DIR: &str = "out/gen";

/// Everything `slop gen` makes. Diagrams are not in `Rendered::files`: git
/// does not track them, and `slop build` and `slop replay` want logic only.
struct Generated {
    rendered: Vec<Rendered>,
    /// Diagrams, relative to the project root.
    diagrams: Vec<(PathBuf, String)>,
    /// Diagrams that could not be drawn. An old copy would be out of date.
    undrawn: Vec<PathBuf>,
}

struct GenReport {
    files: Vec<String>,
    diagrams: Vec<String>,
}

/// Entry point for `slop gen`.
pub fn run_cli(
    config: Option<&Path>,
    spec_override: Option<&Path>,
    only: Option<&str>,
    check: bool,
    json: bool,
) -> Result<()> {
    let mut spec_label = None;
    let result = (|| -> Result<GenReport> {
        let project = Project::load(config)?;
        let spec = project.spec(spec_override)?;
        spec_label = Some(slash(&spec));
        let quint = Quint::find(&project.root)?.with_quiet_stdout(json);
        run_report(&project, &quint, &spec, only, check)
    })();
    if json {
        let mut payload = match &result {
            Ok(report) if check => {
                JsonVerdict::ok("gen", "fresh").field("files", json!(report.files))
            }
            Ok(report) => JsonVerdict::ok("gen", "written")
                .field("files", json!(report.files))
                .field("diagrams", json!(report.diagrams)),
            Err(err) if err.downcast_ref::<Stale>().is_some() => {
                let stale = err.downcast_ref::<Stale>().unwrap();
                JsonVerdict::fail("gen", "stale", err).field("stale", json!(stale.items))
            }
            Err(err) => JsonVerdict::fail("gen", "error", err),
        }
        .spec(spec_label)
        .field("check", json!(check));
        if let Some(node) = only {
            payload = payload.field("node", json!(node));
        }
        payload.print();
    }
    result.map(|_| ())
}

#[allow(dead_code)] // Used by `slop mcp` (D6).
pub fn run(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    only: Option<&str>,
    check: bool,
) -> Result<()> {
    run_report(project, quint, spec, only, check).map(|_| ())
}

fn run_report(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    only: Option<&str>,
    check: bool,
) -> Result<GenReport> {
    let generated = generate(project, quint, spec, only, !check)?;
    let logic_files: Vec<_> = generated
        .rendered
        .into_iter()
        .flat_map(|item| item.files)
        .collect();
    let files = logic_files.iter().map(|(p, _)| slash(p)).collect();
    if check {
        check_files(&project.root, &logic_files)?;
        return Ok(GenReport {
            files,
            diagrams: Vec::new(),
        });
    }
    write_files(&project.root, &logic_files)?;
    for path in &generated.undrawn {
        let full = project.root.join(path);
        if full.exists()
            && let Err(err) = fs::remove_file(&full)
        {
            eprintln!(
                "slop: warning: cannot remove the old {}: {err}",
                full.display()
            );
        }
    }
    let diagrams = match write_files(&project.root, &generated.diagrams) {
        Ok(()) => generated.diagrams.iter().map(|(p, _)| slash(p)).collect(),
        Err(err) => {
            eprintln!("slop: warning: cannot write the diagrams: {err:#}");
            Vec::new()
        }
    };
    Ok(GenReport { files, diagrams })
}

/// Generates the files of every target, or of `only`, without writing them.
#[allow(dead_code)] // Used by `slop replay host` in A7.
pub fn render(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    only: Option<&str>,
) -> Result<Vec<Rendered>> {
    Ok(generate(project, quint, spec, only, false)?.rendered)
}

/// Renders the logic of every target, or of `only`, and draws diagrams if `draw`.
fn generate(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    only: Option<&str>,
    draw: bool,
) -> Result<Generated> {
    let targets = targets(project, only)?;

    quint.typecheck_once(spec)?;
    let (ir_text, map_text) = quint.parse_texts(spec)?;
    let json = |text: &str, what: &str| -> Result<Value> {
        serde_json::from_str(text)
            .with_context(|| format!("cannot parse the {what} of {}", spec.display()))
    };
    let (ir, map_json) = (json(&ir_text, "IR")?, json(&map_text, "source map")?);

    let root = project
        .root
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", project.root.display()))?;
    let map = SourceMap::from_json(&map_json, |path| relative(&root, Path::new(path)))?;
    let spec_hash = spec_sha256(&root, &map)?;
    let spec_name = slash(spec);
    let gen_version = version();

    let mut rendered = Vec::new();
    let mut diagrams = Vec::new();
    let mut undrawn = Vec::new();
    let mut add_diagram = |name: &str, drawn: Result<String>| {
        let path = project.out_path(&Path::new(DIAGRAM_DIR).join(format!("{name}.dot")));
        match drawn {
            Ok(text) => diagrams.push((path, text)),
            Err(err) => {
                eprintln!(
                    "slop: warning: cannot draw `{name}`, so {} is not written: {err:#}",
                    slash(&path)
                );
                undrawn.push(path);
            }
        }
    };
    for target in targets {
        let module = model::load(&ir, &map, &target.module, target.node)
            .with_context(|| format!("cannot generate `{}`", target.label))?;
        if target.lang == Lang::Rust {
            rust::check(&module).with_context(|| format!("cannot generate `{}`", target.label))?;
        }
        let banner = format!(
            "// Generated by {gen_version} from {spec_name}, module {} in {}, spec sha256 {spec_hash}. Do not edit.",
            module.name, module.file
        );
        if draw && target.node {
            add_diagram(&target.label, dot::node(&module, &target.label, &banner));
        }
        let files = target
            .emitter
            .emit(&module, &banner)
            .into_iter()
            .map(|(name, content)| (project.out_path(&target.dir.join(name)), content))
            .collect();
        rendered.push(Rendered {
            label: target.label,
            module,
            files,
            spec_sha256: spec_hash.clone(),
        });
    }

    // The system diagram needs every node, so `--node` leaves it out.
    if draw && only.is_none() {
        let drawn = main_module(&ir, &map).map(|(name, file)| {
            let banner = format!(
                "// Generated by {gen_version} from {spec_name}, module {name} in {file}, spec sha256 {spec_hash}. Do not edit."
            );
            dot::system(&project.manifest, &name, &ir, &banner)
        });
        add_diagram("system", drawn);
    }
    Ok(Generated {
        rendered,
        diagrams,
        undrawn,
    })
}

/// Name and file of the module that `quint parse` read last: the system
/// module of the spec, which imports all the others.
fn main_module(ir: &Value, map: &SourceMap) -> Result<(String, String)> {
    let module = ir["modules"]
        .as_array()
        .and_then(|modules| modules.last())
        .context("the IR has no modules")?;
    let name = module["name"]
        .as_str()
        .context("a module of the IR has no name")?;
    let file = map
        .loc(module["id"].as_u64().unwrap_or(0))
        .with_context(|| format!("module `{name}` has no source location"))?
        .file;
    Ok((name.to_string(), file))
}

fn targets(project: &Project, only: Option<&str>) -> Result<Vec<Target>> {
    let manifest = &project.manifest;
    let mut targets = Vec::new();
    for node in &manifest.nodes {
        if only.is_some_and(|name| name != node.name) {
            continue;
        }
        let (dir, emitter): (PathBuf, Box<dyn Emitter>) = match node.lang {
            Lang::C => (
                node.project.join("components/logic"),
                Box::new(c::C {
                    prefix: "logic",
                    state_id: true,
                }),
            ),
            Lang::Rust => (node.project.join("src"), Box::new(rust::Rust)),
        };
        targets.push(Target {
            label: node.name.clone(),
            module: node.name.clone(),
            dir,
            lang: node.lang,
            emitter,
            node: true,
        });
    }
    if only.is_none_or(|name| name == "bench") {
        if let Some(bench) = &manifest.bench {
            targets.push(Target {
                label: "bench".to_string(),
                module: bench.module.clone(),
                dir: bench.project.join("components/plant"),
                lang: Lang::C,
                emitter: Box::new(c::C {
                    prefix: "plant",
                    state_id: false,
                }),
                node: false,
            });
        } else if only == Some("bench") {
            bail!("no [bench] table in slop.toml");
        }
    }
    if targets.is_empty() {
        let mut names: Vec<&str> = manifest.nodes.iter().map(|n| n.name.as_str()).collect();
        if manifest.bench.is_some() {
            names.push("bench");
        }
        bail!(
            "no node `{}` in slop.toml. Nodes: {}",
            only.unwrap_or_default(),
            names.join(", ")
        );
    }
    Ok(targets)
}

/// SHA-256 over the lines `<sha256 of file>  <path>`, one per spec file, sorted
/// by path. It is the output of `sha256sum <files> | sha256sum` with the files
/// in that order, so anyone can recompute it.
fn spec_sha256(root: &Path, map: &SourceMap) -> Result<String> {
    let mut paths: Vec<&String> = map.files.values().collect();
    paths.sort();
    paths.dedup();
    let mut listing = String::new();
    for path in paths {
        let bytes = fs::read(root.join(path)).with_context(|| format!("cannot read {path}"))?;
        let _ = writeln!(listing, "{}  {path}", hex(&Sha256::digest(&bytes)));
    }
    Ok(hex(&Sha256::digest(listing.as_bytes())))
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    let path = path
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", path.display()))?;
    let rel = path.strip_prefix(root).map_err(|_| {
        anyhow!(
            "spec file {} lies outside the project {}",
            path.display(),
            root.display()
        )
    })?;
    Ok(slash(rel))
}

/// A path with `/` separators, so the generated files are the same on every OS.
pub fn slash(path: &Path) -> String {
    let mut out = String::new();
    for c in path.components() {
        match c {
            std::path::Component::RootDir => out.push('/'),
            other => {
                if !out.is_empty() && !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(&other.as_os_str().to_string_lossy());
            }
        }
    }
    out
}

fn write_files(root: &Path, files: &[(PathBuf, String)]) -> Result<()> {
    for (path, content) in files {
        let full = root.join(path);
        if fs::read(&full).is_ok_and(|old| old == content.as_bytes()) {
            eprintln!("slop: {} is up to date", slash(path));
            continue;
        }
        if let Some(dir) = full.parent() {
            fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        write_atomic(&full, content.as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))?;
        eprintln!("slop: wrote {}", slash(path));
    }
    Ok(())
}

/// Writes a sibling temporary file, then renames it over `path`. A crash or a
/// full disk leaves either the old file or the new one, never a partial file.
fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(".slop-tmp");
    let temp = path.with_file_name(name);
    let result = fs::write(&temp, content).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub fn check_files(root: &Path, files: &[(PathBuf, String)]) -> Result<()> {
    let mut stale = Vec::new();
    for (path, content) in files {
        match fs::read(root.join(path)) {
            Ok(old) if old == content.as_bytes() => {}
            Ok(_) => stale.push(format!("{} is stale", slash(path))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                stale.push(format!("{} is missing", slash(path)));
            }
            Err(e) => stale.push(format!("cannot read {}: {e}", slash(path))),
        }
    }
    if stale.is_empty() {
        eprintln!("slop: {} generated files are up to date", files.len());
        return Ok(());
    }
    let message = format!("{}. Run `slop gen` and commit the result", stale.join(", "));
    Err(Stale {
        items: stale,
        message,
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_generator_file_is_in_the_version_hash() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/generate");
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "rs") {
                let source = fs::read_to_string(&path).unwrap();
                assert!(
                    GENERATOR_SOURCES.contains(&source.as_str()),
                    "add {} to GENERATOR_SOURCES",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logic.c");
        fs::write(&path, "old").unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["logic.c"]);
    }

    #[test]
    fn check_files_tells_a_read_error_from_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("logic.c")).unwrap();
        let files = [
            (PathBuf::from("logic.c"), String::new()),
            (PathBuf::from("logic.h"), String::new()),
        ];
        let error = check_files(dir.path(), &files).unwrap_err().to_string();
        assert!(error.contains("cannot read logic.c: "), "{error}");
        assert!(error.contains("logic.h is missing"), "{error}");
    }
}
