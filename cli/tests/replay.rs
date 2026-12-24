mod common;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use common::{
    DIAL, FENCE, FIXTURE, GUARD, REPO, copy_dir, require_quint, skip_tool_tests, slop, text,
};

/// Fails the test if no C compiler is available, unless tool tests are skipped.
fn require_cc() -> bool {
    let cc = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    if Command::new(cc).arg("--version").output().is_ok() {
        return true;
    }
    assert!(
        skip_tool_tests(),
        "no C compiler found. Install one, or set SLOP_SKIP_TOOL_TESTS=1 to skip"
    );
    eprintln!("note: no C compiler, skipping because SLOP_SKIP_TOOL_TESTS=1");
    false
}

fn replay(project: &Path, quint: &Path, trace: &Path, node: &str, spec: &str) -> Output {
    slop(
        project,
        quint,
        &[
            "replay",
            "host",
            trace.to_str().unwrap(),
            "--node",
            node,
            "--spec",
            spec,
        ],
    )
}

#[test]
fn replay_host_fails_the_v1_trace_on_v1_and_passes_it_on_v2() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let trace = Path::new(REPO).join("quint/traces/v1.itf.json");

    let v1 = replay(
        Path::new(REPO),
        &quint,
        &trace,
        "controller",
        "quint/tank_pump/system_v1.qnt",
    );
    assert_eq!(v1.status.code(), Some(1), "{}", text(&v1));
    assert!(
        text(&v1).contains("the logic reproduces the violation at step 325"),
        "{}",
        text(&v1)
    );

    // The last tank LEVEL arrives at 100 ms; the tank node goes down at
    // 1000 ms. v2 drops the reading once it is older than 3 s, so it stops
    // the pump at 3200 ms while v1 keeps it on.
    let v2 = replay(
        Path::new(REPO),
        &quint,
        &trace,
        "controller",
        "quint/tank_pump/system_v2.qnt",
    );
    assert!(v2.status.success(), "{}", text(&v2));
    let out = text(&v2);
    assert!(
        out.contains("step 34 (tick, now_ms 3200): the logic differs"),
        "{out}"
    );
    assert!(out.contains("mode: trace On, logic Off"), "{out}");
    assert!(out.contains("pump: trace true, logic false"), "{out}");
}

#[test]
fn replay_host_calls_an_unchanged_node_not_involved() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let trace = Path::new(REPO).join("quint/traces/v1.itf.json");

    // The tank logic is the same in v1 and v2, and it follows the trace.
    let out = replay(
        Path::new(REPO),
        &quint,
        &trace,
        "tank",
        "quint/tank_pump/system_v2.qnt",
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("NOT INVOLVED"), "{}", text(&out));

    // On the spec that made the trace, it reproduces the run like any node.
    let out = replay(
        Path::new(REPO),
        &quint,
        &trace,
        "tank",
        "quint/tank_pump/system_v1.qnt",
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("the logic reproduces the violation at step 325"),
        "{}",
        text(&out)
    );
}

