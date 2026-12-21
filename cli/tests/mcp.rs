//! `slop mcp`, driven over stdio JSON-RPC like an agent would drive it.
//!
//! Tests that need `quint` follow the rule in tests/common: they fail when quint
//! is missing, unless SLOP_SKIP_TOOL_TESTS=1.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use common::{FIXTURE, copy_dir, require_quint};

/// The newest protocol version that still has `initialize`.
const PROTOCOL: &str = "2025-11-25";

/// The tool names are a version 0 interface: plugins/slop/skills/slop-pipeline/tools.json
/// lists the same names, and a change needs a person's approval.
const TOOLS: [&str; 11] = [
    "ask_user",
    "build",
    "check",
    "devices",
    "generate",
    "generate_check",
    "larp",
    "replay_host",
    "report_sign",
    "report_verify",
    "trace",
];

/// Tools that do nothing yet (open serial ports), and a valid input for each.
fn stubs() -> Vec<(&'static str, Value)> {
    vec![
        ("devices", json!({})),
        ("larp", json!({ "trace": "quint/traces/x.larp.json" })),
    ]
}

const NO_QUINT: &str = "quint-is-not-needed";

fn fixture() -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    copy_dir(Path::new(FIXTURE), project.path());
    project
}

/// A client on the stdio of one `slop mcp` process.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
    /// The answer to an `elicitation/create` request from the server.
    elicit_reply: Value,
    /// How many `elicitation/create` requests came.
    elicitations: u32,
}

impl Client {
    /// A client with an elicitation form.
    fn start(dir: &Path, quint: &Path) -> Self {
        Self::start_with(dir, quint, &[], true)
    }

    fn start_with(dir: &Path, quint: &Path, envs: &[(&str, &OsStr)], form: bool) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_slop"))
            .arg("mcp")
            .current_dir(dir)
            .env("QUINT", quint)
            .env_remove("SLOP_ASK")
            .envs(envs.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            stdin,
            lines,
            next_id: 1,
            elicit_reply: json!({ "action": "accept", "content": { "answer": "yes" } }),
            elicitations: 0,
        };
        let capabilities = if form {
            json!({ "elicitation": {} })
        } else {
            json!({})
        };
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL,
                "capabilities": capabilities,
                "clientInfo": { "name": "slop-test", "version": "0" }
            }),
        );
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL, "{init}");
        assert_eq!(init["result"]["serverInfo"]["name"], "slop", "{init}");
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        client
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    /// Every stdout line must be one JSON-RPC message.
    fn next_message(&mut self, deadline: Instant) -> Value {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = self
            .lines
            .recv_timeout(left)
            .expect("no message from slop mcp in time");
        let message: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}"));
        assert_eq!(message["jsonrpc"], "2.0", "not JSON-RPC: {line}");
        message
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let message = self.next_message(deadline);
            if message["id"] == id && message.get("method").is_none() {
                return message;
            }
            if message["method"] == "elicitation/create" {
                self.elicitations += 1;
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": message["id"],
                    "result": self.elicit_reply,
                });
                self.send(&reply);
            }
        }
    }

    /// Calls a tool and returns its result. Panics on a protocol error.
    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("{name} gave a protocol error: {response}"));
        eprintln!("{name}: {result}");
        result.clone()
    }

    /// Waits for the server to exit, and checks that all it wrote was JSON-RPC.
    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "slop mcp did not exit");
            std::thread::sleep(Duration::from_millis(50));
        };
        for line in self.lines.try_iter() {
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}"));
            assert_eq!(message["jsonrpc"], "2.0");
        }
        status
    }

    /// Closes stdin and waits for a clean exit.
    fn finish(mut self) {
        drop(self.stdin.take());
        let status = self.wait_exit();
        assert!(status.success(), "slop mcp exited with {status}");
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // A failed test must not leave a server behind.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn is_error(result: &Value) -> bool {
    result["isError"] == true
}

