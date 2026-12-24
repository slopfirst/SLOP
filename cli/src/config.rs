use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;

pub const FILE_NAME: &str = "slop.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub spec: PathBuf,
    pub invariant: String,
    /// Folder that holds every output of `slop trace` and `slop gen`.
    #[serde(default)]
    pub out_dir: Option<PathBuf>,
    #[serde(default, rename = "node")]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub bench: Option<Bench>,
    #[serde(default)]
    pub quint: QuintSettings,
    #[serde(default)]
    pub prove: Option<ProveSettings>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProveSettings {
    #[serde(default)]
    pub spec: Option<PathBuf>,
    #[serde(default)]
    pub invariant: Option<String>,
    #[serde(default)]
    pub proofs: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    pub id: u8,
    /// The chip of the board. Only a node that slop builds or flashes needs it.
    #[serde(default)]
    pub target: Option<Target>,
    pub lang: Lang,
    pub project: PathBuf,
    #[serde(default)]
    pub hardware: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bench {
    pub id: u8,
    pub module: String,
    #[serde(default)]
    pub target: Option<Target>,
    pub project: PathBuf,
}

/// The chip of `board`, for a command that cannot work without it.
pub fn need_target(board: &str, target: Option<Target>) -> Result<Target> {
    target.ok_or_else(|| {
        anyhow!(
            "`{board}` has no `target` in slop.toml. \
             Add target = \"esp32s3\" or \"esp32c3\" to build, emulate or flash it"
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct QuintSettings {
    pub max_samples: u32,
    pub max_steps: u32,
    /// `slop check` without one uses a random seed on every core; `slop trace` uses 1.
    pub seed: Option<u64>,
}

impl Default for QuintSettings {
    fn default() -> Self {
        Self {
            max_samples: 10_000,
            max_steps: 100,
            seed: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Esp32s3,
    Esp32c3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    C,
    Rust,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Target::Esp32s3 => "esp32s3",
            Target::Esp32c3 => "esp32c3",
        })
    }
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Self = toml::from_str(text)?;
        manifest.validate()?;
        Ok(manifest)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.invariant.trim().is_empty(),
            "`invariant` must not be empty"
        );
        if let Some(out_dir) = &self.out_dir {
            relative_path("manifest", "out_dir", out_dir)?;
        }
        ensure!(!self.nodes.is_empty(), "no [[node]] entries");
        ensure!(
            self.quint.max_samples > 0,
            "`quint.max_samples` must be at least 1"
        );
        ensure!(
            self.quint.max_steps > 0,
            "`quint.max_steps` must be at least 1"
        );
        ensure!(
            self.quint.seed != Some(0),
            "`quint.seed` must be at least 1"
        );

        let mut names = HashSet::new();
        let mut ids = HashMap::new();
        if let Some(bench) = &self.bench {
            check_module_name("bench module", &bench.module)?;
            ids.insert(bench.id, "the bench".to_string());
        }
        for node in &self.nodes {
            check_module_name("node name", &node.name)?;
            ensure!(
                node.name != "bench",
                "node name `bench` is reserved for the bench board"
            );
            ensure!(
                names.insert(node.name.as_str()),
                "node name `{}` appears more than once",
                node.name
            );
            if let Some(other) = ids.insert(node.id, format!("node `{}`", node.name)) {
                bail!(
                    "node `{}` has id {}, which {other} uses",
                    node.name,
                    node.id
                );
            }
            if node.lang == Lang::Rust && node.target == Some(Target::Esp32s3) {
                bail!(
                    "node `{}`: lang \"rust\" does not work on target \"{}\". \
                     Rust on the ESP32-S3 is out of scope. Use lang \"c\"",
                    node.name,
                    Target::Esp32s3
                );
            }
        }

        // slop gen writes into each project, so a project must stay inside
        // the repo, and no two boards may share one.
        let mut projects: HashMap<PathBuf, String> = HashMap::new();
        let boards = self
            .nodes
            .iter()
            .map(|n| (format!("node `{}`", n.name), &n.project))
            .chain(
                self.bench
                    .as_ref()
                    .map(|b| ("bench".to_string(), &b.project)),
            );
        for (board, project) in boards {
            let normal = relative_path(&board, "project", project)?;
            if let Some(other) = projects.insert(normal, board.clone()) {
                bail!(
                    "{board}: project `{}` is also the project of {other}",
                    project.display()
                );
            }
        }

        if let Some(prove) = &self.prove {
            if let Some(inv) = &prove.invariant {
                ensure!(
                    !inv.trim().is_empty(),
                    "`prove.invariant` must not be empty"
                );
            }
            if let Some(spec) = &prove.spec {
                relative_path("prove", "spec", spec)?;
            }
            if let Some(proofs) = &prove.proofs {
                relative_path("prove", "proofs", proofs)?;
            }
        }

        let mut hardware_dirs: HashMap<PathBuf, String> = HashMap::new();
        for node in &self.nodes {
            if let Some(hw) = &node.hardware {
                let board = format!("node `{}`", node.name);
                let normal = relative_path(&board, "hardware", hw)?;
                if let Some(other) = hardware_dirs.insert(normal, board.clone()) {
                    bail!(
                        "{board}: hardware `{}` is also the hardware of {other}",
                        hw.display()
                    );
                }
            }
        }
        Ok(())
    }
}

/// Checks that `path` is a relative path inside the repo and returns it
/// without `.` components, to compare it with the other paths.
fn relative_path(owner: &str, field: &str, path: &Path) -> Result<PathBuf> {
    let shown = path.display();
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normal.push(part),
            Component::CurDir => {}
            Component::ParentDir => bail!("{owner}: {field} `{shown}` must not contain `..`"),
            Component::RootDir | Component::Prefix(_) => {
                bail!("{owner}: {field} `{shown}` must be a relative path inside the repo")
            }
        }
    }
    ensure!(
        !normal.as_os_str().is_empty(),
        "{owner}: {field} `{shown}` must not be empty"
    );
    Ok(normal)
}