#[test]
fn replay_host_replays_the_thermostat_fixture() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());

    let out = slop(
        project.path(),
        &quint,
        &["trace", "--spec", "quint/thermostat/system_v1.qnt"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let trace = project
        .path()
        .join("quint/traces/thermostat/system_v1.itf.json");

    // The trace comes from heater v1. It reproduces the run on v1, and the
    // plausibility check of v2 leaves it.
    let v1 = replay(
        project.path(),
        &quint,
        &trace,
        "heater",
        "quint/thermostat/system_v1.qnt",
    );
    assert_eq!(v1.status.code(), Some(1), "{}", text(&v1));
    assert!(
        text(&v1).contains("the logic reproduces the violation"),
        "{}",
        text(&v1)
    );

    let v2 = replay(
        project.path(),
        &quint,
        &trace,
        "heater",
        "quint/thermostat/system_v2.qnt",
    );
    assert!(v2.status.success(), "{}", text(&v2));
    let out = text(&v2);
    assert!(
        out.contains("step 4 (tick, now_ms 3000): the logic differs"),
        "{out}"
    );
    assert!(out.contains("mode: trace Heating, logic Fault"), "{out}");
    assert!(out.contains("heat: trace true, logic false"), "{out}");
}

/// A heater module with one more `State` field than the trace has: a count
/// of steps that no output reads.
fn with_ticks(heater: &str) -> String {
    heater
        .replace(
            "type State = { mode: Mode, temp: int }",
            "type State = { mode: Mode, temp: int, ticks: int }",
        )
        .replace(
            "pure val init: State = { mode: Off, temp: 20 }",
            "pure val init: State = { mode: Off, temp: 20, ticks: 0 }",
        )
        .replace(
            "{ state: { mode: mode, temp: temp }",
            "{ state: { mode: mode, temp: temp, ticks: s.ticks + 1 }",
        )
}

/// A v1 trace on a v2 spec whose node `State` has a field more. Replay finds
/// the node state in the variable the spec declares as `H::State`, compares
/// the fields the trace has and says which one it cannot compare. The
/// verdicts stay: v1 logic with the new field still follows the
/// counterexample (FAIL), v2 logic with it still leaves it (PASS).
#[test]
fn replay_host_compares_the_fields_a_trace_of_an_older_state_has() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let out = slop(
        project.path(),
        &quint,
        &["trace", "--spec", "quint/thermostat/system_v1.qnt"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let trace = project
        .path()
        .join("quint/traces/thermostat/system_v1.itf.json");
    let dir = project.path().join("quint/thermostat");
    let v1 = fs::read_to_string(dir.join("heater_v1.qnt")).unwrap();
    fs::write(dir.join("heater_v1t.qnt"), with_ticks(&v1)).unwrap();
    let system = fs::read_to_string(dir.join("system_v1.qnt")).unwrap();
    fs::write(
        dir.join("system_v1t.qnt"),
        system.replace("./heater_v1\"", "./heater_v1t\""),
    )
    .unwrap();
    let v2 = fs::read_to_string(dir.join("heater_v2.qnt")).unwrap();
    fs::write(dir.join("heater_v2.qnt"), with_ticks(&v2)).unwrap();
    let not_compared = "not compared: state field ticks is not in the trace variable `heater`";

    let v1 = replay(
        project.path(),
        &quint,
        &trace,
        "heater",
        "quint/thermostat/system_v1t.qnt",
    );
    let out = text(&v1);
    assert_eq!(v1.status.code(), Some(1), "{out}");
    assert!(out.contains("the logic reproduces the violation"), "{out}");
    assert!(out.contains(not_compared), "{out}");

    let v2 = replay(
        project.path(),
        &quint,
        &trace,
        "heater",
        "quint/thermostat/system_v2.qnt",
    );
    let out = text(&v2);
    assert!(v2.status.success(), "{out}");
    assert!(
        out.contains("step 4 (tick, now_ms 3000): the logic differs"),
        "{out}"
    );
    assert!(out.contains("mode: trace Heating, logic Fault"), "{out}");
    assert!(out.contains(not_compared), "{out}");
}

/// Heater v1 with an `enabled` field: off until enabled, and `init` leaves
/// it disabled.
fn with_enabled(heater: &str) -> String {
    heater
        .replace(
            "type State = { mode: Mode, temp: int }",
            "type State = { mode: Mode, temp: int, enabled: bool }",
        )
        .replace(
            "pure val init: State = { mode: Off, temp: 20 }",
            "pure val init: State = { mode: Off, temp: 20, enabled: false }",
        )
        .replace(
            "val mode = match s.mode {",
            "val mode = if (not(s.enabled)) Off else match s.mode {",
        )
        .replace(
            "{ state: { mode: mode, temp: temp }",
            "{ state: { mode: mode, temp: temp, enabled: s.enabled }",
        )
}

/// A v1 trace on a spec whose node `State` has a field more, which the
/// system spec sets outside the module's `init` and `step`: in `init`
/// (`H::init.with(...)`) or after the step (`r.state.with(...)`). Both specs
/// still break `safe`, but the logic, started from the module's `init`, never
/// enables the heater and would leave the counterexample. Replay cannot see
/// the field in the trace, so it gives no verdict instead of a PASS.
#[test]
fn replay_host_gives_no_verdict_when_the_system_sets_a_field_the_trace_lacks() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let out = slop(
        project.path(),
        &quint,
        &["trace", "--spec", "quint/thermostat/system_v1.qnt"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let trace = project
        .path()
        .join("quint/traces/thermostat/system_v1.itf.json");
    let dir = project.path().join("quint/thermostat");
    let v1 = fs::read_to_string(dir.join("heater_v1.qnt")).unwrap();
    fs::write(dir.join("heater_v3.qnt"), with_enabled(&v1)).unwrap();
    let system = fs::read_to_string(dir.join("system_v1.qnt"))
        .unwrap()
        .replace("./heater_v1\"", "./heater_v3\"");
    let enabled_at_init = system.replace(
        "heater' = H::init,",
        "heater' = H::init.with(\"enabled\", true),",
    );
    let enabled_after_step = system.replace(
        "heater' = r.state,",
        "heater' = r.state.with(\"enabled\", true),",
    );
    assert_ne!(enabled_at_init, system);
    assert_ne!(enabled_after_step, system);
    fs::write(dir.join("system_v3.qnt"), enabled_at_init).unwrap();
    fs::write(dir.join("system_v4.qnt"), enabled_after_step).unwrap();

    for (spec, why) in [
        (
            "system_v3.qnt",
            "action `init` does not set `heater'` to `<alias>::init`",
        ),
        (
            "system_v4.qnt",
            "action `tick` sets `heater'` to something other than",
        ),
    ] {
        let out = replay(
            project.path(),
            &quint,
            &trace,
            "heater",
            &format!("quint/thermostat/{spec}"),
        );
        let out_text = text(&out);
        assert_eq!(out.status.code(), Some(3), "{spec}: {out_text}");
        assert!(
            out_text.contains("lacks the state field(s) enabled"),
            "{spec}: {out_text}"
        );
        assert!(out_text.contains(why), "{spec}: {out_text}");
        assert!(!out_text.contains("PASS"), "{spec}: {out_text}");
    }
}

#[test]
fn replay_host_rejects_bad_input_with_clear_errors() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let repo = Path::new(REPO);
    let v1 = "quint/tank_pump/system_v1.qnt";
    let trace = repo.join("quint/traces/v1.itf.json");
    let dir = tempfile::tempdir().unwrap();

    let out = replay(repo, &quint, &trace, "heater", v1);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("no node `heater` in slop.toml. Nodes: controller, tank, cistern"),
        "{}",
        text(&out)
    );

    let missing = dir.path().join("missing.itf.json");
    let out = replay(repo, &quint, &missing, "controller", v1);
    assert!(!out.status.success());
    assert!(text(&out).contains("cannot read trace"), "{}", text(&out));

    let not_itf = dir.path().join("not.itf.json");
    fs::write(&not_itf, r#"{"vars": []}"#).unwrap();
    let out = replay(repo, &quint, &not_itf, "controller", v1);
    assert!(!out.status.success());
    assert!(text(&out).contains("is not an ITF trace"), "{}", text(&out));

    // A trace that disagrees with the logic of its own spec is a bug, not a pass.
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&trace).unwrap()).unwrap();
    json["states"][5]["ctrl"]["tank"] = serde_json::json!({"#bigint": "999"});
    let tampered = dir.path().join("tampered.itf.json");
    fs::write(&tampered, json.to_string()).unwrap();
    let out = replay(repo, &quint, &tampered, "controller", v1);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("differs from the trace of its own spec at step 5"),
        "{}",
        text(&out)
    );

    // With the fixed spec, replay still checks the trace on its own spec first.
    let out = replay(
        repo,
        &quint,
        &tampered,
        "controller",
        "quint/tank_pump/system_v2.qnt",
    );
    assert!(!out.status.success());
    assert!(
        text(&out).contains("the spec of the trace, differs from the trace at step 5"),
        "{}",
        text(&out)
    );

    // Without its spec, a counterexample cannot be checked.
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&trace).unwrap()).unwrap();
    json["#meta"].as_object_mut().unwrap().remove("source");
    let sourceless = dir.path().join("sourceless.itf.json");
    fs::write(&sourceless, json.to_string()).unwrap();
    let out = replay(
        repo,
        &quint,
        &sourceless,
        "controller",
        "quint/tank_pump/system_v2.qnt",
    );
    assert!(!out.status.success());
    assert!(
        text(&out).contains("is a counterexample without `#meta.source`"),
        "{}",
        text(&out)
    );

    // An unknown action name: replay cannot tell whether it steps the node.
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&trace).unwrap()).unwrap();
    json["states"][7]["mbt::actionTaken"] = serde_json::json!("");
    let unnamed = dir.path().join("unnamed.itf.json");
    fs::write(&unnamed, json.to_string()).unwrap();
    let out = replay(repo, &quint, &unnamed, "tank", v1);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("at step 7: the step has no action name"),
        "{}",
        text(&out)
    );

    // A delay fault hides how many LEVEL frames reached the controller.
    let mut json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&trace).unwrap()).unwrap();
    json["states"][20]["faults"] = serde_json::json!({"#set": [
        {"tag": "Delay", "value": {"tag": "Tank", "value": {"#tup": []}}}
    ]});
    let delayed = dir.path().join("delayed.itf.json");
    fs::write(&delayed, json.to_string()).unwrap();
    let out = replay(repo, &quint, &delayed, "controller", v1);
    assert!(!out.status.success());
    assert!(
        text(&out).contains(
            "cannot derive the inputs of node `controller` at step 21: a Delay fault is on"
        ),
        "{}",
        text(&out)
    );
}

