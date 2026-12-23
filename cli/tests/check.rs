mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::{FIXTURE, copy_dir, require_quint, slop, text};

#[test]
fn check_on_thermostat_fixture_holds_on_v2_and_fails_on_v1() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let dir = project.path().join("quint/thermostat");

    // Default output is concise: verdict only, no full Quint trace or test log.
    let out = slop(&dir, &quint, &["check"]);
    assert!(out.status.success());
    let out_text = text(&out);
    assert!(out_text.contains("invariant `safe` holds"), "{out_text}");
    assert!(!out_text.contains("2 passing"), "{out_text}");
    assert!(!out_text.contains("[ok]"), "{out_text}");

    // --verbose prints the full Quint output.
    let out = slop(&dir, &quint, &["check", "--verbose"]);
    assert!(out.status.success());
    let out_text = text(&out);
    assert!(out_text.contains("2 passing"), "{out_text}");
    assert!(out_text.contains("invariant `safe` holds"), "{out_text}");

    // v1 violates `safe` and exits 1; default output omits Quint's counterexample dump.
    let out = slop(&dir, &quint, &["check", "--spec", "system_v1.qnt"]);
    assert_eq!(out.status.code(), Some(1));
    let out_text = text(&out);
    assert!(
        out_text.contains("invariant `safe` is violated"),
        "{out_text}"
    );
    assert!(!out_text.contains("[violation]"), "{out_text}");

    // v1 with --verbose prints Quint's full output including [violation].
    let out = slop(
        &dir,
        &quint,
        &["check", "--spec", "system_v1.qnt", "--verbose"],
    );
    assert_eq!(out.status.code(), Some(1));
    let out_text = text(&out);
    assert!(out_text.contains("[violation]"), "{out_text}");
    assert!(
        out_text.contains("invariant `safe` is violated"),
        "{out_text}"
    );
}

#[test]
fn check_uses_the_seed_of_the_flag_then_of_the_manifest() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let check = |args: &[&str]| {
        let args = [&["check", "--verbose", "--max-samples=10"], args].concat();
        let out = slop(project.path(), &quint, &args);
        assert!(out.status.success());
        text(&out)
    };

    assert!(!check(&[]).contains("--seed="));

    let manifest = project.path().join("slop.toml");
    let toml = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, format!("{toml}seed = 7\n")).unwrap();
    assert!(check(&[]).contains("--seed=7"));
    assert!(check(&["--seed=8"]).contains("--seed=8"));
}

#[test]
fn check_reports_missing_quint_with_install_hint() {
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());

    let out = Command::new(env!("CARGO_BIN_EXE_slop"))
        .arg("check")
        .current_dir(project.path())
        .env_remove("QUINT")
        .env("PATH", "")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let out_text = text(&out);
    assert!(out_text.contains("quint not found"), "{out_text}");
    assert!(out_text.contains("pnpm install"), "{out_text}");
}

#[test]
fn check_reports_missing_spec() {
    let project = tempfile::tempdir().unwrap();
    fs::copy(
        Path::new(FIXTURE).join("slop.toml"),
        project.path().join("slop.toml"),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_slop"))
        .arg("check")
        .current_dir(project.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let out_text = text(&out);
    assert!(
        out_text.contains("spec file quint/thermostat/system_v2.qnt (from slop.toml) not found"),
        "{out_text}"
    );
}

#[test]
fn check_surfaces_runtime_error_instead_of_reporting_violation() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let broken = project.path().join("quint/thermostat/broken.qnt");
    fs::write(
        &broken,
        "module broken {\n  var x: int\n  action init = x' = 0\n  action step = x' = 1 / 0\n  val safe = x >= 0\n}\n",
    )
    .unwrap();

    let out = slop(
        project.path(),
        &quint,
        &["check", "--spec", "quint/thermostat/broken.qnt"],
    );
    assert_eq!(out.status.code(), Some(1));
    let out_text = text(&out);
    assert!(
        !out_text.contains("is violated"),
        "runtime error misclassified as invariant violation:\n{out_text}"
    );
    assert!(
        out_text.contains("Runtime error") || out_text.contains("Division by zero"),
        "expected Quint runtime error diagnostics:\n{out_text}"
    );
}

#[cfg(unix)]
#[test]
fn check_exhaustive_runs_quint_verify_and_warns_on_constants_above_budget() {
    use std::os::unix::fs::PermissionsExt;

    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());

    // Add a BLDC-style constant above the step budget.
    let spec_path = project.path().join("quint/thermostat/system_v2.qnt");
    let orig = fs::read_to_string(&spec_path).unwrap();
    fs::write(
        &spec_path,
        orig.replace(
            "module system {",
            "module system {\n  pure val MIN_PULSES = 50",
        ),
    )
    .unwrap();

    // Fake `quint` script that succeeds on `typecheck`, `test`, and `verify` (unless FAKE_VIOLATE=1).
    let fake_quint = project.path().join("fake-quint");
    let log_file = project.path().join("quint.log");
    fs::write(
        &fake_quint,
        format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nif [ \"$1\" = \"verify\" ] && [ \"$FAKE_VIOLATE\" = \"1\" ]; then\n  echo \"error: Invariant violated\" >&2\n  exit 1\nfi\nexit 0\n",
            log_file.display()
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_quint).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_quint, perms).unwrap();

    // Exhaustive holds + bound warning + JSON mode field.
    let ok = slop(
        project.path(),
        &fake_quint,
        &["check", "--exhaustive", "--max-steps", "10", "--json"],
    );
    assert_eq!(ok.status.code(), Some(0), "{}", text(&ok));
    let stderr = String::from_utf8_lossy(&ok.stderr);
    assert!(
        stderr.contains("MIN_PULSES = 50") && stderr.contains("exceeds max_steps (10)"),
        "{stderr}"
    );
    assert!(stderr.contains("exhaustive up to 10 steps"), "{stderr}");
    let v: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["verdict"], "holds");
    assert_eq!(v["mode"], "exhaustive");
    assert_eq!(v["max_steps"], 10);

    let logged = fs::read_to_string(&log_file).unwrap();
    assert!(
        logged.contains("verify quint/thermostat/system_v2.qnt --invariant=safe --max-steps=10"),
        "{logged}"
    );

    // Exhaustive violated -> exit 1, verdict: "violated".
    let bad = std::process::Command::new(env!("CARGO_BIN_EXE_slop"))
        .args(["check", "--exhaustive", "--max-steps", "10", "--json"])
        .current_dir(project.path())
        .env("QUINT", &fake_quint)
        .env("FAKE_VIOLATE", "1")
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1), "{}", text(&bad));
    let v: serde_json::Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["verdict"], "violated");
    assert_eq!(v["mode"], "exhaustive");
}
