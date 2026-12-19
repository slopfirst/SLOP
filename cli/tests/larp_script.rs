mod common;

use std::fs;
use std::path::Path;

use common::{FIXTURE, REPO, copy_dir, require_quint, slop, text};

#[test]
fn trace_writes_itf_and_larp_script_matching_committed_v1() {
    let Some(quint) = require_quint() else {
        return;
    };
    let repo = Path::new(REPO);
    let out_dir = tempfile::tempdir().unwrap();
    let out_itf = out_dir.path().join("v1.itf.json");
    let out_larp = out_dir.path().join("v1.larp.json");

    let out = slop(
        repo,
        &quint,
        &[
            "trace",
            "--spec",
            "quint/tank_pump/system_v1.qnt",
            "--out",
            out_itf.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        fs::read(&out_itf).unwrap(),
        fs::read(repo.join("quint/traces/v1.itf.json")).unwrap(),
        "ITF trace must match committed quint/traces/v1.itf.json byte for byte"
    );
    assert_eq!(
        fs::read(&out_larp).unwrap(),
        fs::read(repo.join("quint/traces/v1.larp.json")).unwrap(),
        "LARP script must match committed quint/traces/v1.larp.json byte for byte"
    );
}

#[test]
fn trace_itf_flag_generates_only_larp_script_and_rejects_bad_inputs() {
    let Some(quint) = require_quint() else {
        return;
    };
    let repo = Path::new(REPO);
    let work = tempfile::tempdir().unwrap();
    let tmp_itf = work.path().join("v1.itf.json");
    let tmp_larp = work.path().join("v1.larp.json");
    fs::copy(repo.join("quint/traces/v1.itf.json"), &tmp_itf).unwrap();

    let ok = slop(
        repo,
        &quint,
        &[
            "trace",
            "--spec",
            "quint/tank_pump/system_v1.qnt",
            "--itf",
            tmp_itf.to_str().unwrap(),
        ],
    );
    assert!(ok.status.success(), "{}", text(&ok));
    assert_eq!(
        fs::read(&tmp_larp).unwrap(),
        fs::read(repo.join("quint/traces/v1.larp.json")).unwrap(),
        "`--itf` must write the same LARP script byte for byte"
    );

    let wrong_spec = slop(
        repo,
        &quint,
        &[
            "trace",
            "--spec",
            "quint/tank_pump/system_v2.qnt",
            "--itf",
            tmp_itf.to_str().unwrap(),
        ],
    );
    assert_eq!(wrong_spec.status.code(), Some(1));
    assert!(
        text(&wrong_spec).contains("Pass --spec"),
        "{}",
        text(&wrong_spec)
    );

    let non_violation = slop(
        repo,
        &quint,
        &[
            "trace",
            "--spec",
            "quint/tank_pump/system_v2.qnt",
            "--itf",
            "cli/tests/fixtures/larp/v2.itf.json",
        ],
    );
    assert_eq!(non_violation.status.code(), Some(1));
    assert!(
        text(&non_violation).contains("shows no violation"),
        "{}",
        text(&non_violation)
    );
}

#[test]
fn trace_itf_resolves_relative_and_symlink_paths_without_hitting_repo_root() {
    let Some(quint) = require_quint() else {
        return;
    };
    let repo = Path::new(REPO);
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().join("project");
    fs::create_dir_all(&root).unwrap();
    fs::copy(repo.join("slop.toml"), root.join("slop.toml")).unwrap();
    copy_dir(&repo.join("quint/tank_pump"), &root.join("quint/tank_pump"));
    fs::create_dir_all(root.join("traces")).unwrap();

    // Place a decoy `v1.itf.json` at `root` and verify missing `--itf v1.itf.json` from `root/sub`
    // does NOT fall back to `root/v1.itf.json`.
    let root_itf = root.join("v1.itf.json");
    let orig_itf = root.join("traces/orig.itf.json");
    fs::copy(repo.join("quint/traces/v1.itf.json"), &root_itf).unwrap();
    fs::copy(repo.join("quint/traces/v1.itf.json"), &orig_itf).unwrap();

    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let missing = slop(
        &sub,
        &quint,
        &[
            "trace",
            "--spec",
            "../quint/tank_pump/system_v1.qnt",
            "--itf",
            "v1.itf.json",
        ],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        text(&missing).contains("sub/v1.itf.json"),
        "{}",
        text(&missing)
    );
    assert!(
        !root.join("v1.larp.json").exists(),
        "missing relative path in subdir must not resolve to project root"
    );

    // Existing relative `--itf` from subdir writes sibling `.larp.json`.
    let sub_itf = sub.join("present.itf.json");
    fs::copy(repo.join("quint/traces/v1.itf.json"), &sub_itf).unwrap();
    let rel_ok = slop(
        &sub,
        &quint,
        &[
            "trace",
            "--spec",
            "../quint/tank_pump/system_v1.qnt",
            "--itf",
            "present.itf.json",
        ],
    );
    assert!(rel_ok.status.success(), "{}", text(&rel_ok));
    assert_eq!(
        fs::read(sub.join("present.larp.json")).unwrap(),
        fs::read(repo.join("quint/traces/v1.larp.json")).unwrap()
    );

    // Symlink outside `root` pointing to `root/traces/orig.itf.json` writes next to the symlink,
    // never creating `root/traces/orig.larp.json`.
    #[cfg(unix)]
    {
        let ext = sandbox.path().join("external");
        fs::create_dir_all(&ext).unwrap();
        let link = ext.join("alias.itf.json");
        std::os::unix::fs::symlink(&orig_itf, &link).unwrap();
        let link_ok = slop(
            &root,
            &quint,
            &[
                "trace",
                "--spec",
                "quint/tank_pump/system_v1.qnt",
                "--itf",
                link.to_str().unwrap(),
            ],
        );
        assert!(link_ok.status.success(), "{}", text(&link_ok));
        assert_eq!(
            fs::read(ext.join("alias.larp.json")).unwrap(),
            fs::read(repo.join("quint/traces/v1.larp.json")).unwrap()
        );
        assert!(
            !root.join("traces/orig.larp.json").exists(),
            "symlinked --itf must not write next to symlink target inside project root"
        );
    }
}

#[test]
fn trace_reports_missing_larp_actions_and_unbound_nodes() {
    let Some(quint) = require_quint() else {
        return;
    };

    // Issue #88: the thermostat fixture produces a LARP script with `heater`
    // bound from the manifest and non-bench actions (`sensor_break`) listed in
    // `unbound_actions` with their step indices.
    let thermo = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), thermo.path());
    let thermo_dir = thermo.path().join("quint/thermostat");
    let gen_itf = slop(&thermo_dir, &quint, &["trace", "--spec", "system_v1.qnt"]);
    assert!(gen_itf.status.success(), "{}", text(&gen_itf));
    let thermo_itf = thermo
        .path()
        .join("quint/traces/thermostat/system_v1.itf.json");
    let thermo_larp = thermo
        .path()
        .join("quint/traces/thermostat/system_v1.larp.json");
    assert!(thermo_itf.exists(), "{}", text(&gen_itf));
    assert!(thermo_larp.exists(), "{}", text(&gen_itf));

    let script_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&thermo_larp).unwrap()).unwrap();
    assert_eq!(script_json["tick_ms"], 1000);
    let steps = script_json["steps"].as_array().unwrap();
    assert!(!steps.is_empty());
    assert!(
        steps[0]["expect"]["heater"]["state"].is_string(),
        "expected heater state in script: {script_json}"
    );
    assert!(
        steps[0]["expect"]["heater"]["heat"].is_boolean(),
        "expected heater output `heat` in script: {script_json}"
    );
    let unbound = script_json["unbound_actions"].as_array().unwrap();
    assert!(
        unbound
            .iter()
            .any(|u| u["action"] == "sensor_break" && u["i"].as_u64().is_some()),
        "expected sensor_break in unbound_actions: {script_json}"
    );

    // `--itf` also produces the same script for thermostat.
    fs::remove_file(&thermo_larp).unwrap();
    let itf_ok = slop(
        &thermo_dir,
        &quint,
        &[
            "trace",
            "--spec",
            "system_v1.qnt",
            "--itf",
            thermo_itf.to_str().unwrap(),
        ],
    );
    assert!(itf_ok.status.success(), "{}", text(&itf_ok));
    assert!(thermo_larp.exists());
}