/// A trace of the thermostat v2 spec that holds the invariant, from `quint run`.
fn ok_trace(project: &Path, quint: &Path) -> std::path::PathBuf {
    let out = project.join("ok.itf.json");
    let run = Command::new(quint)
        .args([
            "run",
            "quint/thermostat/system_v2.qnt",
            "--invariant=safe",
            "--max-steps=15",
            "--max-samples=1",
            "--seed=1",
            "--mbt",
            "--out-itf=ok.itf.json",
        ])
        .current_dir(project)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    out
}

#[test]
fn replay_host_says_which_outputs_it_cannot_compare() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    let trace = ok_trace(project.path(), &quint);

    // Rename the trace variable that holds the output `heat`.
    let renamed = fs::read_to_string(&trace)
        .unwrap()
        .replace("\"heat\"", "\"h\"");
    fs::write(&trace, renamed).unwrap();
    let out = replay(
        project.path(),
        &quint,
        &trace,
        "heater",
        "quint/thermostat/system_v2.qnt",
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("not compared: output heat has no variable in the trace"),
        "{}",
        text(&out)
    );
}

#[test]
fn replay_host_never_guesses_an_input_that_decides_the_verdict() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    // The heater no longer stores the reading, so `temp` is not in its state.
    let heater = project.path().join("quint/thermostat/heater_v2.qnt");
    let source = fs::read_to_string(&heater)
        .unwrap()
        .replace(
            "type State = { mode: Mode, temp: int }",
            "type State = { mode: Mode, n: int }",
        )
        .replace(
            "pure val init: State = { mode: Off, temp: 20 }",
            "pure val init: State = { mode: Off, n: 0 }",
        )
        .replace(
            "val temp = if (i.has_temp) i.temp else s.temp",
            "val temp = i.temp",
        )
        .replace(
            "{ state: { mode: mode, temp: temp }",
            "{ state: { mode: mode, n: 0 }",
        );
    fs::write(&heater, source).unwrap();
    // The reading goes through a set, which replay does not compute.
    rewrite(
        project.path(),
        "quint/thermostat/system_v2.qnt",
        &[(
            "temp: reading }",
            "temp: Set(reading).fold(0, (_, x) => x) }",
        )],
    );
    let trace = ok_trace(project.path(), &quint);

    let out = replay(
        project.path(),
        &quint,
        &trace,
        "heater",
        "quint/thermostat/system_v2.qnt",
    );
    // No verdict, not a failure: the logic was never judged.
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(
        text(&out).contains("depends on the input(s) temp"),
        "{}",
        text(&out)
    );
}

#[test]
fn replay_host_resolves_a_helper_in_its_own_module() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    let repo = Path::new(REPO);
    copy_dir(
        &repo.join("quint/tank_pump"),
        &project.path().join("quint/tank_pump"),
    );
    fs::create_dir_all(project.path().join("quint/traces")).unwrap();
    fs::copy(
        repo.join("quint/traces/v1.itf.json"),
        project.path().join("quint/traces/v1.itf.json"),
    )
    .unwrap();
    fs::copy(repo.join("slop.toml"), project.path().join("slop.toml")).unwrap();
    // A helper with the name of a system helper, in a module the tank does not use.
    let controller = project.path().join("quint/tank_pump/controller_v2.qnt");
    let mut source = fs::read_to_string(&controller).unwrap();
    let end = source.rfind('}').unwrap();
    source.insert_str(end, "  pure def tick_with(x: int): int = x\n");
    fs::write(&controller, source).unwrap();

    let out = replay(
        project.path(),
        &quint,
        &project.path().join("quint/traces/v1.itf.json"),
        "tank",
        "quint/tank_pump/system_v2.qnt",
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("NOT INVOLVED"), "{}", text(&out));
}

