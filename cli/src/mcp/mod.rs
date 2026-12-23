//! `slop mcp`: the pipeline steps as MCP tools on stdio.
//!
//! Each tool calls the same function as its subcommand. A tool never runs a
//! shell command built from its input: paths must lie inside the project, and
//! node names must be in slop.toml. One tool runs at a time, with a timeout
//! that kills its child processes. A tool whose subcommand is not built yet,
//! or that would open a serial port, is a stub: it answers "not available yet".
//!
//! # `ask_user`
//!
//! `ask_user` uses the client's elicitation form when the client has one. A
//! client without a form (an agent CLI in print mode) gets the verdict
//! `asked_in_chat`: the question goes to the user through the chat, and the
//! answer is the user's next message. The SLOP app sets `SLOP_ASK=chat`. It
//! shows the question itself and starts a new server for every turn. With that
//! value a question always goes through the chat, also for a client with a
//! form, and every other tool is refused from then until the server ends. An
//! agent can then not go on with a guessed answer. Do not set `SLOP_ASK=chat`
//! for a server that lives through more than one turn.
//!
//! # Adding a tool
//!
//! 1. Add a params struct with `Deserialize` and `JsonSchema`. Its doc
//!    comments become the schema descriptions.
//! 2. Add an `async fn` to the `#[tool_router]` impl. Its description says
//!    which files the tool writes.
//! 3. Check the input with [`Server::call`], then run the step with
//!    [`Server::tool`] and a function that maps the step's result to a
//!    [`Verdict`]. Match typed errors (`quint::Verdict`), never error text.
//!    Any other error is the verdict `error`.
//! 4. Add the tool to `plugins/slop/skills/slop-pipeline/tools.json` and to `TOOLS` in
//!    `cli/tests/mcp.rs`, and call it there. A new tool name needs a person's
//!    approval first.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

#[cfg(unix)]
mod stdio;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, Implementation, ServerCapabilities, ServerConfig};
use rmcp::schemars::{self, JsonSchema};
use rmcp::service::ElicitationError;
use rmcp::{ErrorData, Peer, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::config::Project;
use crate::quint::{self, Outcome as Simulation, Quint};
use crate::{RunArgs, build, exit, generate, larp, replay, report as signed_report};

/// Default time limit of one tool call. `build` of a clean project takes the longest.
const DEFAULT_TIMEOUT_S: u64 = 900;
/// Highest time limit a caller may ask for.
const MAX_TIMEOUT_S: u64 = 3600;
/// How long a timed-out or cancelled step may take to stop after its children
/// are killed. The tool answers then; the next tool waits for the step to end.
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How long the server waits for a running step when it exits.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// With the value `chat`, the client shows an `ask_user` question in its chat,
/// sends the answer as the next message and starts a new server for that turn.
const ASK_VAR: &str = "SLOP_ASK";

const INSTRUCTIONS: &str = "SLOP pipeline: check a Quint safety spec, write a violating trace, \
generate node logic and build firmware. Paths are relative to the project root (the folder of slop.toml). The check is \
against the model, not a proof of the firmware. A tool that says `not available yet` does nothing. \
No tool opens a serial port or flashes a board.";

/// `slop mcp`: runs the MCP server on stdio until the client closes stdin.
pub fn run(config: Option<&Path>, spec: Option<&Path>) -> Result<()> {
    #[cfg(unix)]
    {
        serve(config, spec)
    }
    #[cfg(not(unix))]
    {
        let _ = (config, spec);
        bail!("slop mcp needs a Unix system. On Windows, run it inside WSL")
    }
}

#[cfg(unix)]
fn serve(config: Option<&Path>, spec: Option<&Path>) -> Result<()> {
    use rmcp::ServiceExt;

    // Check the manifest before the fds move, so a bad setup fails plainly.
    Project::load(config)?;
    let stdio = stdio::Stdio::take()?;
    let capturer = Arc::new(stdio.capturer()?);
    crate::proc::manage();
    let server = Server {
        spec: spec.map(Path::to_path_buf),
        config: config.map(Path::to_path_buf),
        capturer,
        lock: Arc::new(tokio::sync::Mutex::new(())),
        chat_turns: std::env::var_os(ASK_VAR).is_some_and(|v| v == "chat"),
        asked: Arc::new(AtomicBool::new(false)),
        tool_router: Server::tool_router(),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let served = runtime.block_on(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).context("cannot watch SIGTERM")?;
        let mut int = signal(SignalKind::interrupt()).context("cannot watch SIGINT")?;
        let mut hup = signal(SignalKind::hangup()).context("cannot watch SIGHUP")?;
        let transport = (
            tokio::fs::File::from_std(stdio.frames_in),
            tokio::fs::File::from_std(stdio.frames_out),
        );
        let service = server
            .serve(transport)
            .await
            .context("the MCP handshake failed")?;
        eprintln!("slop mcp: ready");
        let signal = tokio::select! {
            served = service.waiting() => {
                served.context("the MCP server failed")?;
                return Ok(());
            }
            _ = term.recv() => "SIGTERM",
            _ = int.recv() => "SIGINT",
            _ = hup.recv() => "SIGHUP",
        };
        bail!("stopped by {signal}")
    });
    // The client is gone, or a signal came. quint and idf.py run in process
    // groups of their own, so a kill of the agent's group does not reach them:
    // this kill does. A step must not outlive the server, and its blocking
    // thread must not keep the process alive.
    crate::proc::cancel();
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    served
}

