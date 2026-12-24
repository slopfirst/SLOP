mod common;

use std::fs;
use std::path::Path;

use common::{FIXTURE, REPO, compile, copy_dir, require_quint, slop, text};

#[test]
fn gen_writes_checks_compiles_and_detects_stale_files() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let logic_dir = project.path().join("firmware/heater/components/logic");
    let logic_c = logic_dir.join("logic.c");
    let plant_dir = project.path().join("firmware/bench/components/plant");
    let plant_c = plant_dir.join("plant.c");

    let out = slop(project.path(), &quint, &["gen", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("firmware/heater/components/logic/logic.c is missing"));

    let out = slop(project.path(), &quint, &["gen", "--node", "heater"]);
    assert!(out.status.success());
    assert!(logic_c.is_file());
    assert!(!plant_c.exists());

    let out = slop(project.path(), &quint, &["gen"]);
    assert!(out.status.success());
    let header = fs::read_to_string(&logic_c)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    assert!(
        header.contains("quint/thermostat/system_v2.qnt"),
        "{header}"
    );
    assert!(header.contains("spec sha256 "), "{header}");

    let out = slop(project.path(), &quint, &["gen", "--check"]);
    assert!(out.status.success());

    // Generated C compiles cleanly under strict warnings (-Wall -Wextra -Werror).
    let obj_dir = tempfile::tempdir().unwrap();
    compile(
        std::slice::from_ref(&logic_c),
        &logic_dir,
        &obj_dir.path().join("logic.o"),
        false,
    );
    compile(
        std::slice::from_ref(&plant_c),
        &plant_dir,
        &obj_dir.path().join("plant.o"),
        false,
    );

    // A spec edit makes `--check` fail with `is stale`.
    let spec_path = project.path().join("quint/thermostat/heater_v2.qnt");
    let mut spec = fs::read_to_string(&spec_path).unwrap();
    spec.push_str("\n// edit\n");
    fs::write(&spec_path, spec).unwrap();

    let out = slop(project.path(), &quint, &["gen", "--check"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).contains("is stale"));
}

#[test]
fn tank_pump_generated_c_is_up_to_date_and_compiles() {
    let Some(quint) = require_quint() else {
        return;
    };
    let repo = Path::new(REPO);
    let out = slop(repo, &quint, &["gen", "--check"]);
    assert!(out.status.success(), "{}", text(&out));

    let obj_dir = tempfile::tempdir().unwrap();
    for (dir, file) in [
        ("firmware/controller/components/logic", "logic.c"),
        ("firmware/tank/components/logic", "logic.c"),
        ("firmware/cistern/components/logic", "logic.c"),
        ("firmware/bench/components/plant", "plant.c"),
    ] {
        let dir_path = repo.join(dir);
        let obj = obj_dir.path().join(format!("{}.o", dir.replace('/', "_")));
        compile(&[dir_path.join(file)], &dir_path, &obj, false);
    }
}

#[test]
fn gen_gives_the_internal_result_type_a_free_c_name() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let heater = project.path().join("quint/thermostat/heater_v2.qnt");
    let text_src = fs::read_to_string(&heater).unwrap().replace(
        "type Output = { heat: bool }",
        "type Output = { heat: bool }\n  type Result = { value: int }",
    );
    fs::write(&heater, text_src).unwrap();

    let out = slop(project.path(), &quint, &["gen", "--node", "heater"]);
    assert!(out.status.success(), "{}", text(&out));

    let logic_dir = project.path().join("firmware/heater/components/logic");
    let logic_c = logic_dir.join("logic.c");
    let obj_dir = tempfile::tempdir().unwrap();
    compile(
        std::slice::from_ref(&logic_c),
        &logic_dir,
        &obj_dir.path().join("logic.o"),
        false,
    );
}