fn check_module_name(what: &str, name: &str) -> Result<()> {
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    ensure!(
        valid,
        "{what} `{name}` is not a Quint module name. Use a letter, then letters, digits or `_`"
    );
    Ok(())
}

#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    pub manifest: Manifest,
}

impl Project {
    pub fn load(config: Option<&Path>) -> Result<Self> {
        let path = match config {
            Some(path) => path.to_path_buf(),
            None => find_manifest(&std::env::current_dir()?)?,
        };
        let text =
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let manifest =
            Manifest::parse(&text).with_context(|| format!("invalid {}", path.display()))?;
        let root = path
            .canonicalize()?
            .parent()
            .context("the manifest has no parent directory")?
            .to_path_buf();
        Ok(Self { root, manifest })
    }

    /// `rel` under `out_dir`, or `rel` itself when the manifest sets no `out_dir`.
    pub fn out_path(&self, rel: &Path) -> PathBuf {
        match &self.manifest.out_dir {
            Some(dir) => dir.join(rel),
            None => rel.to_path_buf(),
        }
    }

    /// The spec to use, relative to the project root when it lies inside it.
    pub fn spec(&self, replacement: Option<&Path>) -> Result<PathBuf> {
        let (given, path, source) = match replacement {
            Some(path) => (path, path.to_path_buf(), "--spec"),
            None => (
                self.manifest.spec.as_path(),
                self.root.join(&self.manifest.spec),
                FILE_NAME,
            ),
        };
        let path = path
            .canonicalize()
            .map_err(|_| anyhow!("spec file {} (from {source}) not found", given.display()))?;
        ensure!(path.is_file(), "spec {} is not a file", path.display());
        Ok(path
            .strip_prefix(&self.root)
            .map(Path::to_path_buf)
            .unwrap_or(path))
    }
}