#[derive(Clone)]
struct Server {
    /// `--spec` given to `slop mcp`: the default spec of every tool.
    spec: Option<PathBuf>,
    config: Option<PathBuf>,
    #[cfg(unix)]
    capturer: Arc<stdio::Capturer>,
    /// One step at a time: steps share fds, quint/traces and out/.
    lock: Arc<tokio::sync::Mutex<()>>,
    /// `SLOP_ASK=chat`: see the module text.
    chat_turns: bool,
    /// A question went to the chat, and its answer has not come to this server.
    asked: Arc<AtomicBool>,
    #[allow(dead_code, reason = "the tool_handler macro reads this field")]
    tool_router: ToolRouter<Self>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunParams {
    /// System spec, relative to the project root [default: the spec in slop.toml]
    spec: Option<String>,
    /// Simulation runs [default: quint.max_samples in slop.toml, else 10000]
    max_samples: Option<u32>,
    /// Steps per run. Cover every timeout in the spec [default: quint.max_steps in slop.toml, else 100]
    max_steps: Option<u32>,
    /// Time limit in seconds [default: 900, at most 3600]
    timeout_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct GenParams {
    /// System spec, relative to the project root [default: the spec in slop.toml]
    spec: Option<String>,
    /// One node from slop.toml, or `bench` [default: every node and the bench]
    node: Option<String>,
    /// Time limit in seconds [default: 900, at most 3600]
    timeout_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct BuildParams {
    /// A node from slop.toml, or `bench`
    node: String,
    /// System spec, relative to the project root [default: the spec in slop.toml]
    spec: Option<String>,
    /// Time limit in seconds [default: 900, at most 3600]
    timeout_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ReplayParams {
    /// ITF trace, relative to the project root, for example quint/traces/tank_pump/system_v1.itf.json
    trace: String,
    /// A node from slop.toml
    node: String,
    /// System spec, relative to the project root [default: the spec in slop.toml]
    spec: Option<String>,
    /// Time limit in seconds [default: 900, at most 3600]
    timeout_s: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AskParams {
    /// The question for the user, in plain words
    question: String,
    /// Allowed answers. The user may still type another answer
    choices: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[allow(dead_code, reason = "the input of a stub tool, kept for its schema")]
struct LarpParams {
    /// LARP script, relative to the project root
    trace: String,
    /// A node from slop.toml [default: every node]
    node: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct NodeParams {
    /// A node from slop.toml
    node: String,
}

/// What the user types in answer to `ask_user`.
#[derive(Debug, Deserialize, JsonSchema)]
struct Answer {
    /// Your answer
    answer: String,
}

rmcp::elicit_safe!(Answer);

/// How a step ended.
enum Outcome<T> {
    Done(Result<T>),
    TimedOut(u64),
    Cancelled,
    /// The time ran out, or the client cancelled, while the step waited for
    /// the step before it. It did not start.
    NotStarted(&'static str, String),
}

/// Kills the children of a step if the tool call ends early, for example when
/// the client leaves while the call waits.
struct CancelOnDrop {
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            crate::proc::cancel();
        }
    }
}

/// The checked input of one tool call: the project, and the spec to use as the
/// subcommand would get it from `--spec`.
struct Call {
    project: Project,
    spec: Option<PathBuf>,
}

/// How a tool reports a step that ran to the end.
struct Verdict {
    name: &'static str,
    /// True when the CLI would exit non-zero.
    is_error: bool,
    message: Option<String>,
    fields: Vec<(&'static str, Value)>,
}

impl Verdict {
    fn ok(name: &'static str) -> Self {
        Self {
            name,
            is_error: false,
            message: None,
            fields: Vec::new(),
        }
    }

    fn failed(name: &'static str, message: impl std::fmt::Display) -> Self {
        Self {
            name,
            is_error: true,
            message: Some(message.to_string()),
            fields: Vec::new(),
        }
    }

    /// A step that could not do its job: bad input, missing tool, parse error.
    fn error(e: &anyhow::Error) -> Self {
        Self::failed("error", format!("{e:#}"))
    }

    fn says(mut self, message: impl std::fmt::Display) -> Self {
        self.message = Some(message.to_string());
        self
    }

    fn with(mut self, key: &'static str, value: Value) -> Self {
        self.fields.push((key, value));
        self
    }
}

impl Server {
    /// Checks the `spec` input of a tool call.
    fn call(&self, spec: Option<&str>) -> Result<Call> {
        let project = Project::load(self.config.as_deref())?;
        let spec = match spec {
            Some(given) => Some(inside(&project.root, given, "spec")?),
            None => self.spec.clone(),
        };
        Ok(Call { project, spec })
    }

    /// The simulator settings of a tool call. The CLI refuses 0 in its flags.
    fn run_args(p: &RunParams) -> Result<RunArgs> {
        ensure!(p.max_samples != Some(0), "max_samples must be at least 1");
        ensure!(p.max_steps != Some(0), "max_steps must be at least 1");
        Ok(RunArgs {
            max_samples: p.max_samples,
            max_steps: p.max_steps,
            seed: None,
            invariant: None,
        })
    }

    /// Runs one tool. `step` is the checked step, or the error of its input.
    /// `verdict` maps the result of a step that ran to the end.
    async fn tool<S, T>(
        &self,
        base: Value,
        timeout_s: Option<u64>,
        cancel: CancellationToken,
        step: Result<S>,
        verdict: impl FnOnce(Result<T>) -> Verdict,
    ) -> CallToolResult
    where
        S: FnOnce() -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        if self.asked.load(Ordering::SeqCst) {
            let waiting = Verdict::failed(
                "waiting",
                "a question to the user is open. This tool did not run. End your turn now: \
                 the user's next message is the answer. Do not guess the answer",
            );
            return report(base, waiting, "");
        }
        let step = match step {
            Ok(step) => step,
            Err(e) => return report(base, Verdict::error(&e), ""),
        };
        let (outcome, log) = self.run(timeout_s, cancel, step).await;
        let verdict = match outcome {
            Outcome::Done(result) => verdict(result),
            Outcome::TimedOut(s) => Verdict::failed(
                "timeout",
                format!(
                    "timed out after {s} s. Its processes were killed. Files it writes may be \
                     half-written: run the tool again. Raise timeout_s, or lower max_samples or max_steps"
                ),
            ),
            Outcome::Cancelled => Verdict::failed(
                "cancelled",
                "cancelled by the client. Its processes were killed. Files it writes may be \
                 half-written: run the tool again",
            ),
            Outcome::NotStarted(name, why) => Verdict::failed(name, why),
        };
        report(base, verdict, &log)
    }

    /// Runs `step` on a blocking thread, one at a time, with its output captured.
    async fn run<T: Send + 'static>(
        &self,
        timeout_s: Option<u64>,
        cancel: CancellationToken,
        step: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> (Outcome<T>, String) {
        let timeout_s = timeout_s
            .unwrap_or(DEFAULT_TIMEOUT_S)
            .clamp(1, MAX_TIMEOUT_S);
        // The guard moves into the blocking thread, so the next step waits until
        // this one has really stopped, even after a timeout.
        let deadline = tokio::time::sleep(Duration::from_secs(timeout_s));
        tokio::pin!(deadline);
        let guard = tokio::select! {
            guard = self.lock.clone().lock_owned() => guard,
            () = &mut deadline => {
                let why = format!(
                    "timed out after {timeout_s} s while it waited for the tool before it. \
                     This tool did not run and wrote no file"
                );
                return (Outcome::NotStarted("timeout", why), String::new());
            }
            () = cancel.cancelled() => {
                let why = "cancelled by the client before it ran. It wrote no file".to_string();
                return (Outcome::NotStarted("cancelled", why), String::new());
            }
        };
        crate::proc::begin();
        #[cfg(unix)]
        let capturer = self.capturer.clone();
        let mut handle = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            #[cfg(unix)]
            {
                capturer.capture(step)
            }
            #[cfg(not(unix))]
            {
                (step(), String::new())
            }
        });
        let mut on_drop = CancelOnDrop { armed: true };
        let early = tokio::select! {
            joined = &mut handle => {
                on_drop.armed = false;
                return match joined {
                    Ok((result, log)) => (Outcome::Done(result), log),
                    Err(e) => (Outcome::Done(Err(anyhow::anyhow!("the step panicked: {e}"))), String::new()),
                };
            }
            () = &mut deadline => Outcome::TimedOut(timeout_s),
            () = cancel.cancelled() => Outcome::Cancelled,
        };
        crate::proc::cancel();
        on_drop.armed = false;
        // A part of the step that is not a managed child may take a while to
        // notice. It must not hold up the answer.
        let log = match tokio::time::timeout(STOP_GRACE, handle).await {
            Ok(Ok((_, log))) => log,
            Ok(Err(_)) => String::new(),
            Err(_) => "[the step is still stopping. The next tool waits for it]\n".to_string(),
        };
        (early, log)
    }
}

#[tool_router]
impl Server {
    #[tool(
        title = "Check Quint spec",
        description = "Typecheck the spec, run its tests and check the invariant with the Quint \
        simulator (`slop check`). Writes no file. Verdict: holds; violated, error, timeout or \
        cancelled with isError, like the CLI's non-zero exit.",
        annotations(
            title = "Check Quint spec",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn check(
        &self,
        Parameters(p): Parameters<RunParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(p.spec.as_deref());
        let base = base("check", &call);
        let config = self.config.clone();
        let step = call.and_then(|Call { spec, .. }| {
            let args = Self::run_args(&p)?;
            Ok(move || {
                quint::run_check(
                    config.as_deref(),
                    spec.as_deref(),
                    &args,
                    false,
                    false,
                    false,
                )
            })
        });
        Ok(self
            .tool(base, p.timeout_s, cancel, step, |result| match result {
                Ok(()) => Verdict::ok("holds"),
                Err(e) if simulation(&e) == Some(Simulation::Violated) => {
                    Verdict::failed("violated", format!("{e:#}"))
                }
                Err(e) => Verdict::error(&e),
            })
            .await)
    }

    #[tool(
        title = "Write counterexample trace",
        description = "Write a trace that violates the invariant (`slop trace`). Writes \
        quint/traces/<system folder>/<spec stem>.itf.json and, when every node has a LARP binding, the LARP script \
        <spec stem>.larp.json next to it. Verdict: violated with the trace path; holds with isError \
        when the simulator found no violation, like the CLI.",
        annotations(
            title = "Write counterexample trace",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn trace(
        &self,
        Parameters(p): Parameters<RunParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(p.spec.as_deref());
        let base = base("trace", &call);
        let config = self.config.clone();
        let step = call.and_then(|Call { project, spec }| {
            let args = Self::run_args(&p)?;
            let itf = trace_path(&project, spec.as_deref())?;
            let script = larp::script::path_for(&itf)?;
            Ok(move || {
                let files = [itf, script];
                let before = files
                    .clone()
                    .map(|f| std::fs::read(project.root.join(f)).ok());
                larp::script::run_trace(config.as_deref(), spec.as_deref(), &args, None)?;
                let mut writes = Vec::new();
                for (file, old) in files.iter().zip(before) {
                    if let Ok(new) = std::fs::read(project.root.join(file)) {
                        writes.push(
                            json!({ "path": generate::slash(file), "changed": old.as_ref() != Some(&new) }),
                        );
                    }
                }
                Ok((generate::slash(&files[0]), writes))
            })
        });
        Ok(self
            .tool(base, p.timeout_s, cancel, step, |result| match result {
                Ok((itf, writes)) => Verdict::ok("violated")
                    .with("trace", json!(itf))
                    .with("writes", json!(writes)),
                Err(e) if simulation(&e) == Some(Simulation::Holds) => {
                    Verdict::failed("holds", format!("{e:#}"))
                }
                Err(e) => Verdict::error(&e),
            })
            .await)
    }

    #[tool(
        title = "Build firmware",
        description = "Build the firmware of a node or the bench with ESP-IDF (`slop build`). Needs \
        idf.py on PATH. Writes out/<node>/ (images and manifest.json) on success, out/<node>.tmp/ \
        (build.log, errors.json) on a failed build, and the build/ folder of the firmware \
        project. Result: the build manifest, or the build errors. Never flashes a board.",
        annotations(
            title = "Build firmware",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn build(
        &self,
        Parameters(p): Parameters<BuildParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(p.spec.as_deref());
        let mut base = base("build", &call);
        base["node"] = json!(p.node);
        let step = call.and_then(|Call { project, spec }| {
            ensure_board(&project, &p.node)?;
            let node = p.node.clone();
            // The inner error is the build's own JSON report, typed by stage.
            Ok(move || {
                Ok(build::run(&project, spec.as_deref(), &node)
                    .map_err(|e| build::failure(&node, &e)))
            })
        });
        let out = format!("out/{}", p.node);
        Ok(self
            .tool(base, p.timeout_s, cancel, step, |result| match result {
                Ok(Ok(manifest)) => Verdict::ok("built")
                    .with("manifest", json!(manifest))
                    .with("writes", json!([{ "path": out, "changed": true }])),
                Ok(Err(failure)) => {
                    let writes = if failure.stage == build::FailedStage::Setup {
                        json!([])
                    } else {
                        json!([{ "path": format!("{out}.tmp"), "changed": true }])
                    };
                    Verdict::failed("error", "the build failed. See `build` for the errors")
                        .with("build", json!(failure))
                        .with("writes", writes)
                }
                Err(e) => Verdict::error(&e),
            })
            .await)
    }

    #[tool(
        title = "Ask user",
        description = "Ask the user one question. Use it for the safety questions before you \
        propose a spec. Writes no file. Verdict: answered, with the answer; unanswered, when the \
        user closed the form; asked_in_chat, when the client has no answer form. After \
        asked_in_chat, end your turn: the user's next message is the answer. Never guess an answer.",
        annotations(
            title = "Ask user",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn ask_user(
        &self,
        Parameters(p): Parameters<AskParams>,
        peer: Peer<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let choices: Vec<String> = p.choices.unwrap_or_default();
        let mut message = p.question.clone();
        if !choices.is_empty() {
            message.push_str("\nChoices: ");
            message.push_str(&choices.join(", "));
        }
        let base =
            json!({ "tool": "ask_user", "question": p.question, "choices": choices, "writes": [] });
        if p.question.trim().is_empty() {
            let e = anyhow::anyhow!("the question is empty");
            return Ok(report(base, Verdict::error(&e), ""));
        }
        // The app shows the question in its chat. An agent CLI that offers a
        // form and declines it by itself must not answer for the user.
        if self.chat_turns {
            return Ok(report(base, self.ask_in_chat(), ""));
        }
        // `action` is what the user did with the form. `no_content` is an
        // accept that carried no answer.
        let (action, answer) = match peer.elicit::<Answer>(message).await {
            Ok(Some(a)) => ("accept", Some(a.answer)),
            // rmcp gives NoContent for an accept without content.
            Ok(None) | Err(ElicitationError::NoContent) => ("no_content", None),
            Err(ElicitationError::UserDeclined) => ("decline", None),
            Err(ElicitationError::UserCancelled) => ("cancel", None),
            Err(ElicitationError::CapabilityNotSupported) => {
                return Ok(report(base, self.ask_in_chat(), ""));
            }
            Err(e) => return Ok(report(base, Verdict::error(&anyhow::anyhow!("{e}")), "")),
        };
        let name = if answer.is_some() {
            "answered"
        } else {
            "unanswered"
        };
        let verdict = Verdict::ok(name)
            .with("answered", json!(answer.is_some()))
            .with("action", json!(action))
            .with("answer", json!(answer));
        Ok(report(base, verdict, ""))
    }

    #[tool(
        title = "Generate firmware logic",
        description = "Generate the logic of every node (or one) and the plant model from the \
        spec (`slop gen`). Writes the files listed in `writes`: \
        <project>/components/logic/logic.{c,h} per node, and the plant files of the bench.",
        annotations(
            title = "Generate firmware logic",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn generate(
        &self,
        Parameters(p): Parameters<GenParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(p.spec.as_deref());
        let base = base("generate", &call);
        let step = call.and_then(|Call { project, spec }| {
            if let Some(node) = &p.node {
                ensure_board(&project, node)?;
            }
            let node = p.node.clone();
            Ok(move || {
                let spec = project.spec(spec.as_deref())?;
                let quint = Quint::find(&project.root)?;
                // What `slop gen` will write, and whether each file changes.
                let mut writes = Vec::new();
                for (path, content) in rendered(&project, &quint, &spec, node.as_deref())? {
                    let old = std::fs::read(project.root.join(&path)).ok();
                    writes.push(json!({
                        "path": generate::slash(&path),
                        "changed": old.as_deref() != Some(content.as_bytes()),
                    }));
                }
                generate::run(&project, &quint, &spec, node.as_deref(), false)?;
                Ok(writes)
            })
        });
        Ok(self
            .tool(base, p.timeout_s, cancel, step, |result| match result {
                Ok(writes) => Verdict::ok("written").with("writes", json!(writes)),
                Err(e) => Verdict::error(&e),
            })
            .await)
    }

    #[tool(
        title = "Check generated logic",
        description = "Check that every committed generated file is present and fresh \
        (`slop gen --check`). Writes no file. Verdict: fresh; stale with isError and the stale \
        files; error when the spec cannot be read or generated.",
        annotations(
            title = "Check generated logic",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn generate_check(
        &self,
        Parameters(p): Parameters<GenParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(p.spec.as_deref());
        let base = base("generate_check", &call);
        let step = call.and_then(|Call { project, spec }| {
            if let Some(node) = &p.node {
                ensure_board(&project, node)?;
            }
            let node = p.node.clone();
            // The same steps as `slop gen --check`, kept apart: an error while
            // rendering is a setup error, and only check_files says stale.
            Ok(move || {
                let spec = project.spec(spec.as_deref())?;
                let quint = Quint::find(&project.root)?;
                let files = rendered(&project, &quint, &spec, node.as_deref())?;
                Ok(generate::check_files(&project.root, &files))
            })
        });
        Ok(self
            .tool(base, p.timeout_s, cancel, step, |result| match result {
                Ok(Ok(())) => Verdict::ok("fresh").with("fresh", json!(true)),
                Ok(Err(stale)) => {
                    Verdict::failed("stale", format!("{stale:#}")).with("fresh", json!(false))
                }
                Err(e) => Verdict::error(&e),
            })
            .await)
    }

    #[tool(
        title = "Replay trace on host",
        description = "Replay an ITF trace on the generated logic of one node, built for this \
        computer (`slop replay host`). Writes no project file. Verdict: pass; fail, no_verdict, \
        error, timeout or cancelled with isError.",
        annotations(
            title = "Replay trace on host",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn replay_host(
        &self,
        Parameters(p): Parameters<ReplayParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(p.spec.as_deref());
        let mut base = base("replay_host", &call);
        base["node"] = json!(p.node);
        base["trace"] = json!(p.trace);
        let config = self.config.clone();
        let step = call.and_then(|Call { project, spec }| {
            ensure_node(&project, &p.node)?;
            let trace_path = inside(&project.root, &p.trace, "trace")?;
            let node = p.node.clone();
            Ok(move || {
                replay::run_cli(
                    config.as_deref(),
                    spec.as_deref(),
                    &trace_path,
                    &node,
                    false,
                )
            })
        });
        Ok(self
            .tool(base, p.timeout_s, cancel, step, |result| match result {
                Ok(()) => Verdict::ok("pass"),
                Err(e) if exit::code(&e) == exit::Code::NoVerdict => {
                    Verdict::failed("no_verdict", format!("{e:#}"))
                }
                Err(e) if e.downcast_ref::<replay::Fails>().is_some() => {
                    Verdict::failed("fail", format!("{e:#}"))
                }
                Err(e) => Verdict::error(&e),
            })
            .await)
    }

    #[tool(
        title = "List serial devices",
        description = "List serial ports and chip IDs. Not available yet: slop mcp opens no \
        serial port. A person runs `slop devices` in a terminal.",
        annotations(
            title = "List serial devices",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn devices(&self) -> Result<CallToolResult, ErrorData> {
        Ok(unavailable(
            "devices",
            "slop mcp opens no serial port. A person runs `slop devices` in a terminal",
        ))
    }

    #[tool(
        title = "Replay LARP script on boards",
        description = "Replay a LARP script on the real boards. Not available yet: slop mcp \
        opens no serial port.",
        annotations(
            title = "Replay LARP script on boards",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn larp(
        &self,
        Parameters(_p): Parameters<LarpParams>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(unavailable("larp", "slop mcp opens no serial port"))
    }

    #[tool(
        title = "Sign board report",
        description = "Sign the Ed25519 test report of one board (`slop report sign --node`). \
        Writes out/<node>/report.json. Requires an out-of-repo signing key (SLOP_KEY_DIR or \
        ~/.config/slop/) and out/<node>/manifest.json from `build`.",
        annotations(
            title = "Sign board report",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn report_sign(
        &self,
        Parameters(p): Parameters<NodeParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(None);
        let mut base = base("report_sign", &call);
        base["node"] = json!(p.node);
        let config = self.config.clone();
        let node_for_out = p.node.clone();
        let step = call.and_then(|Call { project, .. }| {
            ensure_node(&project, &p.node)?;
            let node = p.node.clone();
            Ok(move || {
                signed_report::run_sign(
                    config.as_deref(),
                    &signed_report::SignArgs {
                        node: &node,
                        key: None,
                        out: None,
                        chip_id: None,
                        traces: &[],
                        not_tested: &[],
                        known_risks: &[],
                    },
                )
            })
        });
        Ok(self
            .tool(base, None, cancel, step, move |result| match result {
                Ok(()) => Verdict::ok("signed").with(
                    "writes",
                    json!([{ "path": format!("out/{node_for_out}/report.json"), "changed": true }]),
                ),
                Err(e) => Verdict::error(&e),
            })
            .await)
    }

    #[tool(
        title = "Verify board report",
        description = "Verify the signed Ed25519 report of one board (`slop report verify \
        --node`). Checks the Ed25519 signature, schema, and verdict consistency. Writes no file.",
        annotations(
            title = "Verify board report",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn report_verify(
        &self,
        Parameters(p): Parameters<NodeParams>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let call = self.call(None);
        let mut base = base("report_verify", &call);
        base["node"] = json!(p.node);
        let config = self.config.clone();
        let step = call.and_then(|Call { project, .. }| {
            ensure_node(&project, &p.node)?;
            let node = p.node.clone();
            Ok(move || {
                signed_report::run_verify(
                    config.as_deref(),
                    &signed_report::VerifyArgs {
                        file: None,
                        node: Some(&node),
                        pubkey: None,
                    },
                )
            })
        });
        Ok(self
            .tool(base, None, cancel, step, |result| match result {
                Ok(()) => Verdict::ok("valid"),
                Err(e) => Verdict::failed("invalid", format!("{e:#}")),
            })
            .await)
    }
}

impl Server {
    /// The answer of `ask_user` when the question goes through the chat: the
    /// client has no elicitation form, or the app asked for the chat.
    fn ask_in_chat(&self) -> Verdict {
        let how = if self.chat_turns {
            // The app shows the question from this tool call. From here on the
            // other tools refuse to run, so no step uses a guessed answer.
            self.asked.store(true, Ordering::SeqCst);
            "The question is on the user's screen. End your turn now and call no other tool: \
             the user's next message is the answer. Do not guess the answer"
        } else {
            "This client has no answer form. Write the question to the user in your reply, word \
             for word, and end your turn: the user's next message is the answer. Do not guess \
             the answer"
        };
        Verdict::ok("asked_in_chat")
            .says(how)
            .with("answered", json!(false))
            .with("action", json!("chat"))
            .with("answer", Value::Null)
    }
}

#[tool_handler]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("slop", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

/// The start of every result: the tool, and the spec and invariant it uses.
fn base(tool: &str, call: &Result<Call>) -> Value {
    let mut value = json!({ "tool": tool, "writes": [] });
    if let Ok(Call { project, spec }) = call {
        if let Ok(spec) = project.spec(spec.as_deref()) {
            value["spec"] = json!(generate::slash(&spec));
        }
        value["invariant"] = json!(project.manifest.invariant);
    }
    value
}

/// The files `slop gen` makes for the spec, each with its path from the project root.
fn rendered(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    node: Option<&str>,
) -> Result<Vec<(PathBuf, String)>> {
    let targets = generate::render(project, quint, spec, node)?;
    Ok(targets.into_iter().flat_map(|t| t.files).collect())
}

/// The trace `slop trace` writes for `spec`, relative to the project root.
fn trace_path(project: &Project, spec: Option<&Path>) -> Result<PathBuf> {
    let spec = project.spec(spec)?;
    quint::default_trace_path(project, &spec)
}

/// The verdict of a simulation that ran to the end, if `e` carries one.
fn simulation(e: &anyhow::Error) -> Option<Simulation> {
    e.downcast_ref::<quint::Verdict>().map(|v| v.outcome)
}

/// `given`, resolved against the project root. It must exist inside the root.
fn inside(root: &Path, given: &str, what: &str) -> Result<PathBuf> {
    ensure!(!given.is_empty(), "the {what} path is empty");
    ensure!(
        !given.starts_with('-'),
        "the {what} path {given} must not start with `-`"
    );
    let path = root
        .join(given)
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("{what} file {given} not found"))?;
    if !path.starts_with(root) {
        bail!(
            "the {what} path {given} is outside the project {}",
            root.display()
        );
    }
    ensure!(path.is_file(), "the {what} path {given} is not a file");
    Ok(path)
}

/// Fails unless `name` is a node in slop.toml (not `bench`).
fn ensure_node(project: &Project, name: &str) -> Result<()> {
    let nodes: Vec<&str> = project
        .manifest
        .nodes
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    ensure!(
        nodes.contains(&name),
        "no node `{name}` in slop.toml. Nodes: {}",
        nodes.join(", ")
    );
    Ok(())
}

/// Fails unless `name` is a node in slop.toml or `bench`.
fn ensure_board(project: &Project, name: &str) -> Result<()> {
    if name == "bench" {
        return Ok(());
    }
    let nodes: Vec<&str> = project
        .manifest
        .nodes
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    ensure!(
        nodes.contains(&name),
        "no node `{name}` in slop.toml. Nodes: {}, or bench",
        nodes.join(", ")
    );
    Ok(())
}

/// The tool result: structured JSON, and the same facts as text. The first
/// line of the text is `<tool>: <verdict>`.
fn report(mut value: Value, verdict: Verdict, log: &str) -> CallToolResult {
    value["verdict"] = json!(verdict.name);
    value["ok"] = json!(!verdict.is_error);
    if let Some(message) = &verdict.message {
        value["message"] = json!(message);
    }
    for (key, field) in verdict.fields {
        value[key] = field;
    }
    let mut text = format!(
        "{}: {}",
        value["tool"].as_str().unwrap_or_default(),
        verdict.name
    );
    if let Some(message) = &verdict.message {
        text.push_str(&format!("\n{message}"));
    }
    if let Some(answer) = value["answer"].as_str() {
        text.push_str(&format!("\nThe user answered: {answer}"));
    }
    if !log.is_empty() {
        text.push_str(&format!("\n--- output ---\n{log}"));
    }
    value["log"] = json!(log);
    result(value, text, verdict.is_error)
}

/// The answer of a stub tool. It does nothing, whatever its input.
fn unavailable(tool: &str, why: &str) -> CallToolResult {
    let message = format!("{tool} is not available yet: {why}");
    let value =
        json!({ "tool": tool, "ok": false, "available": false, "message": message, "writes": [] });
    result(value, message, true)
}

fn result(value: Value, text: String, is_error: bool) -> CallToolResult {
    let mut result = if is_error {
        CallToolResult::structured_error(value)
    } else {
        CallToolResult::structured(value)
    };
    result.content = vec![rmcp::model::ContentBlock::text(text)];
    result
}