#[test]
fn replay_host_exits_3_on_power_return_restart() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let repo = Path::new(REPO);
    let mut trace: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(repo.join("quint/traces/v1.itf.json")).unwrap())
            .unwrap();
    let states = trace["states"].as_array_mut().unwrap();
    states.truncate(4);
    let mut cut = states[2].clone();
    cut["mbt::actionTaken"] = serde_json::json!("fault_on");
    cut["faults"] = serde_json::json!({
        "#set": [{ "tag": "Power", "value": { "tag": "Tank", "value": { "#tup": [] } } }]
    });
    let mut restore = states[3].clone();
    restore["mbt::actionTaken"] = serde_json::json!("fault_off");
    restore["faults"] = serde_json::json!({ "#set": [] });
    states[2] = cut;
    states[3] = restore;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("power_restart.itf.json");
    fs::write(&path, serde_json::to_string(&trace).unwrap()).unwrap();

    let out = replay(repo, &quint, &path, "tank", "quint/tank_pump/system_v2.qnt");
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
}

/// The guard reads `door` from a system variable and `cmd` from a `nondet`
/// pick, both sum types. Replay reads both from the trace.
#[test]
fn replay_host_binds_inputs_from_system_variables_and_picks() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(GUARD), project.path());
    let out = slop(
        project.path(),
        &quint,
        &["trace", "--spec", "quint/guard/system_v1.qnt"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let trace = project.path().join("quint/traces/guard/system_v1.itf.json");

    let v1 = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_v1.qnt",
    );
    assert_eq!(v1.status.code(), Some(1), "{}", text(&v1));
    assert!(
        text(&v1).contains("the logic reproduces the violation"),
        "{}",
        text(&v1)
    );

    let v2 = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_v2.qnt",
    );
    assert!(v2.status.success(), "{}", text(&v2));
    assert!(text(&v2).contains("PASS"), "{}", text(&v2));
}

#[test]
fn replay_host_names_a_sum_type_input_it_cannot_bind_and_exits_3() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(GUARD), project.path());
    let out = slop(
        project.path(),
        &quint,
        &["trace", "--spec", "quint/guard/system_v1.qnt"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let trace = project.path().join("quint/traces/guard/system_v1.itf.json");
    // `cmd` now depends on a set, which replay does not compute.
    rewrite(
        project.path(),
        "quint/guard/system_v2.qnt",
        &[(
            "cmd: cmd }",
            "cmd: if (Set(t).contains(t)) cmd else G::Halt }",
        )],
    );

    let out = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_v2.qnt",
    );
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(text(&out).contains("input `cmd`"), "{}", text(&out));
}

/// Writes the guard trace of `spec` in a copy of the guard fixture.
fn guard_trace(quint: &Path, spec: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(GUARD), project.path());
    let out = slop(project.path(), quint, &["trace", "--spec", spec]);
    assert!(out.status.success(), "{}", text(&out));
    let name = Path::new(spec).file_stem().unwrap().to_str().unwrap();
    let trace = project
        .path()
        .join(format!("quint/traces/guard/{name}.itf.json"));
    (project, trace)
}

/// `command` binds `nondet cmd`; `tick` passes the system variable `cmd` and
/// clears it. Replay must read the variable before the tick: a pick of
/// another action, or the variable after the tick, gives the wrong verdict.
#[test]
fn replay_host_reads_a_variable_that_a_pick_of_another_action_shares_a_name_with() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = guard_trace(&quint, "quint/guard/system_latch_v1.qnt");
    let v1 = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_latch_v1.qnt",
    );
    assert_eq!(v1.status.code(), Some(1), "{}", text(&v1));
    assert!(
        text(&v1).contains("the logic reproduces the violation"),
        "{}",
        text(&v1)
    );
    let v2 = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_latch_v2.qnt",
    );
    assert!(v2.status.success(), "{}", text(&v2));
}

/// A helper's parameter `door` hides the system variable `door`. Replay must
/// not read the variable: it names the input and exits 3.
#[test]
fn replay_host_does_not_read_a_variable_that_a_parameter_hides() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = guard_trace(&quint, "quint/guard/system_v1.qnt");
    let out = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_param.qnt",
    );
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(text(&out).contains("input `door`"), "{}", text(&out));
    assert!(text(&out).contains("action `tick`"), "{}", text(&out));
}

/// A `val door` in the action hides the system variable `door`.
#[test]
fn replay_host_does_not_read_a_variable_that_a_val_hides() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = guard_trace(&quint, "quint/guard/system_v1.qnt");
    let system = project.path().join("quint/guard/system_v2.qnt");
    // The `val` scope ends before `door' = door`: Quint mixes up a primed
    // variable with a local of the same name in scope.
    let source = fs::read_to_string(&system).unwrap().replace(
        "val r = G::step(guard, { now_ms: t, door: door, cmd: cmd })",
        "val r = { val door = G::Closed G::step(guard, { now_ms: t, door: door, cmd: cmd }) }",
    );
    fs::write(&system, source).unwrap();
    let out = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_v2.qnt",
    );
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(text(&out).contains("input `door`"), "{}", text(&out));
}

/// A pick whose value is not a variant of the input type has no verdict.
#[test]
fn replay_host_exits_3_on_a_pick_that_does_not_fit_the_input() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = guard_trace(&quint, "quint/guard/system_v1.qnt");
    let mut itf: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&trace).unwrap()).unwrap();
    let mut tampered = false;
    for state in itf["states"].as_array_mut().unwrap() {
        let pick = &mut state["mbt::nondetPicks"]["cmd"];
        if pick["tag"] == "Some" {
            pick["value"]["tag"] = "Jog".into();
            tampered = true;
        }
    }
    assert!(tampered);
    fs::write(&trace, serde_json::to_string(&itf).unwrap()).unwrap();
    let out = replay(
        project.path(),
        &quint,
        &trace,
        "guard",
        "quint/guard/system_v2.qnt",
    );
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    let text = text(&out);
    assert!(text.contains("input `cmd`"), "{text}");
    assert!(text.contains("`Jog` is not a variant"), "{text}");
}