pub fn find_manifest(start: &Path) -> Result<PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join(FILE_NAME))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            anyhow!(
                "no {FILE_NAME} in {} or any parent directory. Pass --config <file>",
                start.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE_TOML: &str = r#"
spec = "spec/system.qnt"
invariant = "safe"

[[node]]
name = "heater"
id = 1
target = "esp32c3"
lang = "rust"
project = "firmware/heater"

[bench]
id = 4
module = "room"
target = "esp32s3"
project = "firmware/bench"
"#;

    const REFERENCE_SLOP_TOML: &str = r#"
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
hardware = "hardware/tank"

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

[quint]
max_samples = 1000
max_steps = 400

[prove]
spec = "quint/tank_pump/controller_proof_v2.qnt"
invariant = "pump_fresh"
proofs = "quint/tank_pump/controller_proof_v2.lean"
"#;

    fn error(text: &str) -> String {
        format!("{:#}", Manifest::parse(text).unwrap_err())
    }

    #[test]
    fn parses_the_repo_manifest() {
        Manifest::parse(include_str!("../../slop.toml")).unwrap();
    }

    #[test]
    fn parses_the_reference_manifest_unchanged() {
        let manifest = Manifest::parse(REFERENCE_SLOP_TOML).unwrap();
        assert_eq!(manifest.spec, Path::new("quint/tank_pump/system_v2.qnt"));
        assert_eq!(manifest.invariant, "safe");
        assert_eq!(manifest.nodes.len(), 3);
        assert_eq!(
            manifest.nodes[1].hardware.as_deref(),
            Some(Path::new("hardware/tank"))
        );
        let bench = manifest.bench.as_ref().expect("bench present");
        assert_eq!(bench.id, 4);
        assert_eq!(bench.module, "plant");
        assert_eq!(manifest.quint.max_samples, 1000);
        assert_eq!(manifest.quint.max_steps, 400);
        assert_eq!(manifest.quint.seed, None);
        let prove = manifest.prove.unwrap();
        assert_eq!(prove.invariant.as_deref(), Some("pump_fresh"));
    }

    #[test]
    fn parses_a_manifest() {
        let manifest = Manifest::parse(NODE_TOML).unwrap();
        assert_eq!(manifest.spec, Path::new("spec/system.qnt"));
        assert_eq!(manifest.invariant, "safe");
        assert_eq!(manifest.nodes[0].name, "heater");
        assert_eq!(manifest.nodes[0].lang, Lang::Rust);
        assert_eq!(manifest.nodes[0].target, Some(Target::Esp32c3));
        assert_eq!(manifest.bench.as_ref().unwrap().module, "room");
        assert_eq!(manifest.quint, QuintSettings::default());
    }

    #[test]
    fn out_dir_must_stay_inside_the_repo() {
        for bad in ["../x", "/tmp/x", ""] {
            let toml = format!("out_dir = \"{bad}\"\n{NODE_TOML}");
            assert!(Manifest::parse(&toml).is_err(), "{bad}");
        }
        let ok = Manifest::parse(&format!("out_dir = \"audit\"\n{NODE_TOML}")).unwrap();
        assert_eq!(ok.out_dir.as_deref(), Some(Path::new("audit")));
    }

    #[test]
    fn parses_a_manifest_without_bench() {
        let manifest = Manifest::parse(
            r#"
spec = "quint/audit/system.qnt"
invariant = "safe"

[[node]]
name = "router"
id = 1
target = "esp32c3"
lang = "c"
project = "firmware/router"
"#,
        )
        .unwrap();
        assert!(manifest.bench.is_none());
        assert_eq!(manifest.nodes.len(), 1);
    }

    #[test]
    fn parses_quint_settings() {
        let text = format!("{NODE_TOML}\n[quint]\nmax_steps = 40\nseed = 42\n");
        let manifest = Manifest::parse(&text).unwrap();
        assert_eq!(manifest.quint.max_steps, 40);
        assert_eq!(manifest.quint.seed, Some(42));
        assert_eq!(
            manifest.quint.max_samples,
            QuintSettings::default().max_samples
        );

        let zero_seed = format!("{NODE_TOML}\n[quint]\nseed = 0\n");
        assert!(error(&zero_seed).contains("`quint.seed` must be at least 1"));
    }

    #[test]
    fn rejects_duplicate_node_names() {
        let text = format!(
            "{NODE_TOML}\n[[node]]\nname = \"heater\"\nid = 2\ntarget = \"esp32c3\"\nlang = \"c\"\nproject = \"x\"\n"
        );
        assert!(error(&text).contains("node name `heater` appears more than once"));
    }

    #[test]
    fn rejects_a_project_outside_the_repo() {
        let text = NODE_TOML.replace("firmware/heater", "/tmp/heater");
        assert!(
            error(&text).contains("node `heater`: project `/tmp/heater` must be a relative path"),
            "{}",
            error(&text)
        );
        let text = NODE_TOML.replace("firmware/heater", "firmware/../../heater");
        assert!(
            error(&text)
                .contains("node `heater`: project `firmware/../../heater` must not contain `..`"),
            "{}",
            error(&text)
        );
        let text = NODE_TOML.replace("firmware/bench", "..");
        assert!(error(&text).contains("bench: project `..` must not contain `..`"));
        let text = NODE_TOML.replace("firmware/bench", "");
        assert!(error(&text).contains("bench: project `` must not be empty"));
    }

    #[test]
    fn rejects_a_project_used_twice() {
        let text = NODE_TOML.replace("firmware/bench", "./firmware/heater/");
        assert!(
            error(&text).contains(
                "bench: project `./firmware/heater/` is also the project of node `heater`"
            ),
            "{}",
            error(&text)
        );
        let text = format!(
            "{NODE_TOML}\n[[node]]\nname = \"fan\"\nid = 2\ntarget = \"esp32c3\"\nlang = \"c\"\nproject = \"firmware/heater\"\n"
        );
        assert!(error(&text).contains(
            "node `fan`: project `firmware/heater` is also the project of node `heater`"
        ));
    }

    #[test]
    fn rejects_duplicate_ids() {
        let text = format!(
            "{NODE_TOML}\n[[node]]\nname = \"fan\"\nid = 1\ntarget = \"esp32c3\"\nlang = \"c\"\nproject = \"x\"\n"
        );
        assert!(error(&text).contains("node `fan` has id 1, which node `heater` uses"));
    }

    #[test]
    fn rejects_a_node_id_equal_to_the_bench_id() {
        let text = NODE_TOML.replace("id = 1", "id = 4");
        assert!(error(&text).contains("which the bench uses"));
    }

    #[test]
    fn rejects_unknown_lang() {
        let text = NODE_TOML.replace("lang = \"rust\"", "lang = \"go\"");
        assert!(error(&text).contains("unknown variant `go`, expected `c` or `rust`"));
    }

    #[test]
    fn a_board_needs_no_target() {
        let text = NODE_TOML
            .replace("target = \"esp32c3\"\n", "")
            .replace("target = \"esp32s3\"\n", "");
        let manifest = Manifest::parse(&text).unwrap();
        assert_eq!(manifest.nodes[0].target, None);
        assert_eq!(manifest.bench.unwrap().target, None);
    }

    #[test]
    fn rejects_unknown_target() {
        let text = NODE_TOML.replace("\"esp32c3\"", "\"esp32\"");
        assert!(error(&text).contains("unknown variant `esp32`"));
    }

    #[test]
    fn rejects_rust_on_esp32s3() {
        let text = NODE_TOML.replace("target = \"esp32c3\"", "target = \"esp32s3\"");
        assert!(error(&text).contains("lang \"rust\" does not work on target \"esp32s3\""));
    }

    #[test]
    fn rejects_unknown_fields() {
        let text = NODE_TOML.replace("invariant", "invariants");
        assert!(error(&text).contains("unknown field `invariants`"));
    }

    #[test]
    fn rejects_a_manifest_without_nodes() {
        let (head, tail) = NODE_TOML.split_once("[[node]]").unwrap();
        let text = format!("{head}{}", &tail[tail.find("[bench]").unwrap()..]);
        assert!(error(&text).contains("no [[node]] entries"));
    }

    #[test]
    fn rejects_a_bad_node_name() {
        let text = NODE_TOML.replace("name = \"heater\"", "name = \"heater-1\"");
        assert!(error(&text).contains("node name `heater-1` is not a Quint module name"));
    }

    #[test]
    fn rejects_a_node_called_bench() {
        let text = NODE_TOML.replace("name = \"heater\"", "name = \"bench\"");
        assert!(error(&text).contains("reserved for the bench board"));
    }

    #[test]
    fn finds_the_manifest_in_a_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a/b");
        fs::create_dir_all(&nested).unwrap();
        fs::write(dir.path().join(FILE_NAME), NODE_TOML).unwrap();
        assert_eq!(find_manifest(&nested).unwrap(), dir.path().join(FILE_NAME));
    }

    #[test]
    fn reports_a_missing_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let err = find_manifest(dir.path()).unwrap_err().to_string();
        assert!(err.contains("no slop.toml in"), "{err}");
    }

    #[test]
    fn resolves_the_spec_relative_to_the_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(FILE_NAME);
        fs::write(&config, NODE_TOML).unwrap();
        let project = Project::load(Some(&config)).unwrap();

        let err = format!("{:#}", project.spec(None).unwrap_err());
        assert!(
            err.contains("spec/system.qnt (from slop.toml) not found"),
            "{err}"
        );

        fs::create_dir(dir.path().join("spec")).unwrap();
        fs::write(dir.path().join("spec/system.qnt"), "module system {}").unwrap();
        assert_eq!(project.spec(None).unwrap(), Path::new("spec/system.qnt"));
    }

    #[test]
    fn parses_and_validates_optional_prove_settings() {
        let text = format!(
            "{NODE_TOML}\n[prove]\nspec = \"spec/ctrl_proof.qnt\"\ninvariant = \"pump_fresh\"\nproofs = \"spec/ctrl_proof.lean\"\n"
        );
        let manifest = Manifest::parse(&text).unwrap();
        let prove = manifest.prove.unwrap();
        assert_eq!(
            prove.spec.as_deref(),
            Some(Path::new("spec/ctrl_proof.qnt"))
        );
        assert_eq!(prove.invariant.as_deref(), Some("pump_fresh"));
        assert_eq!(
            prove.proofs.as_deref(),
            Some(Path::new("spec/ctrl_proof.lean"))
        );

        let bad_inv = text.replace("pump_fresh", "   ");
        assert!(error(&bad_inv).contains("`prove.invariant` must not be empty"));

        let bad_proofs = text.replace("spec/ctrl_proof.lean", "../escape.lean");
        assert!(
            error(&bad_proofs).contains("prove: proofs `../escape.lean` must not contain `..`")
        );
    }

    #[test]
    fn parses_and_validates_optional_hardware_field() {
        let with_hw = NODE_TOML.replace(
            "project = \"firmware/heater\"",
            "project = \"firmware/heater\"\nhardware = \"hardware/heater\"",
        );
        let manifest = Manifest::parse(&with_hw).unwrap();
        assert_eq!(
            manifest.nodes[0].hardware.as_deref(),
            Some(Path::new("hardware/heater"))
        );

        let bad_parent = with_hw.replace("hardware/heater", "../outside");
        assert!(error(&bad_parent).contains("hardware `../outside` must not contain `..`"));

        let bad_abs = with_hw.replace("hardware/heater", "/tmp/hw");
        assert!(error(&bad_abs).contains("hardware `/tmp/hw` must be a relative path"));

        let dup = format!(
            "{with_hw}\n[[node]]\nname = \"fan\"\nid = 2\ntarget = \"esp32c3\"\nlang = \"c\"\nproject = \"firmware/fan\"\nhardware = \"./hardware/heater/\"\n"
        );
        assert!(error(&dup).contains("is also the hardware of node `heater`"));
    }
}