fn text_of(result: &Value) -> String {
    result["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn verdict_of(result: &Value) -> &str {
    result["structuredContent"]["verdict"]
        .as_str()
        .unwrap_or_default()
}

#[test]
fn lists_every_tool_with_an_object_schema() {
    let project = fixture();
    let mut client = Client::start(project.path(), Path::new(NO_QUINT));
    let list = client.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort_unstable();
    assert_eq!(names, TOOLS);
    let expected_read_only = |name: &str| {
        matches!(
            name,
            "ask_user"
                | "check"
                | "devices"
                | "generate_check"
                | "larp"
                | "replay_host"
                | "report_verify"
        )
    };
    let expected_idempotent = |name: &str| !matches!(name, "ask_user" | "report_sign");
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        let title = tool["title"].as_str().unwrap_or_default();
        assert!(!title.is_empty(), "{tool}");
        let description = tool["description"].as_str().unwrap();
        assert!(!description.is_empty(), "{tool}");
        // A description names no issue number: they go stale.
        assert!(!description.contains("issue"), "{tool}");
        let annotations = tool["annotations"].as_object().expect("tool annotations");
        assert_eq!(annotations["title"], title, "{tool}");
        assert_eq!(
            annotations["readOnlyHint"],
            expected_read_only(name),
            "{tool}"
        );
        assert_eq!(annotations["destructiveHint"], false, "{tool}");
        assert_eq!(annotations["openWorldHint"], false, "{tool}");
        assert_eq!(
            annotations["idempotentHint"],
            expected_idempotent(name),
            "{tool}"
        );
    }
    // The inputs are a version 0 interface too.
    let ask = tools.iter().find(|t| t["name"] == "ask_user").unwrap();
    let mut inputs: Vec<&String> = ask["inputSchema"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    inputs.sort_unstable();
    assert_eq!(inputs, ["choices", "question"]);
    assert_eq!(ask["inputSchema"]["required"], json!(["question"]));
    client.finish();
}

#[test]
fn a_tool_that_is_not_built_says_so_and_does_nothing() {
    let project = fixture();
    let mut client = Client::start(project.path(), Path::new(NO_QUINT));
    for (name, args) in stubs() {
        let result = client.call(name, args);
        assert!(is_error(&result), "{name}: {result}");
        assert_eq!(result["structuredContent"]["available"], false, "{result}");
        let text = text_of(&result);
        assert!(
            text.starts_with(&format!("{name} is not available yet")),
            "{text}"
        );
    }
    // Nothing was written: the project holds the fixture files only.
    assert!(!project.path().join("out").exists());
    client.finish();
}

#[test]
fn replay_host_and_report_tools_run_through_mcp() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = fixture();
    let mut client = Client::start(project.path(), &quint);

    // 1. Produce a v1 counterexample trace.
    let traced = client.call("trace", json!({ "spec": "quint/thermostat/system_v1.qnt" }));
    assert!(!is_error(&traced), "{traced}");
    let trace_path = traced["structuredContent"]["trace"]
        .as_str()
        .expect("trace path")
        .to_string();

    // 2. `replay_host` fails on v1 (reproduces counterexample) and passes on v2 (leaves it).
    let replay_v1 = client.call(
        "replay_host",
        json!({
            "trace": trace_path,
            "node": "heater",
            "spec": "quint/thermostat/system_v1.qnt",
        }),
    );
    assert!(is_error(&replay_v1), "{replay_v1}");
    assert_eq!(replay_v1["structuredContent"]["verdict"], "fail");

    let replay_v2 = client.call(
        "replay_host",
        json!({
            "trace": trace_path,
            "node": "heater",
            "spec": "quint/thermostat/system_v2.qnt",
        }),
    );
    assert!(!is_error(&replay_v2), "{replay_v2}");
    assert_eq!(replay_v2["structuredContent"]["verdict"], "pass");

    // 3. `report_sign` and `report_verify` validate node names and fail cleanly when artifacts are absent.
    let bad_node = client.call("report_sign", json!({ "node": "bench" }));
    assert!(is_error(&bad_node), "{bad_node}");
    assert_eq!(bad_node["structuredContent"]["verdict"], "error");

    let missing_manifest = client.call("report_sign", json!({ "node": "heater" }));
    assert!(is_error(&missing_manifest), "{missing_manifest}");
    assert_eq!(missing_manifest["structuredContent"]["verdict"], "error");

    let missing_report = client.call("report_verify", json!({ "node": "heater" }));
    assert!(is_error(&missing_report), "{missing_report}");
    assert_eq!(missing_report["structuredContent"]["verdict"], "invalid");

    client.finish();
}

