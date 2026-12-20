//! `slop usage`: reads agent logs from fixtures and sums tokens and estimated cost.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

const SESSION: &str = "11111111-aaaa-bbbb-cccc-000000000001";

fn slop(config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slop"))
        .args(args)
        .env("CLAUDE_CONFIG_DIR", config)
        .env("HOME", config)
        .env("SLOP_RUN_LEDGER", "off")
        .output()
        .unwrap()
}

fn json_of(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn assistant(request: &str, ts: &str, model: &str, usage: Value) -> String {
    json!({
        "type": "assistant", "requestId": request, "timestamp": ts, "sessionId": SESSION,
        "message": {"id": format!("m-{request}"), "model": model, "usage": usage},
    })
    .to_string()
}

fn lines(items: &[String]) -> String {
    items.join("\n") + "\n"
}

/// A project with a lead, a tagged analyst, a tagged refuter and an untagged subagent.
fn fixture(dir: &Path) -> std::path::PathBuf {
    let project = dir.join("projects").join("-work-app");
    let subs = project.join(SESSION).join("subagents");
    fs::create_dir_all(&subs).unwrap();
    let plain = |i, o| json!({"input_tokens": i, "output_tokens": o});
    let lead = lines(&[
        assistant(
            "r0",
            "2026-12-19T07:00:00.000Z",
            "claude-sonnet-5-5",
            plain(1_000_000, 0),
        ),
        assistant(
            "r1",
            "2026-12-19T08:00:05.000Z",
            "claude-sonnet-5-5",
            plain(1_000_000, 100_000),
        ),
        assistant(
            "r2",
            "2026-12-19T09:00:00.000Z",
            "claude-sonnet-5-5",
            plain(1, 1),
        ),
    ]);
    fs::write(project.join(format!("{SESSION}.jsonl")), lead).unwrap();
    let brief = |role: &str| {
        json!({"type": "user", "message": {"content": [
            {"type": "text", "text": format!("SLOP-AUDIT-TRACE: r-1 | acme/app | {role}\nDo the work.")}]}})
        .to_string()
    };
    let write_1h = json!({
        "input_tokens": 0, "output_tokens": 0, "cache_creation_input_tokens": 1_000_000,
        "cache_creation": {"ephemeral_1h_input_tokens": 1_000_000, "ephemeral_5m_input_tokens": 0},
    });
    let analyst = lines(&[
        brief("analyst"),
        assistant(
            "a1",
            "2026-12-19T08:10:00.000Z",
            "claude-opus-5-5",
            json!({"input_tokens": 10, "output_tokens": 5}),
        ),
        assistant(
            "a1",
            "2026-12-19T08:10:01.000Z",
            "claude-opus-5-5",
            json!({"input_tokens": 10, "output_tokens": 500}),
        ),
        assistant(
            "a2",
            "2026-12-19T08:20:00.000Z",
            "claude-opus-5-5",
            write_1h,
        ),
    ]);
    fs::write(subs.join("agent-aaa.jsonl"), analyst).unwrap();
    let refuter = lines(&[
        brief("refuter"),
        assistant(
            "f1",
            "2026-12-19T08:30:00.000Z",
            "mystery-model",
            plain(100, 100),
        ),
    ]);
    fs::write(subs.join("agent-bbb.jsonl"), refuter).unwrap();
    let other = lines(&[
        json!({"type": "user", "message": {"content": "no tag here"}}).to_string(),
        assistant(
            "o1",
            "2026-12-19T08:40:00.000Z",
            "claude-opus-5-5",
            plain(1, 1),
        ),
    ]);
    fs::write(subs.join("agent-ccc.jsonl"), other).unwrap();
    dir.to_path_buf()
}

fn run_json(config: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["usage", "--json", "--project", "/work/app"];
    args.extend_from_slice(extra);
    json_of(&slop(config, &args))["usage"].clone()
}

#[test]
fn newest_session_sums_lead_and_subagents() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let doc = run_json(&config, &[]);
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["totals"]["requests"], 7);
    let roles: Vec<_> = doc["by_role"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["analyst", "lead", "other", "refuter"]);
}

#[test]
fn duplicate_request_chunks_count_once_with_the_largest_output() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let doc = run_json(&config, &["--round", "r-1", "--target", "acme/app"]);
    let analyst = doc["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "analyst")
        .unwrap();
    assert_eq!(analyst["requests"], 2);
    assert_eq!(analyst["tokens"]["output"], 500);
    assert_eq!(analyst["tokens"]["cache_write"], 1_000_000);
    assert_eq!(analyst["tokens"]["cache_write_1h"], 1_000_000);
}