/// Quint keeps one pick per `nondet` name and step. Here `tick` reads the door
/// as `seen`, always `Closed`, and another binding of `seen` in the same step,
/// around `tick` or beside it, picks `Open`. That is the pick in the trace. On
/// `Open`, v2 would leave the counterexample, but it never got `Open`.
#[test]
fn replay_host_gives_no_verdict_on_a_pick_that_the_step_binds_twice() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let around = "{ nondet seen = Set(G::Open).oneOf() any { tick, open_door, close_door } }";
    let beside = "any { all { tick, look }, open_door, close_door }
  action look = { nondet seen = Set(G::Open).oneOf() seen == G::Open }";
    for step in [around, beside] {
        let project = tempfile::tempdir().unwrap();
        copy_dir(Path::new(GUARD), project.path());
        let [v1, v2] = ["quint/guard/system_v1.qnt", "quint/guard/system_v2.qnt"];
        for spec in [v1, v2] {
            let path = project.path().join(spec);
            let source = fs::read_to_string(&path)
                .unwrap()
                .replace(
                    "nondet cmd",
                    "nondet seen = Set(G::Closed).oneOf()\n    nondet cmd",
                )
                .replace("door: door, cmd", "door: seen, cmd")
                .replace("any { tick, open_door, close_door }", step);
            fs::write(&path, source).unwrap();
        }
        let out = slop(project.path(), &quint, &["trace", "--spec", v1]);
        assert!(out.status.success(), "{}", text(&out));
        let trace = project.path().join("quint/traces/guard/system_v1.itf.json");
        let out = replay(project.path(), &quint, &trace, "guard", v2);
        let log = text(&out);
        assert_eq!(out.status.code(), Some(3), "{step}: {log}");
        assert!(log.contains("input `door`"), "{step}: {log}");
        assert!(log.contains("`nondet seen`"), "{step}: {log}");
    }
}

/// A `nondet` in a `def`, a `val` or an `if` condition runs in the same step
/// as the pick of the action. The trace keeps one pick of the name, so replay
/// would read `p` as 900 where the spec has 1, or the reverse. Node v2 turns
/// `On` only on a value that the run never gave it.
#[test]
fn replay_host_gives_no_verdict_on_a_pick_that_a_def_a_val_or_a_condition_binds_too() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let one = "{ nondet p = Set(1).oneOf()\n p";
    let step = |a: &str, b: &str| {
        format!("node' = N::step(node, {{ now_ms: now_ms + 100, a: {a}, b: {b} }}).state")
    };
    let pick = |body: &str| format!("{{ nondet p = Set(900).oneOf()\n {body} }}");
    let tick = |parts: &str| format!("all {{ now_ms' = now_ms + 100, {parts} }}");
    for (what, defs, action, on) in [
        (
            "a def that gives an input",
            format!("def low(k: int): bool = {one} > k }}"),
            pick(&tick(&step("p", "low(450)"))),
            "i.b",
        ),
        (
            "a val that gives an input",
            format!("val low = {one} > 450 }}"),
            pick(&tick(&step("p", "low"))),
            "i.b",
        ),
        (
            "a val beside the call",
            format!("val low = {one} < 450 }}"),
            tick(&format!("low, {}", pick(&step("p", "true")))),
            "i.a < 450",
        ),
        (
            "a condition around the call",
            String::new(),
            format!(
                "if ({one} < 450 }}) {} else {}",
                pick(&tick(&step("p - 901", "true"))),
                pick(&tick(&step("p - 902", "true")))
            ),
            "i.a == -2",
        ),
    ] {
        let project = tempfile::tempdir().unwrap();
        copy_dir(Path::new(GUARD), project.path());
        let dir = project.path().join("quint/guard");
        for (v, mode) in [("v1", "Off"), ("v2", &*format!("if ({on}) On else Off"))] {
            let node = format!(
                "module guard {{\n  type Mode = Off | On\n  type State = {{ mode: Mode }}\n  \
                 type Input = {{ now_ms: int, a: int, b: bool }}\n  type Output = {{ lamp: bool }}\n  \
                 pure val init: State = {{ mode: Off }}\n  \
                 pure def step(s: State, i: Input): {{ state: State, out: Output }} = {{\n    \
                 {{ state: {{ mode: {mode} }}, out: {{ lamp: false }} }}\n  }}\n}}\n"
            );
            fs::write(dir.join(format!("guard_{v}.qnt")), node).unwrap();
            let system = format!(
                "module system {{\n  import guard as N from \"./guard_{v}\"\n  var now_ms: int\n  \
                 var node: N::State\n  action init = all {{ now_ms' = 0, node' = N::init }}\n  \
                 {defs}\n  action tick = {action}\n  action step = tick\n  \
                 val safe = now_ms <= 300\n}}\n"
            );
            fs::write(dir.join(format!("system_{v}.qnt")), system).unwrap();
        }
        let [v1, v2] = ["quint/guard/system_v1.qnt", "quint/guard/system_v2.qnt"];
        let out = slop(project.path(), &quint, &["trace", "--spec", v1]);
        assert!(out.status.success(), "{what}: {}", text(&out));
        let trace = project.path().join("quint/traces/guard/system_v1.itf.json");
        let out = replay(project.path(), &quint, &trace, "guard", v2);
        let log = text(&out);
        assert_eq!(out.status.code(), Some(3), "{what}: {log}");
        assert!(log.contains("`nondet p` more than once"), "{what}: {log}");
    }
}

/// Edits a spec of a project copy. Every text to replace must be there.
fn rewrite(project: &Path, spec: &str, edits: &[(&str, &str)]) {
    let path = project.join(spec);
    let mut source = fs::read_to_string(&path).unwrap();
    for (from, to) in edits {
        assert!(source.contains(from), "{spec} has no `{from}`");
        source = source.replace(from, to);
    }
    fs::write(&path, source).unwrap();
}