#[test]
fn ask_user_returns_the_answer_from_the_form_of_the_client() {
    let project = fixture();
    let mut client = Client::start(project.path(), Path::new(NO_QUINT));
    let result = client.call(
        "ask_user",
        json!({ "question": "May the pump run dry?", "choices": ["yes", "no"] }),
    );
    assert!(!is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "answered");
    assert_eq!(result["structuredContent"]["answered"], true);
    assert_eq!(result["structuredContent"]["answer"], "yes");
    assert!(text_of(&result).contains("The user answered: yes"));

    client.elicit_reply = json!({ "action": "decline" });
    let result = client.call("ask_user", json!({ "question": "Again?" }));
    assert!(!is_error(&result), "{result}");
    assert_eq!(result["structuredContent"]["answered"], false);
    assert_eq!(result["structuredContent"]["action"], "decline");

    // An accept without content is not an answer.
    client.elicit_reply = json!({ "action": "accept" });
    let result = client.call("ask_user", json!({ "question": "Once more?" }));
    assert!(!is_error(&result), "{result}");
    assert_eq!(result["structuredContent"]["answered"], false);
    assert_eq!(result["structuredContent"]["action"], "no_content");
    assert_eq!(client.elicitations, 3);

    let result = client.call("ask_user", json!({ "question": "  " }));
    assert!(is_error(&result), "{result}");
    assert_eq!(client.elicitations, 3, "an empty question is not asked");
    client.finish();
}

/// A client without a form, like an agent CLI in print mode. The question must
/// not be lost: the result tells the agent to pass it on and to stop.
#[test]
fn ask_user_goes_to_the_chat_when_the_client_has_no_form() {
    let project = fixture();
    let mut client = Client::start_with(project.path(), Path::new(NO_QUINT), &[], false);
    let result = client.call(
        "ask_user",
        json!({ "question": "May the pump run dry?", "choices": ["yes", "no"] }),
    );
    assert!(!is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "asked_in_chat");
    let content = &result["structuredContent"];
    assert_eq!(content["answered"], false);
    assert_eq!(content["action"], "chat");
    assert_eq!(content["answer"], Value::Null);
    assert_eq!(content["question"], "May the pump run dry?");
    assert_eq!(content["choices"], json!(["yes", "no"]));
    let text = text_of(&result);
    assert!(text.starts_with("ask_user: asked_in_chat\n"), "{text}");
    assert!(text.contains("Do not guess the answer"), "{text}");
    assert_eq!(client.elicitations, 0);

    // Without SLOP_ASK=chat the server may live through many turns, so the
    // other tools keep working.
    let result = client.call("build", json!({ "node": "pump" }));
    assert_eq!(verdict_of(&result), "error", "{result}");
    assert!(text_of(&result).contains("no node `pump`"));
    client.finish();
}

/// The app starts one server per turn and sets SLOP_ASK=chat. After a question
/// no step may run in that turn, so no step uses a guessed answer.
#[test]
fn after_a_question_in_the_app_chat_no_other_tool_runs() {
    let project = fixture();
    let bin = tempfile::tempdir().unwrap();
    let marker = bin.path().join("quint-ran");
    let fake = marking_quint(bin.path(), &marker);
    let envs = [("SLOP_ASK", OsStr::new("chat"))];
    let mut client = Client::start_with(project.path(), &fake, &envs, false);

    let result = client.call("ask_user", json!({ "question": "How high is the tank?" }));
    assert!(!is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "asked_in_chat");
    assert!(text_of(&result).contains("on the user's screen"));

    for (name, args) in [
        ("check", json!({})),
        ("trace", json!({})),
        ("generate", json!({})),
        ("generate_check", json!({})),
        ("build", json!({ "node": "heater" })),
    ] {
        let result = client.call(name, args);
        assert!(is_error(&result), "{name}: {result}");
        assert_eq!(verdict_of(&result), "waiting", "{name}: {result}");
        assert!(text_of(&result).contains("did not run"), "{result}");
    }
    assert!(!marker.exists(), "a step ran after the question");
    assert!(!project.path().join("out").exists());

    // More questions may follow in the same turn.
    let result = client.call("ask_user", json!({ "question": "And the cistern?" }));
    assert_eq!(verdict_of(&result), "asked_in_chat");
    client.finish();

    // A client with a form gets no form: the app shows the question. An agent
    // CLI that declines a form by itself must not answer for the user.
    let mut client = Client::start_with(project.path(), &fake, &envs, true);
    let result = client.call("ask_user", json!({ "question": "How high is the tank?" }));
    assert_eq!(verdict_of(&result), "asked_in_chat");
    assert_eq!(client.elicitations, 0);
    let result = client.call("check", json!({}));
    assert_eq!(verdict_of(&result), "waiting", "{result}");
    assert!(!marker.exists(), "a step ran after the question");
    client.finish();

    // The next turn has a new server. Its tools run.
    let mut client = Client::start_with(project.path(), &fake, &envs, false);
    let result = client.call("check", json!({}));
    assert_ne!(verdict_of(&result), "waiting", "{result}");
    assert!(marker.exists());
    client.finish();
}