#[test]
fn one_hour_cache_write_uses_the_one_hour_price() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let doc = run_json(&config, &["--round", "r-1", "--target", "acme/app"]);
    let analyst = doc["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "analyst")
        .unwrap();
    // Opus 5.5: 1M 1h cache write is $8, 10 input and 500 output tokens add $0.01004.
    let cost = analyst["estimated_cost_usd"].as_f64().unwrap();
    assert!((cost - 8.01004).abs() < 1e-6, "{cost}");
}

#[test]
fn unknown_model_has_no_price_and_marks_the_total() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let doc = run_json(&config, &["--round", "r-1", "--target", "acme/app"]);
    let refuter = doc["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "refuter")
        .unwrap();
    assert!(refuter["estimated_cost_usd"].is_null());
    assert_eq!(doc["totals"]["cost_complete"], false);
    assert_eq!(doc["totals"]["unpriced_models"], json!(["mystery-model"]));
}

#[test]
fn round_keeps_the_lead_from_its_launch_request_to_the_last_subagent_request() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let doc = run_json(&config, &["--round", "r-1"]);
    let lead = doc["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "lead")
        .unwrap();
    assert_eq!(lead["requests"], 1);
}

#[test]
fn reports_hold_no_local_path_or_raw_session_id() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let out = slop(&config, &["usage", "--json", "--project", "/work/app"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains(SESSION));
    assert!(!text.contains("/work/app"));
    assert!(!text.contains(dir.path().to_str().unwrap()));
}

#[test]
fn rollup_sums_reports_and_counts_a_shared_run_once() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let a = dir.path().join("a.json");
    let b = dir.path().join("b.json");
    for (file, verdict) in [(&a, "CONFIRMED"), (&b, "NO-FINDING")] {
        let out = slop(
            &config,
            &[
                "usage",
                "--json",
                "--project",
                "/work/app",
                "--round",
                "r-1",
                "--target",
                "acme/app",
                "--verdict",
                verdict,
                "--out",
                file.to_str().unwrap(),
            ],
        );
        assert!(out.status.success());
    }
    let out = slop(
        &config,
        &[
            "usage",
            "--json",
            "--rollup",
            a.to_str().unwrap(),
            b.to_str().unwrap(),
        ],
    );
    let doc = json_of(&out)["usage"].clone();
    assert_eq!(doc["kind"], "rollup");
    assert_eq!(doc["round_id"], "r-1");
    assert_eq!(doc["totals"]["runs"], 2);
    assert_eq!(doc["audits"].as_array().unwrap().len(), 1);
}

#[test]
fn missing_logs_give_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let out = slop(dir.path(), &["usage", "--json", "--project", "/nowhere"]);
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        doc["message"]
            .as_str()
            .unwrap()
            .contains("no Claude Code logs")
    );
}

#[test]
fn antigravity_transcript_is_priced_only_when_the_model_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("transcript.jsonl");
    let entries = lines(&[
        json!({"type": "USER_INPUT", "content": "SLOP-AUDIT-TRACE: r-9 | acme/app | analyst\nGo"}).to_string(),
        json!({"type": "PLANNER_RESPONSE", "model": "gemini-unlisted-model", "input_tokens": "100",
               "cache_read_tokens": "5000", "output_tokens": "40", "created_at": "2026-12-19T08:00:00Z"}).to_string(),
        json!({"type": "GENERIC", "content": "tool output"}).to_string(),
    ]);
    fs::write(&file, entries).unwrap();
    let out = slop(
        dir.path(),
        &[
            "usage",
            "--json",
            "--harness",
            "antigravity",
            "--session",
            file.to_str().unwrap(),
        ],
    );
    let doc = json_of(&out)["usage"].clone();
    assert_eq!(doc["harness"], "antigravity");
    assert_eq!(doc["runs"][0]["role"], "analyst");
    assert_eq!(doc["runs"][0]["tokens"]["cache_read"], 5000);
    assert!(doc["runs"][0]["estimated_cost_usd"].is_null());
}

#[test]
fn antigravity_round_keeps_a_tagged_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("transcript.jsonl");
    let entries = lines(&[
        json!({"type": "USER_INPUT", "content": "SLOP-AUDIT-TRACE: r-9 | acme/app | analyst\nGo"})
            .to_string(),
        json!({"type": "PLANNER_RESPONSE", "model": "m", "input_tokens": "1", "output_tokens": "2",
               "created_at": "2026-12-19T08:00:00Z"})
        .to_string(),
    ]);
    fs::write(&file, entries).unwrap();
    let out = slop(
        dir.path(),
        &[
            "usage",
            "--json",
            "--harness",
            "antigravity",
            "--round",
            "r-9",
            "--session",
            file.to_str().unwrap(),
        ],
    );
    assert_eq!(json_of(&out)["usage"]["totals"]["requests"], 1);
}