#[test]
fn gen_rejects_constructs_outside_the_firmware_subset() {
    let Some(quint) = require_quint() else {
        return;
    };
    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "division",
            "temp < TEMP_LOW",
            "(temp / 2) < TEMP_LOW",
            "`/` is outside the subset",
        ),
        (
            "reserved C field",
            "temp: int",
            "default: int",
            "name that C reserves",
        ),
        (
            "reserved stdint macro",
            "temp: int",
            "INT8_MAX: int",
            "name that C reserves",
        ),
        (
            "missing mode",
            "mode: Mode, temp: int",
            "state_mode: Mode, temp: int",
            "must have a field `mode`",
        ),
        (
            "missing now_ms",
            "now_ms: int,",
            "ts_ms: int,",
            "must have a field `now_ms: int`",
        ),
        (
            "duplicate match arm",
            "        | Fault => Off\n",
            "        | Fault => Off\n        | Off => Off\n",
            "appears in more than one arm",
        ),
    ];

    for (label, from, to, expected_error) in cases {
        let project = tempfile::tempdir().unwrap();
        copy_dir(Path::new(FIXTURE), project.path());
        let heater = project.path().join("quint/thermostat/heater_v2.qnt");
        let text_src = fs::read_to_string(&heater).unwrap().replace(from, to);
        fs::write(&heater, text_src).unwrap();
        // Keep system_v2.qnt typechecking so the error comes from `model.rs`, not Quint.
        if matches!(*label, "reserved C field" | "reserved stdint macro") {
            let field = if *label == "reserved C field" {
                "default"
            } else {
                "INT8_MAX"
            };
            let sys = project.path().join("quint/thermostat/system_v2.qnt");
            let mut s = fs::read_to_string(&sys).unwrap();
            s = s.replace("temp: reading", &format!("{field}: reading"));
            fs::write(&sys, s).unwrap();
            let h = fs::read_to_string(&heater)
                .unwrap()
                .replace("i.temp", &format!("i.{field}"))
                .replace("s.temp", &format!("s.{field}"))
                .replace("temp: 20", &format!("{field}: 20"))
                .replace("temp: temp", &format!("{field}: temp"));
            fs::write(&heater, h).unwrap();
        } else if *label == "missing mode" {
            let h = fs::read_to_string(&heater)
                .unwrap()
                .replace("s.mode", "s.state_mode")
                .replace("mode: Off", "state_mode: Off")
                .replace("mode: mode", "state_mode: mode");
            fs::write(&heater, h).unwrap();
        } else if *label == "missing now_ms" {
            let sys = project.path().join("quint/thermostat/system_v2.qnt");
            let s = fs::read_to_string(&sys)
                .unwrap()
                .replace("now_ms: t,", "ts_ms: t,");
            fs::write(&sys, s).unwrap();
        }

        let out = slop(project.path(), &quint, &["gen", "--node", "heater"]);
        assert_eq!(
            out.status.code(),
            Some(1),
            "case `{label}` unexpectedly succeeded:\n{}",
            text(&out)
        );
        let msg = text(&out);
        assert!(
            msg.contains("heater_v2.qnt:") && msg.contains(expected_error),
            "case `{label}` missing expected location or error `{expected_error}`:\n{msg}"
        );
    }
}

#[test]
fn gen_without_bench_writes_only_manifest_paths_and_diagrams() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());

    // Plant sentinel files simulating tracked demo bench files.
    let bench_dir = project.path().join("firmware/bench/components/plant");
    fs::create_dir_all(&bench_dir).unwrap();
    let plant_c = bench_dir.join("plant.c");
    let plant_h = bench_dir.join("plant.h");
    fs::write(&plant_c, "// tracked demo plant.c\n").unwrap();
    fs::write(&plant_h, "// tracked demo plant.h\n").unwrap();

    // Write a second manifest without `[bench]`.
    let nobench_toml = project.path().join("slop.nobench.toml");
    fs::write(
        &nobench_toml,
        r#"spec = "quint/thermostat/system_v2.qnt"
invariant = "safe"

[[node]]
name = "heater"
id = 1
target = "esp32c3"
lang = "c"
project = "firmware/heater"
"#,
    )
    .unwrap();

    let out = slop(
        project.path(),
        &quint,
        &["--config", "slop.nobench.toml", "gen"],
    );
    assert!(out.status.success(), "{}", text(&out));

    // Tracked demo bench files must be untouched.
    assert_eq!(
        fs::read_to_string(&plant_c).unwrap(),
        "// tracked demo plant.c\n"
    );
    assert_eq!(
        fs::read_to_string(&plant_h).unwrap(),
        "// tracked demo plant.h\n"
    );

    // Node logic and DOT diagrams must be written.
    assert!(
        project
            .path()
            .join("firmware/heater/components/logic/logic.c")
            .is_file()
    );
    assert!(project.path().join("out/gen/heater.dot").is_file());
    assert!(project.path().join("out/gen/system.dot").is_file());

    let check = slop(
        project.path(),
        &quint,
        &["--config", "slop.nobench.toml", "gen", "--check"],
    );
    assert!(check.status.success(), "{}", text(&check));
}

/// A spread that sets every field reads nothing of its base.
#[test]
fn gen_compiles_a_helper_that_replaces_every_field_of_its_parameter() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let spec = project.path().join("quint/thermostat/heater_v2.qnt");
    let source = fs::read_to_string(&spec)
        .unwrap()
        .replacen(
            "  pure def step(",
            "  pure def moved(s: State, m: Mode, t: int): State = { ...s, temp: t, mode: m }\n\n  pure def step(",
            1,
        )
        .replacen(
            "state: { mode: mode, temp: temp }",
            "state: moved(s, mode, temp)",
            1,
        );
    fs::write(&spec, source).unwrap();

    let out = slop(project.path(), &quint, &["gen", "--node", "heater"]);
    assert!(out.status.success(), "{}", text(&out));
    let logic_dir = project.path().join("firmware/heater/components/logic");
    let logic_c = logic_dir.join("logic.c");
    let obj_dir = tempfile::tempdir().unwrap();
    compile(
        std::slice::from_ref(&logic_c),
        &logic_dir,
        &obj_dir.path().join("logic.o"),
        false,
    );
}