#[test]
fn rejects_paths_outside_the_project_and_unknown_nodes() {
    let project = fixture();
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("spec.qnt"), "module x {}").unwrap();
    let dir_name = elsewhere.path().file_name().unwrap().to_str().unwrap();
    let relative = format!("../{dir_name}/spec.qnt");
    let absolute = elsewhere.path().join("spec.qnt");
    // A link inside the project that points out of it.
    std::os::unix::fs::symlink(&absolute, project.path().join("quint/link.qnt")).unwrap();

    let bin = tempfile::tempdir().unwrap();
    let marker = bin.path().join("quint-ran");
    let fake = marking_quint(bin.path(), &marker);
    let mut client = Client::start(project.path(), &fake);
    for (name, args, expected) in [
        ("check", json!({ "spec": relative }), "outside the project"),
        ("check", json!({ "spec": absolute }), "outside the project"),
        (
            "check",
            json!({ "spec": "quint/link.qnt" }),
            "outside the project",
        ),
        ("check", json!({ "spec": "quint/none.qnt" }), "not found"),
        ("check", json!({ "spec": "quint" }), "is not a file"),
        (
            "trace",
            json!({ "spec": "--help" }),
            "must not start with `-`",
        ),
        ("check", json!({ "max_samples": 0 }), "at least 1"),
        ("trace", json!({ "max_steps": 0 }), "at least 1"),
        ("build", json!({ "node": "pump" }), "no node `pump`"),
        ("build", json!({ "node": "../heater" }), "no node"),
        ("generate", json!({ "node": "pump" }), "no node `pump`"),
        ("generate_check", json!({ "spec": "../x.qnt" }), "not found"),
    ] {
        let result = client.call(name, args.clone());
        assert!(is_error(&result), "{name} {args}: {result}");
        assert_eq!(verdict_of(&result), "error", "{name} {args}: {result}");
        let text = text_of(&result);
        assert!(text.contains(expected), "{name} {args}: {text}");
    }
    assert!(!marker.exists(), "a refused input still ran quint");
    client.finish();
}

fn executable(path: &Path, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

/// A fake quint that leaves `marker` behind and fails.
fn marking_quint(bin: &Path, marker: &Path) -> PathBuf {
    executable(
        &bin.join("quint"),
        &format!("#!/bin/sh\ntouch {}\nexit 2\n", marker.display()),
    )
}

/// A fake quint that prints to stdout, starts a grandchild that writes its pid
/// to `pid_file`, and then hangs.
fn hanging_quint(bin: &Path, pid_file: &Path) -> PathBuf {
    executable(
        &bin.join("quint"),
        &format!(
            "#!/bin/sh\necho 'quint noise on stdout'\nsleep 60 &\necho $! > {}\nwait\n",
            pid_file.display()
        ),
    )
}

/// A fake quint that hangs like [`hanging_quint`] on its first run, and fails
/// at once with a message on every later run.
fn hanging_once_quint(bin: &Path, pid_file: &Path) -> PathBuf {
    let ran = bin.join("ran");
    executable(
        &bin.join("quint"),
        &format!(
            "#!/bin/sh\nif [ -e {ran} ]; then echo 'second quint run' >&2; exit 2; fi\n\
             touch {ran}\nsleep 60 &\necho $! > {pid}\nwait\n",
            ran = ran.display(),
            pid = pid_file.display()
        ),
    )
}

/// True while `pid` runs. A zombie (state Z) has stopped: it only waits for
/// its parent to reap it, and `kill -0` would still find it.
#[cfg(target_os = "linux")]
fn is_alive(pid: &str) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{}/stat", pid.trim())) else {
        return false;
    };
    // The state follows the command name, which ends with the last `)`.
    let state = stat.rsplit_once(')').map(|(_, rest)| rest.trim_start());
    !state.is_some_and(|rest| rest.starts_with('Z'))
}