const FENCE_V1: &str = "quint/fence/system_v1.qnt";
const FENCE_V2: &str = "quint/fence/system_v2.qnt";
/// The fence step of both system specs, and its input `breach`.
const FENCE_STEP: &str = "F::step(fence, { now_ms: t, breach: outside and not(home) })";
const BREACH: &str = "breach: outside and not(home) }";

/// The fence project with edits in each system spec, and the trace of v1.
fn fence_trace(
    quint: &Path,
    v1: &[(&str, &str)],
    v2: &[(&str, &str)],
) -> (tempfile::TempDir, std::path::PathBuf) {
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FENCE), project.path());
    rewrite(project.path(), FENCE_V1, v1);
    rewrite(project.path(), FENCE_V2, v2);
    let out = slop(project.path(), quint, &["trace", "--spec", FENCE_V1]);
    assert!(out.status.success(), "{}", text(&out));
    let trace = project.path().join("quint/traces/fence/system_v1.itf.json");
    (project, trace)
}

/// Asserts that v1 follows its own counterexample to the end (exit 1) and
/// that v2 leaves it at the first breach (exit 0).
fn assert_fence_verdicts(v1: &[(&str, &str)], v2: &[(&str, &str)]) {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = fence_trace(&quint, v1, v2);
    let v1 = replay(project.path(), &quint, &trace, "fence", FENCE_V1);
    let log = text(&v1);
    assert_eq!(v1.status.code(), Some(1), "{log}");
    assert!(log.contains("the logic reproduces the violation"), "{log}");
    let v2 = replay(project.path(), &quint, &trace, "fence", FENCE_V2);
    let log = text(&v2);
    assert_eq!(v2.status.code(), Some(0), "{log}");
    assert!(log.contains("home: trace false, logic true"), "{log}");
    assert!(log.contains("PASS: the logic leaves"), "{log}");
}

/// Issue 109, the shape of the ArduPilot fence audit: the trace action `step`
/// only names `tick`, and the fence input `breach` is built from a `val` on
/// the next drone state, which the `step` of the drone module gives.
#[test]
fn replay_host_computes_an_input_that_comes_from_a_val() {
    assert_fence_verdicts(&[], &[]);
}

/// v1 passes a field of a record that a `val` updates. v2 passes an `if`
/// with a helper call.
#[test]
fn replay_host_computes_a_record_field_an_if_and_a_helper_call() {
    assert_fence_verdicts(
        &[
            (
                "    val r = F::step",
                "    val none = { far: false, pos: d.pos }\n    \
                 val view = { ...none, far: outside and not(home) }\n    val r = F::step",
            ),
            (BREACH, "breach: view.far }"),
        ],
        &[
            (
                "  var now_ms: int",
                "  pure def beyond(pos: int, limit: int): bool = pos > limit\n  var now_ms: int",
            ),
            (
                BREACH,
                "breach: if (home) false else beyond(d.pos, LIMIT) }",
            ),
        ],
    );
}

/// v1 builds the whole input record in a `val`, v2 in a helper whose
/// parameter `far` is an expression of the action.
#[test]
fn replay_host_computes_an_input_record_built_outside_the_call() {
    assert_fence_verdicts(
        &[(
            "val r = F::step(fence, { now_ms: t, breach: outside and not(home) })",
            "val seen = { now_ms: t, breach: outside and not(home) }\n    \
             val r = F::step(fence, seen)",
        )],
        &[
            (
                "  var now_ms: int",
                "  pure def sense(time: int, pos: int, far: bool): F::Input =\n    \
                 { now_ms: time, breach: pos > LIMIT and far }\n  var now_ms: int",
            ),
            (FENCE_STEP, "F::step(fence, sense(t, d.pos, not(home)))"),
        ],
    );
}

/// Two actions share one action that calls `step`. The trace names the
/// outer ones, so `drift` has the value that each of them passes.
#[test]
fn replay_host_follows_an_action_that_two_actions_share() {
    let shared = [
        (
            "  action tick = {\n    nondet drift = 0.to(2).oneOf()\n",
            "  action tick = { nondet push = 0.to(1).oneOf() fly(push) }\n  \
             action gust = fly(2)\n  action fly(drift: int): bool = {\n",
        ),
        ("action step = tick", "action step = any { tick, gust }"),
    ];
    assert_fence_verdicts(&shared, &shared);
}

/// The guard inputs are sum types: `door` comes through a `val` and a
/// `match`, `cmd` through a `val` and an `if`.
#[test]
fn replay_host_computes_sum_type_inputs() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(GUARD), project.path());
    let (v1, v2) = ("quint/guard/system_v1.qnt", "quint/guard/system_v2.qnt");
    for spec in [v1, v2] {
        rewrite(
            project.path(),
            spec,
            &[(
                "    val r = G::step(guard, { now_ms: t, door: door, cmd: cmd })",
                "    val seen = match door { | Open => G::Open | Closed => G::Closed }\n    \
                 val order = if (now_ms >= 0) cmd else G::Halt\n    \
                 val r = G::step(guard, { now_ms: t, door: seen, cmd: order })",
            )],
        );
    }
    let out = slop(project.path(), &quint, &["trace", "--spec", v1]);
    assert!(out.status.success(), "{}", text(&out));
    let trace = project.path().join("quint/traces/guard/system_v1.itf.json");
    for (spec, code, verdict) in [(v1, 1, "reproduces the violation"), (v2, 0, "PASS")] {
        let out = replay(project.path(), &quint, &trace, "guard", spec);
        let log = text(&out);
        assert_eq!(out.status.code(), Some(code), "{spec}: {log}");
        assert!(log.contains(verdict), "{spec}: {log}");
    }
}

