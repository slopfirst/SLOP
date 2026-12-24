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
    // `cmd` is now an expression: neither a variable nor a pick.
    let system = project.path().join("quint/guard/system_v2.qnt");
    let source = fs::read_to_string(&system)
        .unwrap()
        .replace("cmd: cmd }", "cmd: if (t > 0) cmd else G::Halt }");
    fs::write(&system, source).unwrap();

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

/// Issue 109, the shape of the ArduPilot fence audit: the trace action `step`
/// only names `tick`, and the fence input `breach` is built from a `val` on
/// the next drone state. Replay cannot read `breach` from the trace, so it
/// gives no verdict (exit 3), never a FAIL that blames the generator.
#[test]
fn replay_host_gives_no_verdict_when_an_input_comes_from_a_val() {
    let Some(quint) = require_quint() else {
        return;
    };
    if !require_cc() {
        return;
    }
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FENCE), project.path());
    let out = slop(
        project.path(),
        &quint,
        &["trace", "--spec", "quint/fence/system_v1.qnt"],
    );
    assert!(out.status.success(), "{}", text(&out));
    let trace = project.path().join("quint/traces/fence/system_v1.itf.json");
    for spec in ["quint/fence/system_v1.qnt", "quint/fence/system_v2.qnt"] {
        let out = replay(project.path(), &quint, &trace, "fence", spec);
        let log = text(&out);
        assert_eq!(out.status.code(), Some(3), "{spec}: {log}");
        assert!(log.contains("node `fence`"), "{spec}: {log}");
        assert!(log.contains("breach"), "{spec}: {log}");
        assert!(log.contains("action `step`"), "{spec}: {log}");
        assert!(!log.contains("generator"), "{spec}: {log}");
        // It says how to make the input readable.
        assert!(log.contains("Set(expr).oneOf()"), "{spec}: {log}");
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