#[cfg(not(target_os = "linux"))]
fn is_alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// Waits until the fake quint has written the pid of its grandchild.
fn wait_for_pid(pid_file: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(pid) = fs::read_to_string(pid_file)
            && !pid.trim().is_empty()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "the fake quint did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_until_dead(pid: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while is_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "the grandchild sleep {} still runs",
            pid.trim()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Starts `check` on a hanging quint and returns the pid of its grandchild.
fn start_hanging_check(client: &mut Client, pid_file: &Path, id: u64) -> String {
    client.send(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": { "name": "check", "arguments": {} },
    }));
    let pid = wait_for_pid(pid_file);
    assert!(is_alive(&pid));
    pid
}

/// The client cancels a running step. The step must stop, the server must
/// answer, and the next quint step must run, not be refused.
#[test]
fn a_cancelled_step_dies_and_the_next_step_runs() {
    let project = fixture();
    let bin = tempfile::tempdir().unwrap();
    let pid_file = bin.path().join("pid");
    let fake = hanging_once_quint(bin.path(), &pid_file);

    let mut client = Client::start(project.path(), &fake);
    let pid = start_hanging_check(&mut client, &pid_file, 77);

    // A tool that waits for the running step can time out. It does not run,
    // and the running step goes on.
    let result = client.call("trace", json!({ "timeout_s": 1 }));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "timeout", "{result}");
    assert!(text_of(&result).contains("did not run"), "{result}");
    assert!(is_alive(&pid));

    client.send(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/cancelled",
        "params": { "requestId": 77, "reason": "test" },
    }));
    wait_until_dead(&pid);

    let started = Instant::now();
    let result = client.call("check", json!({}));
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "error", "{result}");
    assert!(
        text_of(&result).contains("second quint run"),
        "the next quint run was refused: {result}"
    );
    client.finish();
}

/// A fake quint that prints to stdout and then hangs. The step must time out,
/// the fake must die, and its output must not reach the frames on stdout: the
/// client panics on a stdout line that is not JSON-RPC.
#[test]
fn a_hung_step_times_out_and_its_processes_die() {
    let project = fixture();
    let bin = tempfile::tempdir().unwrap();
    let pid_file = bin.path().join("pid");
    let fake = hanging_quint(bin.path(), &pid_file);

    let mut client = Client::start(project.path(), &fake);
    let started = Instant::now();
    let result = client.call("check", json!({ "timeout_s": 2 }));
    assert!(started.elapsed() < Duration::from_secs(20));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "timeout", "{result}");
    assert!(text_of(&result).contains("timed out after 2 s"));

    let pid = fs::read_to_string(&pid_file).unwrap();
    wait_until_dead(&pid);

    // The server still works after a timeout, and a second step times out too.
    let result = client.call("devices", json!({}));
    assert!(is_error(&result));
    fs::remove_file(&pid_file).unwrap();
    let result = client.call("trace", json!({ "timeout_s": 2 }));
    assert_eq!(verdict_of(&result), "timeout", "{result}");
    wait_until_dead(&wait_for_pid(&pid_file));
    client.finish();
}

/// The client goes away while a step runs. The server must exit and kill the step.
#[test]
fn a_closed_client_stops_the_running_step() {
    let project = fixture();
    let bin = tempfile::tempdir().unwrap();
    let pid_file = bin.path().join("pid");
    let fake = hanging_quint(bin.path(), &pid_file);

    let mut client = Client::start(project.path(), &fake);
    let pid = start_hanging_check(&mut client, &pid_file, 99);
    // finish() closes stdin and asserts a clean exit in time.
    client.finish();
    wait_until_dead(&pid);
}

/// The app ends a turn with SIGTERM to the process group of the agent. quint
/// runs in a group of its own, so the server must end it.
#[test]
fn a_signal_to_the_server_stops_the_running_step() {
    let project = fixture();
    let bin = tempfile::tempdir().unwrap();
    let pid_file = bin.path().join("pid");
    let fake = hanging_quint(bin.path(), &pid_file);

    let mut client = Client::start(project.path(), &fake);
    let pid = start_hanging_check(&mut client, &pid_file, 99);
    let term = Command::new("kill")
        .args(["-TERM", &client.child.id().to_string()])
        .status()
        .unwrap();
    assert!(term.success());
    let status = client.wait_exit();
    assert!(!status.success(), "a stopped server must not look done");
    wait_until_dead(&pid);
}