/// Each edit gives v2 a `breach` that replay does not know, and v2 decides
/// on `breach`. Replay says why and gives no verdict. The trace is of v1.
#[test]
fn replay_host_gives_no_verdict_on_an_input_it_cannot_compute() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = fence_trace(&quint, &[], &[]);
    let v2 = fs::read_to_string(project.path().join(FENCE_V2)).unwrap();
    let step = format!("val r = {FENCE_STEP}");
    let two = format!("val probe = F::step(fence, {{ now_ms: t, breach: false }})\n    {step}");
    let a_set = [(BREACH, "breach: Set(d.pos).exists(p => p > LIMIT) }")];
    let a_pick_of_v2 = [
        (
            "    val t =",
            "    nondet wind = 0.to(1).oneOf()\n    val t =",
        ),
        (BREACH, "breach: d.pos + wind > LIMIT }"),
    ];
    let an_overflow = [(BREACH, "breach: t * 9223372036854775807 > LIMIT }")];
    let two_calls = [(step.as_str(), two.as_str())];
    // A second call in a part that replay does not compute.
    let call = "F::step(fence, { now_ms: t, breach: far }).out.home";
    let branch = format!(
        "val far = false\n    val probe = if (Set(1).contains(1)) {call} else false\n    {step}"
    );
    let local = format!("def ask(far) = {call}\n    val probe = ask(false)\n    {step}");
    let in_a_branch = [(step.as_str(), branch.as_str())];
    let in_an_operator = [(step.as_str(), local.as_str())];
    // The visible call passes a literal, the other one hides in an import.
    fs::write(
        project.path().join("quint/fence/probe.qnt"),
        "module probe {\n  import fence as F from \"./fence_v2\"\n  \
         pure def ask(s: F::State, t: int): bool =\n    \
         F::step(s, { now_ms: t, breach: false }).out.home\n}\n",
    )
    .unwrap();
    let named = format!("val probe = ask(fence, t)\n    {step}");
    let in_an_import = [
        (
            "  import drone as D",
            "  import probe.ask from \"./probe\"\n  import drone as D",
        ),
        (step.as_str(), named.as_str()),
        (BREACH, "breach: true }"),
    ];
    for (edits, why) in [
        (&a_set[..], "`exists`"),
        (&a_pick_of_v2, "`wind`"),
        (&an_overflow, "64 bits"),
        (&two_calls, "more than once"),
        (&in_a_branch, "can call `step` too"),
        (&in_an_operator, "can call `step` too"),
        (&in_an_import, "can call `step` too"),
    ] {
        fs::write(project.path().join(FENCE_V2), &v2).unwrap();
        rewrite(project.path(), FENCE_V2, edits);
        let out = replay(project.path(), &quint, &trace, "fence", FENCE_V2);
        let log = text(&out);
        assert_eq!(out.status.code(), Some(3), "{why}: {log}");
        assert!(!log.contains("generator"), "{why}: {log}");
        // It names the input and the action, and says how to make it readable.
        for part in ["breach in action `step`", why, "Set(expr).oneOf()"] {
            assert!(log.contains(part), "no `{part}` in {log}");
        }
    }
}

/// The trace names `tick` for a step that also runs `look`. That `look` picks
/// a `drift` too, which is the pick in the trace, or calls the `step` of the
/// fence with another input. Replay gives no verdict: not on the counterexample
/// of v1, where the wrong input would blame the generator, and not on v2.
#[test]
fn replay_host_gives_no_verdict_when_a_step_runs_an_action_beside_the_named_one() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    for look in [
        "nondet drift = Set(7).oneOf() drift == 7",
        "F::step(fence, { now_ms: now_ms, breach: false }).out.home == false",
    ] {
        let step =
            format!("action look = {{ {look} }}\n  action step = any {{ all {{ tick, look }} }}");
        let edit = [("action step = tick", step.as_str())];
        let (project, trace) = fence_trace(&quint, &edit, &edit);
        for spec in [FENCE_V1, FENCE_V2] {
            let out = replay(project.path(), &quint, &trace, "fence", spec);
            let log = text(&out);
            assert_eq!(out.status.code(), Some(3), "{spec}: {log}");
            assert!(log.contains("action `tick`"), "{spec}: {log}");
        }
    }
}

/// The input that a spec computes is what that spec passes, not what the
/// trace's own spec passed. Here the edited spec has a lower limit, so it
/// sees a breach that the run never had. With the fixed logic that would read
/// as a PASS that the logic did not earn: no verdict, also when the fix gives
/// the input a new name. With the logic of v1, which followed the trace on its
/// true inputs, the node is not involved.
#[test]
fn replay_host_does_not_judge_a_node_on_inputs_that_the_trace_never_had() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let lower = ("pure val LIMIT = 3", "pure val LIMIT = 1");
    let (project, trace) = fence_trace(&quint, &[], &[lower]);
    let out = replay(project.path(), &quint, &trace, "fence", FENCE_V2);
    let log = text(&out);
    assert_eq!(out.status.code(), Some(3), "{log}");
    assert!(log.contains("input `breach`"), "{log}");
    assert!(!log.contains("PASS"), "{log}");

    let logic = "quint/fence/fence_v2.qnt";
    let renamed = [("breach: bool", "far: bool"), ("i.breach", "i.far")];
    rewrite(project.path(), logic, &renamed);
    rewrite(project.path(), FENCE_V2, &[("breach: ", "far: ")]);
    let out = replay(project.path(), &quint, &trace, "fence", FENCE_V2);
    let log = text(&out);
    assert_eq!(out.status.code(), Some(3), "{log}");
    assert!(log.contains("does not pass this input"), "{log}");
    rewrite(project.path(), FENCE_V2, &[("far: ", "breach: ")]);

    rewrite(
        project.path(),
        FENCE_V2,
        &[("./fence_v2\"", "./fence_v1\"")],
    );
    let out = replay(project.path(), &quint, &trace, "fence", FENCE_V2);
    let log = text(&out);
    assert_eq!(out.status.code(), Some(0), "{log}");
    assert!(log.contains("NOT INVOLVED"), "{log}");
}

