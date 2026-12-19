//! Run ledger: every command appends one JSON line when it ends, by default under
//! `SLOP_RUN_DIR` (or the user data dir) as `v1/dt=YYYY-MM-DD/<run_id>.jsonl`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn slop_check(dir: &Path, envs: &[(&str, &Path)], run_id: Option<&str>) -> Output {
    let missing = dir.join("missing").join("slop.toml");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_slop"));
    cmd.args(["--config", missing.to_str().unwrap(), "check", "--json"])
        .env_remove("SLOP_RUN_LEDGER")
        .env_remove("SLOP_RUN_DIR")
        .env_remove("SLOP_RUN_ID")
        .env_remove("SLOP_TARGET");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    if let Some(id) = run_id {
        cmd.env("SLOP_RUN_ID", id);
    }
    cmd.output().unwrap()
}

fn lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Every file under `root`, relative and with `/` separators.
fn files(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    if root.exists() {
        walk(root, &mut out);
    }
    let mut names: Vec<String> = out
        .iter()
        .map(|p| {
            p.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    names.sort();
    names
}

#[test]
fn explicit_file_gets_one_line_per_command() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir.path().join("runs.jsonl");
    for _ in 0..2 {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_slop"));
        let missing = dir.path().join("missing").join("slop.toml");
        let out = cmd
            .args(["--config", missing.to_str().unwrap(), "check", "--json"])
            .env("SLOP_RUN_LEDGER", &ledger)
            .env("SLOP_RUN_ID", "run-1")
            .env("SLOP_TARGET", "owner/repo")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "a missing manifest fails");
    }

    let lines = lines(&ledger);
    assert_eq!(lines.len(), 2);
    let v = &lines[0];
    assert_eq!(v["type"], "step");
    assert_eq!(v["command"], "check");
    assert_eq!(v["exit_code"], 1);
    assert_eq!(v["outcome"], "fail");
    assert_eq!(v["verdict"], "error");
    assert_eq!(v["run_id"], "run-1");
    assert_eq!(v["target"], "owner/repo");
    assert!(v["duration_ms"].is_u64());
    assert!(v["started_at"].as_str().unwrap().ends_with('Z'));
}

#[test]
fn command_tells_gen_from_gen_check() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir.path().join("runs.jsonl");
    let missing = dir.path().join("missing").join("slop.toml");
    for mode in [&["gen"][..], &["gen", "--check", "--node", "pump"]] {
        Command::new(env!("CARGO_BIN_EXE_slop"))
            .args(["--config", missing.to_str().unwrap()])
            .args(mode)
            .env("SLOP_RUN_LEDGER", &ledger)
            .output()
            .unwrap();
    }

    let lines = lines(&ledger);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["command"], "gen");
    assert_eq!(
        lines[1]["command"], "gen --check",
        "the node name is not recorded"
    );
}

#[test]
fn prove_records_mode_from_config_and_default() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = dir.path().join("runs.jsonl");
    let missing_quint = dir.path().join("no-quint");
    fs::write(dir.path().join("s.qnt"), "module s {}\n").unwrap();
    let base = "spec = \"s.qnt\"\ninvariant = \"safe\"\n\n[[node]]\nname = \"n\"\nid = 1\ntarget = \"esp32c3\"\nlang = \"c\"\nproject = \"fw\"\n";
    let default_cfg = dir.path().join("default.toml");
    let proofs_cfg = dir.path().join("proofs.toml");
    fs::write(&default_cfg, base).unwrap();
    fs::write(
        &proofs_cfg,
        format!("{base}\n[prove]\nproofs = \"missing.lean\"\n"),
    )
    .unwrap();

    for (cfg, args) in [
        (&proofs_cfg, &["prove"][..]),
        (&proofs_cfg, &["prove", "--inductive"][..]),
        (&default_cfg, &["prove"][..]),
        (&default_cfg, &["prove", "--synthesize"][..]),
    ] {
        Command::new(env!("CARGO_BIN_EXE_slop"))
            .args(["--config", cfg.to_str().unwrap()])
            .args(args)
            .env("QUINT", &missing_quint)
            .env("SLOP_RUN_LEDGER", &ledger)
            .output()
            .unwrap();
    }

    let entries = lines(&ledger);
    let commands: Vec<&str> = entries
        .iter()
        .map(|l| l["command"].as_str().unwrap())
        .collect();
    assert_eq!(
        commands,
        [
            "prove --proofs",
            "prove --inductive",
            "prove --inductive",
            "prove --synthesize",
        ]
    );
}

#[test]
fn on_by_default_one_object_per_run() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runs");
    for _ in 0..2 {
        let out = slop_check(
            dir.path(),
            &[("SLOP_RUN_DIR", &root)],
            Some("bdring/FluidNC #2"),
        );
        assert_eq!(out.status.code(), Some(1));
    }

    let found = files(&root);
    assert_eq!(found.len(), 1, "{found:?}");
    let key = &found[0];
    assert!(key.starts_with("v1/dt="), "{key}");
    assert!(key.ends_with("/bdring_FluidNC__2.jsonl"), "{key}");
    let lines = lines(&root.join(key));
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0]["run_id"], "bdring/FluidNC #2",
        "the line keeps the raw id"
    );
    let day = &lines[0]["started_at"].as_str().unwrap()[..10];
    assert!(key.starts_with(&format!("v1/dt={day}/")), "{key}");
}

#[test]
fn without_a_run_id_each_command_gets_its_own_object() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runs");
    for _ in 0..2 {
        slop_check(dir.path(), &[("SLOP_RUN_DIR", &root)], None);
    }

    let found = files(&root);
    assert_eq!(found.len(), 2, "{found:?}");
    for key in &found {
        let name = key.rsplit('/').next().unwrap();
        assert!(name.starts_with("adhoc-"), "{key}");
        let lines = lines(&root.join(key));
        assert_eq!(lines.len(), 1);
        assert_eq!(
            format!("{}.jsonl", lines[0]["run_id"].as_str().unwrap()),
            name
        );
    }
}

#[test]
fn default_root_is_the_user_data_dir() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let out = slop_check(
        dir.path(),
        &[
            ("XDG_DATA_HOME", &data),
            ("LOCALAPPDATA", &data),
            ("HOME", &data),
        ],
        Some("r1"),
    );
    assert_eq!(out.status.code(), Some(1));
    let found = files(&data.join("slop").join("runs"));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with("/r1.jsonl"));
}

#[test]
fn off_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("runs");
    let missing = dir.path().join("missing").join("slop.toml");
    let out = Command::new(env!("CARGO_BIN_EXE_slop"))
        .args(["--config", missing.to_str().unwrap(), "check", "--json"])
        .env("SLOP_RUN_LEDGER", "off")
        .env("SLOP_RUN_DIR", &root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!root.exists(), "nothing is written");
}