#[test]
fn the_steps_run_with_quint() {
    let Some(quint) = require_quint() else {
        return;
    };
    let project = fixture();
    let mut client = Client::start(project.path(), &quint);

    let logic = "firmware/heater/components/logic/logic.c";
    let result = client.call("generate_check", json!({}));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "stale");
    assert_eq!(result["structuredContent"]["fresh"], false);
    assert!(text_of(&result).contains("logic.c is missing"));
    assert!(!project.path().join(logic).exists());

    let result = client.call("generate", json!({ "node": "heater" }));
    assert!(!is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "written");
    let writes = result["structuredContent"]["writes"].as_array().unwrap();
    assert!(
        writes.contains(&json!({ "path": logic, "changed": true })),
        "{result}"
    );
    assert!(project.path().join(logic).is_file());

    let result = client.call("generate", json!({}));
    assert!(!is_error(&result), "{result}");
    let writes = result["structuredContent"]["writes"].as_array().unwrap();
    assert!(
        writes.contains(&json!({ "path": logic, "changed": false })),
        "{result}"
    );
    let result = client.call("generate_check", json!({}));
    assert!(!is_error(&result), "{result}");
    assert_eq!(result["structuredContent"]["fresh"], true);

    let result = client.call("check", json!({ "max_samples": 200 }));
    assert!(!is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "holds");
    assert_eq!(
        result["structuredContent"]["spec"],
        "quint/thermostat/system_v2.qnt"
    );
    assert_eq!(result["structuredContent"]["invariant"], "safe");
    assert!(text_of(&result).starts_with("check: holds"));

    let result = client.call("trace", json!({ "spec": "quint/thermostat/system_v1.qnt" }));
    assert!(!is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "violated");
    let trace = "quint/traces/thermostat/system_v1.itf.json";
    assert_eq!(result["structuredContent"]["trace"], trace);
    let writes = result["structuredContent"]["writes"].as_array().unwrap();
    assert_eq!(writes[0], json!({ "path": trace, "changed": true }));
    assert!(project.path().join(trace).is_file());

    // The trace is seeded, so a second run writes the same bytes.
    let result = client.call("trace", json!({ "spec": "quint/thermostat/system_v1.qnt" }));
    let writes = result["structuredContent"]["writes"].as_array().unwrap();
    assert_eq!(writes[0], json!({ "path": trace, "changed": false }));

    // Like the CLI's exit code 1: a violation is an error result.
    let result = client.call("check", json!({ "spec": "quint/thermostat/system_v1.qnt" }));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "violated");
    assert_eq!(result["structuredContent"]["ok"], false);

    // No violation to write: an error result with the verdict holds.
    let result = client.call("trace", json!({ "max_samples": 50 }));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "holds");
    assert_eq!(result["structuredContent"]["writes"], json!([]));

    // A spec that does not typecheck is an error, not a violation.
    fs::write(
        project.path().join("quint/thermostat/broken.qnt"),
        "module broken { val x: int = true }\n",
    )
    .unwrap();
    let result = client.call("check", json!({ "spec": "quint/thermostat/broken.qnt" }));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "error");
    // Not stale either: nobody can tell while the spec does not typecheck.
    let result = client.call(
        "generate_check",
        json!({ "spec": "quint/thermostat/broken.qnt" }),
    );
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "error");
    assert!(
        result["structuredContent"].get("fresh").is_none(),
        "{result}"
    );
    client.finish();
}

/// Without idf.py the build fails in its setup, with a typed report and no file.
#[test]
fn build_reports_a_setup_error_without_writing() {
    let project = fixture();
    let empty = tempfile::tempdir().unwrap();
    let envs = [
        ("PATH", empty.path().as_os_str()),
        ("IDF_PATH", OsStr::new("")),
    ];
    let mut client = Client::start_with(project.path(), Path::new(NO_QUINT), &envs, true);
    let result = client.call("build", json!({ "node": "heater" }));
    assert!(is_error(&result), "{result}");
    assert_eq!(verdict_of(&result), "error");
    assert_eq!(result["structuredContent"]["node"], "heater");
    assert_eq!(result["structuredContent"]["build"]["stage"], "setup");
    assert_eq!(result["structuredContent"]["writes"], json!([]));
    assert!(!project.path().join("out").exists());
    client.finish();
}