#[test]
fn a_time_filter_rejects_a_loose_time() {
    let dir = tempfile::tempdir().unwrap();
    let config = fixture(dir.path());
    let out = slop(
        &config,
        &[
            "usage",
            "--json",
            "--project",
            "/work/app",
            "--since",
            "2026-12-19 08:00:00Z",
        ],
    );
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn thinking_tokens_and_compaction_iterations_are_recorded_without_double_billing() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("projects").join("-work-comp");
    fs::create_dir_all(&project).unwrap();
    let log = lines(&[
        // Two chunks for the same request with equal output: the second carries thinking_tokens.
        assistant(
            "t1",
            "2026-12-20T10:00:00.000Z",
            "claude-opus-5-5",
            json!({"input_tokens": 100, "output_tokens": 500}),
        ),
        assistant(
            "t1",
            "2026-12-20T10:00:01.000Z",
            "claude-opus-5-5",
            json!({
                "input_tokens": 100,
                "output_tokens": 500,
                "output_tokens_details": {"thinking_tokens": 300}
            }),
        ),
        // A normal response with a single message iteration must not double-count top-level usage.
        assistant(
            "m1",
            "2026-12-20T10:02:00.000Z",
            "claude-opus-5-5",
            json!({
                "input_tokens": 50,
                "output_tokens": 100,
                "output_tokens_details": {"thinking_tokens": 40},
                "iterations": [
                    {
                        "type": "message",
                        "input_tokens": 50,
                        "output_tokens": 100
                    }
                ]
            }),
        ),
        // A compaction response: top-level usage omits the compaction iteration; iterations sums both,
        // and top-level thinking_tokens is kept when iteration entries omit output_tokens_details.
        assistant(
            "c1",
            "2026-12-20T10:05:00.000Z",
            "claude-opus-5-5",
            json!({
                "input_tokens": 200,
                "output_tokens": 400,
                "output_tokens_details": {"thinking_tokens": 150},
                "iterations": [
                    {
                        "type": "compaction",
                        "input_tokens": 1000,
                        "output_tokens": 250,
                        "cache_read_input_tokens": 50000,
                        "cache_creation_input_tokens": 0
                    },
                    {
                        "type": "message",
                        "input_tokens": 200,
                        "output_tokens": 400,
                        "cache_read_input_tokens": 0,
                        "cache_creation_input_tokens": 1000,
                        "cache_creation": {"ephemeral_1h_input_tokens": 1000}
                    }
                ]
            }),
        ),
    ]);
    fs::write(project.join(format!("{SESSION}.jsonl")), log).unwrap();
    let report_path = dir.path().join("usage.json");
    let out = slop(
        dir.path(),
        &[
            "usage",
            "--json",
            "--project",
            "/work/comp",
            "--out",
            report_path.to_str().unwrap(),
        ],
    );
    let doc = json_of(&out)["usage"].clone();
    let t = &doc["totals"]["tokens"];
    assert_eq!(t["input"], 1350);
    assert_eq!(t["output"], 1250);
    assert_eq!(t["reasoning"], 490);
    assert_eq!(t["cache_read"], 50_000);
    assert_eq!(t["cache_write"], 1000);
    assert_eq!(t["cache_write_1h"], 1000);
    // Opus 5.5: 1350*4 + 1250*20 + 50000*0.2 + 1000*8 = 48400 / 1e6 = $0.0484 (no double bill on reasoning).
    let cost = doc["totals"]["estimated_cost_usd"].as_f64().unwrap();
    assert!((cost - 0.0484).abs() < 1e-6, "{cost}");

    // Rollup preserves reasoning tokens.
    let rolled = slop(
        dir.path(),
        &["usage", "--json", "--rollup", report_path.to_str().unwrap()],
    );
    let rolled_doc = json_of(&rolled)["usage"].clone();
    assert_eq!(rolled_doc["totals"]["tokens"]["reasoning"], 490);
}

#[test]
fn antigravity_effort_suffixed_model_is_priced() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("transcript.jsonl");
    let entries = lines(&[
        json!({"type": "PLANNER_RESPONSE", "model": "gemini-4-neon-medium", "input_tokens": 1_000_000,
               "cache_read_tokens": 0, "output_tokens": 0, "created_at": "2026-12-20T08:00:00Z"})
        .to_string(),
    ]);
    fs::write(&file, entries).unwrap();
    let out = slop(
        dir.path(),
        &[
            "usage",
            "--json",
            "--harness",
            "antigravity",
            "--session",
            file.to_str().unwrap(),
        ],
    );
    let doc = json_of(&out)["usage"].clone();
    assert_eq!(doc["totals"]["cost_complete"], true);
    let cost = doc["totals"]["estimated_cost_usd"].as_f64().unwrap();
    assert!((cost - 3.0).abs() < 1e-6, "{cost}");
}