/// A system that LARP can only partly drive still gets its script, degraded
/// per step: a `fault_on` with no `fault` pick is unbound at its step index,
/// and the heater output `vent`, whose only variable is a record, is left out
/// of `expect`. Each is named on stderr, next to the seed of the trace.
#[test]
fn trace_degrades_per_step_when_the_trace_lacks_larp_bindings() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(
        &Path::new(FIXTURE).with_file_name("larp_partial"),
        project.path(),
    );

    let out = slop(project.path(), &quint, &["trace"]);
    let log = text(&out);
    assert!(out.status.success(), "{log}");
    assert!(log.contains("is violated (seed "), "{log}");
    let larp = project
        .path()
        .join("quint/traces/larp_partial/system.larp.json");
    let script: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&larp).unwrap_or_else(|e| panic!("{e}: {log}")))
            .unwrap();
    assert_eq!(script["tick_ms"], 1000, "{script}");

    let steps = script["steps"].as_array().unwrap();
    let unbound = script["unbound_actions"].as_array().unwrap();
    let faults: Vec<_> = steps.iter().filter(|s| s["action"] == "fault_on").collect();
    assert!(!faults.is_empty(), "{script}");
    assert_eq!(unbound.len(), faults.len(), "{script}");
    for fault in faults {
        assert!(fault["args"].as_object().unwrap().is_empty(), "{fault}");
        assert!(
            unbound
                .iter()
                .any(|u| u["i"] == fault["i"] && u["action"] == "fault_on"),
            "{script}"
        );
        let note = format!("step {} `fault_on` is unbound", fault["i"]);
        assert!(log.contains(&note), "{log}");
    }
    for step in steps {
        let heater = step["expect"]["heater"].as_object().unwrap();
        assert!(heater["state"].is_string(), "{step}");
        assert!(heater["heat"].is_boolean(), "{step}");
        assert!(!heater.contains_key("vent"), "{step}");
    }
    assert!(log.contains("output `vent` is not compared"), "{log}");
}