/// A run of the fence v2 that holds the invariant, replayed on a spec with
/// the same logic and a lower limit. That spec computes breaches that the run
/// never had. The logic is the one that made the trace, so it is no FAIL. A
/// trace that does not name its spec cannot show that: no verdict.
#[test]
fn replay_host_does_not_fail_a_trace_on_inputs_that_it_never_had() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FENCE), project.path());
    let trace = project.path().join("ok.itf.json");
    let run = Command::new(&quint)
        .args(["run", FENCE_V2, "--invariant=safe", "--max-steps=10"])
        .args(["--max-samples=1", "--seed=1", "--mbt"])
        .arg("--out-itf=ok.itf.json")
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let lower = "quint/fence/system_low.qnt";
    fs::copy(project.path().join(FENCE_V2), project.path().join(lower)).unwrap();
    rewrite(
        project.path(),
        lower,
        &[("pure val LIMIT = 3", "pure val LIMIT = 0")],
    );

    for spec in [FENCE_V2, lower] {
        let out = replay(project.path(), &quint, &trace, "fence", spec);
        let log = text(&out);
        assert_eq!(out.status.code(), Some(0), "{spec}: {log}");
        assert!(log.contains("matches all 10 steps"), "{spec}: {log}");
    }

    let mut itf: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&trace).unwrap()).unwrap();
    itf["#meta"].as_object_mut().unwrap().remove("source");
    fs::write(&trace, itf.to_string()).unwrap();
    let out = replay(project.path(), &quint, &trace, "fence", lower);
    let log = text(&out);
    assert_eq!(out.status.code(), Some(3), "{log}");
    assert!(log.contains("#meta.source"), "{log}");
}

/// v1 always passes the guard an open door, and ignores it. v2 stops the blade
/// on an open door, but its spec passes another one: a constant, a computed
/// value or a variable. On a closed door v2 follows every step of v1, with a
/// violation or without. On the door that the run had it would not: no verdict.
#[test]
fn replay_host_gives_no_verdict_when_v2_passes_another_value_than_the_run() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (v1, v2) = ("quint/guard/system_v1.qnt", "quint/guard/system_v2.qnt");
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(GUARD), project.path());
    let fixed = fs::read_to_string(project.path().join(v2)).unwrap();
    rewrite(
        project.path(),
        v1,
        &[("door: door, cmd", "door: G::Open, cmd")],
    );
    let out = slop(project.path(), &quint, &["trace", "--spec", v1]);
    assert!(out.status.success(), "{}", text(&out));
    let run = Command::new(&quint)
        .args(["run", v1, "--invariant=true", "--max-steps=5"])
        .args(["--max-samples=1", "--seed=1", "--mbt"])
        .arg("--out-itf=ok.itf.json")
        .current_dir(project.path())
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    for door in [
        "door: G::Closed, cmd",
        "door: if (now_ms < 0) G::Open else G::Closed, cmd",
        "door: door, cmd",
    ] {
        fs::write(project.path().join(v2), &fixed).unwrap();
        rewrite(project.path(), v2, &[("door: door, cmd", door)]);
        for trace in ["quint/traces/guard/system_v1.itf.json", "ok.itf.json"] {
            let out = replay(
                project.path(),
                &quint,
                &project.path().join(trace),
                "guard",
                v2,
            );
            let log = text(&out);
            assert_eq!(out.status.code(), Some(3), "{door}, {trace}: {log}");
            assert!(log.contains("input `door`"), "{door}, {trace}: {log}");
        }
    }
}

/// Runs `slop trace` on a spec of the `dial` fixture and returns the trace.
fn dial_trace(quint: &Path, spec: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(DIAL), project.path());
    let out = slop(project.path(), quint, &["trace", "--spec", spec]);
    assert!(out.status.success(), "{}", text(&out));
    let name = Path::new(spec).file_stem().unwrap().to_str().unwrap();
    let trace = project
        .path()
        .join(format!("quint/traces/dial/{name}.itf.json"));
    (project, trace)
}

/// Asserts no verdict (exit 3) that names the node, the input and the action.
fn assert_unbound(out: &Output, spec: &str) {
    let log = text(out);
    assert_eq!(out.status.code(), Some(3), "{spec}: {log}");
    assert!(log.contains("node `dial`"), "{spec}: {log}");
    assert!(log.contains("code in action `step`"), "{spec}: {log}");
    assert!(!log.contains("generator"), "{spec}: {log}");
}

/// The dial input `code` is unknown, and the logic compares it with 7, a
/// value that replay never tries. Every tried value gives the same verdict,
/// and that verdict is wrong: v2 truly leaves the v1 counterexample (a false
/// FAIL), and the inverted fix truly follows it (a false PASS). Replay must
/// give no verdict. The logic of the trace's own spec follows the trace with
/// any input, so its FAIL stays exact.
#[test]
fn replay_host_gives_no_verdict_on_a_value_that_no_fill_tries() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = dial_trace(&quint, "quint/dial/system_v1.qnt");
    for spec in [
        "quint/dial/system_v2.qnt",
        "quint/dial/system_late.qnt",
        "quint/dial/system_inverted.qnt",
    ] {
        assert_unbound(&replay(project.path(), &quint, &trace, "dial", spec), spec);
    }
    let out = replay(
        project.path(),
        &quint,
        &trace,
        "dial",
        "quint/dial/system_v1.qnt",
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("the logic reproduces the violation"),
        "{}",
        text(&out)
    );
}

/// The `late` dial opens at step 1 of its own trace, on the code 7. No tried
/// value opens it, so the logic differs at step 1 with every value: the same
/// difference, but from the value replay tried, not from the generator.
#[test]
fn replay_host_gives_no_verdict_on_a_difference_that_every_fill_shares() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let (project, trace) = dial_trace(&quint, "quint/dial/system_late.qnt");
    for spec in ["quint/dial/system_late.qnt", "quint/dial/system_v1.qnt"] {
        assert_unbound(&replay(project.path(), &quint, &trace, "dial", spec), spec);
    }
}
