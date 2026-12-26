//! Replay a LARP script on the bench and judge the boards against the trace.

pub mod bench;
pub mod fake;
pub mod itf;
pub mod judge;
pub mod script;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Map;

use crate::config::Project;
use crate::devices::{self, BoardMap, EsptoolProber};
use crate::exit;
use crate::generate::{self, model::Ty};
use crate::larp::bench::{Event, Link, SerialLink};
use crate::larp::judge::{Judge, Outcome};
use crate::larp::script::{Script, Step};
use crate::quint::Quint;
use crate::replay::{self, itf::Trace};

/// Minimum fraction of judged steps that must have at least one compared field.
pub const MIN_COMPARED_RATIO: f64 = 0.50;

const STALL_TIMEOUT: Duration = Duration::from_secs(3);
const ACK_TIMEOUT: Duration = Duration::from_secs(1);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const CLEAR_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_CMD_RETRIES: usize = 2;
const REBOOT_BACKWARD_JUMP_MS: i64 = 1000;
const MIN_LEVEL_SAMPLES_PER_SENSOR: usize = 2;

/// Named LARP outcome. See the LARP verdict table in `AGENTS.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeKind {
    /// Counterexample trace: boards followed the trace to the end.
    ReproducesBug,
    /// Counterexample trace: boards left the trace within one tick of the
    /// host-replay divergence step and on the node host replay names.
    LeavesTrace,
    /// Non-counterexample trace: boards followed the trace to the end.
    Matches,
    /// Boards diverged from a non-counterexample trace, or diverged from a
    /// counterexample at a different step or on a different node than host replay.
    Differs,
}

impl OutcomeKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::ReproducesBug => "reproduces_bug",
            Self::LeavesTrace => "leaves_trace",
            Self::Matches => "matches",
            Self::Differs => "differs",
        }
    }

    pub fn report_verdict(self) -> &'static str {
        match self {
            Self::LeavesTrace | Self::Matches => "pass",
            Self::ReproducesBug | Self::Differs => "fail",
        }
    }

    pub fn exit_code(self) -> exit::Code {
        match self {
            Self::LeavesTrace | Self::Matches => exit::Code::Ok,
            Self::ReproducesBug | Self::Differs => exit::Code::Fail,
        }
    }
}

/// What host replay predicts for the current spec on this trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostExpectation {
    pub counterexample: bool,
    /// Earliest `(step_i, node_name)` where host replay leaves the trace, if any.
    pub divergence: Option<(usize, String)>,
}

/// Summary of one completed LARP run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub outcome: OutcomeKind,
    pub compared_fields: usize,
    pub compared_steps: usize,
    pub judged_steps: usize,
    pub compared_nodes: BTreeSet<String>,
    pub expected_nodes: BTreeSet<String>,
    pub first_divergence: Option<(usize, BTreeSet<String>)>,
    /// Nodes that reported a valid `ev:"fw"` SHA-256 (matching `out/<node>/manifest.json` when present).
    pub verified_firmware: BTreeMap<String, String>,
}

/// Timing, sync, and firmware verification knobs for `run_with_link`.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub stall_timeout: Duration,
    pub ack_timeout: Duration,
    pub startup_timeout: Duration,
    pub clear_timeout: Duration,
    pub overrun_slack: Duration,
    /// Expected app `firmware_sha256` per node (from `out/<node>/manifest.json`).
    pub expected_firmware: BTreeMap<String, String>,
    /// Fail with `NoVerdict` unless every manifest node reports a matching `ev:"fw"`.
    pub require_firmware_match: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            stall_timeout: STALL_TIMEOUT,
            ack_timeout: ACK_TIMEOUT,
            startup_timeout: STARTUP_TIMEOUT,
            clear_timeout: CLEAR_TIMEOUT,
            overrun_slack: Duration::from_secs(30),
            expected_firmware: BTreeMap::new(),
            require_firmware_match: false,
        }
    }
}

/// Entry point for `slop larp <trace> --bench <port>`.
pub fn run_cli(
    config: Option<&Path>,
    spec_override: Option<&Path>,
    trace_arg: PathBuf,
    bench_port: String,
    require_firmware_match: bool,
) -> Result<()> {
    let project = Project::load(config)?;
    let spec = project.spec(spec_override)?;
    let quint = Quint::find(&project.root)?;

    let (script_path, itf_path) = resolve_trace_paths(&project.root, &trace_arg)?;
    let script_text = fs::read_to_string(&script_path)
        .with_context(|| format!("cannot read LARP script {}", script_path.display()))?;
    let script: Script = serde_json::from_str(&script_text)
        .with_context(|| format!("invalid LARP script {}", script_path.display()))?;
    check_unbound_actions(&script)?;

    if bench_port != "fake" {
        verify_bench_port(&project, &bench_port)?;
    }

    let rendered = generate::render(&project, &quint, &spec, None)?;
    let modes = extract_node_modes(&rendered);
    let host = compute_host_expectation(&project, &quint, &spec, &itf_path)?;
    let expected_nodes: Vec<String> = project
        .manifest
        .nodes
        .iter()
        .map(|n| n.name.clone())
        .collect();

    let mut link: Box<dyn Link> = if bench_port == "fake" {
        Box::new(fake::FakeBenchLink::spawn(&rendered).map_err(|err| {
            exit::error(
                exit::Code::NoVerdict,
                format!("cannot start fake bench: {err:#}"),
            )
        })?)
    } else {
        Box::new(SerialLink::open(&bench_port).map_err(|err| {
            exit::error(
                exit::Code::NoVerdict,
                format!("cannot open bench port {bench_port}: {err:#}"),
            )
        })?)
    };

    let expected_firmware = if bench_port != "fake" || require_firmware_match {
        load_expected_firmware_hashes(&project.root, &expected_nodes)?
    } else {
        BTreeMap::new()
    };

    let log_path = serial_log_path(&project.root, &script_path);
    let stop = install_ctrlc_flag();
    let opts = RunOptions {
        expected_firmware,
        require_firmware_match,
        ..RunOptions::default()
    };
    let summary = run_with_link(
        link.as_mut(),
        &script,
        modes,
        &expected_nodes,
        &host,
        &log_path,
        opts,
        &stop,
    )?;

    print_summary(&summary, &host, &log_path);
    match summary.outcome.exit_code() {
        exit::Code::Ok => Ok(()),
        code => Err(exit::error(
            code,
            format!(
                "LARP outcome `{}` (report verdict: `{}`)",
                summary.outcome.name(),
                summary.outcome.report_verdict()
            ),
        )),
    }
}

/// Runs the full LARP protocol over `link`, logs raw serial lines to
/// `log_path`, always attempts `@C clear` on exit, and returns the judged
/// `Summary` (or `exit::Code::NoVerdict` on setup/stall/incomplete runs).
#[allow(clippy::too_many_arguments)]
pub fn run_with_link(
    link: &mut dyn Link,
    script: &Script,
    modes: BTreeMap<String, Vec<String>>,
    expected_nodes: &[String],
    host: &HostExpectation,
    log_path: &Path,
    opts: RunOptions,
    stop: &AtomicBool,
) -> Result<Summary> {
    if script.steps.is_empty() {
        return Err(exit::error(
            exit::Code::NoVerdict,
            "LARP script has no steps",
        ));
    }
    check_unbound_actions(script)?;
    if script.tick_ms <= 0 {
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!("LARP script has invalid tick_ms: {}", script.tick_ms),
        ));
    }

    if let Some(parent) = log_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let log_file =
        File::create(log_path).with_context(|| format!("cannot create {}", log_path.display()))?;
    let mut logger = BufWriter::new(log_file);

    let mut state = SessionState {
        next_cmd_id: 1,
        heard_bench: false,
        last_event_at: Instant::now(),
        last_bench_t: None,
        anchor: None,
        judge: Judge::new(modes),
        expected_firmware: opts.expected_firmware.clone(),
        verified_firmware: BTreeMap::new(),
    };

    let result = drive_session(
        link,
        &mut logger,
        &mut state,
        script,
        expected_nodes,
        host,
        &opts,
        stop,
    );

    if state.heard_bench {
        let _ = send_clear(link, &mut logger, &mut state, opts.clear_timeout);
    }
    let _ = logger.flush();
    result
}

fn check_unbound_actions(script: &Script) -> Result<()> {
    if !script.unbound_actions.is_empty() {
        let shown: Vec<String> = script
            .unbound_actions
            .iter()
            .map(|u| format!("`{}` (step {})", u.action, u.i))
            .collect();
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!(
                "LARP script contains unbound action(s) with no bench @C command: {}",
                shown.join(", ")
            ),
        ));
    }
    Ok(())
}

struct SessionState {
    next_cmd_id: u32,
    heard_bench: bool,
    last_event_at: Instant,
    last_bench_t: Option<i64>,
    anchor: Option<i64>,
    judge: Judge,
    expected_firmware: BTreeMap<String, String>,
    verified_firmware: BTreeMap<String, String>,
}

#[allow(clippy::too_many_arguments)]
fn drive_session(
    link: &mut dyn Link,
    logger: &mut BufWriter<File>,
    state: &mut SessionState,
    script: &Script,
    expected_nodes: &[String],
    host: &HostExpectation,
    opts: &RunOptions,
    stop: &AtomicBool,
) -> Result<Summary> {
    let run_start = Instant::now();
    let script_span_ms = script.steps.last().map(|s| s.t_ms).unwrap_or(0).max(0) as u64;
    let max_wall = opts.startup_timeout
        + Duration::from_millis(script_span_ms.saturating_mul(3))
        + opts.overrun_slack;

    // Phase 1: wait for bench frame, every manifest node, and sensor LEVEL phase check.
    let mut heard_nodes: BTreeSet<String> = BTreeSet::new();
    let mut sensor_levels: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let expected_set: BTreeSet<String> = expected_nodes.iter().cloned().collect();
    let sensors: Vec<String> = expected_nodes
        .iter()
        .filter(|n| n.as_str() != "controller")
        .cloned()
        .collect();

    let startup_deadline = Instant::now() + opts.startup_timeout;
    loop {
        check_interrupt_and_overrun(stop, run_start, max_wall)?;
        if Instant::now() >= startup_deadline {
            let missing: Vec<&String> = expected_set.difference(&heard_nodes).collect();
            return Err(exit::error(
                exit::Code::NoVerdict,
                if !state.heard_bench {
                    "timed out waiting for a bench frame on serial port".into()
                } else if !missing.is_empty() {
                    format!("timed out waiting for nodes: {missing:?}")
                } else {
                    "timed out waiting for forwarded sensor LEVEL frames".into()
                },
            ));
        }

        let Some(ev) = read_event(link, logger, state, opts.stall_timeout, stop)? else {
            continue;
        };

        if let Event::Msg {
            t, src, kind, act, ..
        } = &ev
        {
            if expected_set.contains(src) {
                heard_nodes.insert(src.clone());
            }
            if kind == "LEVEL" && act == "fwd" && sensors.contains(src) {
                sensor_levels.entry(src.clone()).or_default().push(*t);
            }
        }

        let all_nodes_heard = expected_set.is_subset(&heard_nodes);
        let sensors_ready = sensors.iter().all(|s| {
            sensor_levels
                .get(s)
                .is_some_and(|ts| ts.len() >= MIN_LEVEL_SAMPLES_PER_SENSOR)
        });
        if state.heard_bench && all_nodes_heard && sensors_ready {
            break;
        }
    }

    // Check sensor LEVEL alignment within half a tick and compute when the
    // plant tick before the next LEVEL of every sensor arrives.
    let send_plant_at = compute_set_plant_time(&sensors, &sensor_levels, script.tick_ms)?;

    // Phase 2: wait until the plant tick before the next LEVEL of every sensor,
    // then send step 0 (`set_plant`) and establish anchor = ack.t.
    let first = &script.steps[0];
    if let Some(target_t) = send_plant_at
        && first.action == "set_plant"
    {
        while state.last_bench_t.unwrap_or(0) < target_t {
            check_interrupt_and_overrun(stop, run_start, max_wall)?;
            let _ = read_event(link, logger, state, opts.stall_timeout, stop)?;
        }
    }

    let anchor = if first.action == "set_plant" {
        let cmd_id = alloc_id(state);
        let cmd_line = bench::format_cmd(cmd_id, &first.action, &first.args).map_err(|err| {
            exit::error(
                exit::Code::NoVerdict,
                format!("cannot format set_plant: {err:#}"),
            )
        })?;
        send_and_wait_ack(
            link,
            logger,
            state,
            cmd_id,
            &cmd_line,
            opts.ack_timeout,
            opts.stall_timeout,
            stop,
        )?
    } else {
        state.last_bench_t.ok_or_else(|| {
            exit::error(
                exit::Code::NoVerdict,
                "no bench timestamp before first step",
            )
        })?
    };
    state.anchor = Some(anchor);

    // Phase 3: drive remaining command steps at anchor + step.t_ms, then wait
    // until anchor + last_step.t_ms + tick_ms so the final window completes.
    let cmd_steps: Vec<&Step> = script.steps[1..]
        .iter()
        .filter(|s| s.action != "tick")
        .collect();
    let mut next_cmd_idx = 0usize;
    let end_bench_t = anchor + script.steps.last().map(|s| s.t_ms).unwrap_or(0) + script.tick_ms;

    while state.last_bench_t.unwrap_or(anchor) < end_bench_t || next_cmd_idx < cmd_steps.len() {
        check_interrupt_and_overrun(stop, run_start, max_wall)?;

        while next_cmd_idx < cmd_steps.len() {
            let step = cmd_steps[next_cmd_idx];
            let target_t = anchor + step.t_ms;
            if state.last_bench_t.unwrap_or(anchor) < target_t {
                break;
            }
            let cmd_id = alloc_id(state);
            let cmd_line = bench::format_cmd(cmd_id, &step.action, &step.args).map_err(|err| {
                exit::error(
                    exit::Code::NoVerdict,
                    format!("step {}: cannot format `{}`: {err:#}", step.i, step.action),
                )
            })?;
            send_and_wait_ack(
                link,
                logger,
                state,
                cmd_id,
                &cmd_line,
                opts.ack_timeout,
                opts.stall_timeout,
                stop,
            )?;
            next_cmd_idx += 1;
        }

        if state.last_bench_t.unwrap_or(anchor) >= end_bench_t && next_cmd_idx >= cmd_steps.len() {
            break;
        }

        let _ = read_event(link, logger, state, opts.stall_timeout, stop)?;
    }

    // Phase 4: judge every step.
    let mut step_outcomes = Vec::with_capacity(script.steps.len());
    for step in &script.steps {
        let outcome = state.judge.judge_step(step, anchor, script.tick_ms);
        step_outcomes.push((step.i, step.t_ms, outcome));
    }

    if opts.require_firmware_match {
        for node in expected_nodes {
            if !state.expected_firmware.contains_key(node) {
                return Err(exit::error(
                    exit::Code::NoVerdict,
                    format!(
                        "missing build manifest out/{node}/manifest.json for --require-firmware-match; run `slop build {node}` first"
                    ),
                ));
            }
            if !state.verified_firmware.contains_key(node) {
                return Err(exit::error(
                    exit::Code::NoVerdict,
                    format!(
                        "board `{node}` did not report its firmware_sha256 (`ev:\"fw\"`) during LARP"
                    ),
                ));
            }
        }
    }

    let mut summary = evaluate(script, host, &step_outcomes)?;
    summary.verified_firmware = state.verified_firmware.clone();
    Ok(summary)
}

/// Evaluates judged step outcomes against `host` using the named verdict table
/// and enforces `MIN_COMPARED_RATIO`.
pub fn evaluate(
    script: &Script,
    host: &HostExpectation,
    step_outcomes: &[(usize, i64, Outcome)],
) -> Result<Summary> {
    let mut expected_nodes = BTreeSet::new();
    for step in &script.steps {
        for node in step.expect.keys() {
            expected_nodes.insert(node.clone());
        }
    }

    // Step 0 (initial state) is shown, not compared.
    let judged = if step_outcomes.len() > 1 {
        &step_outcomes[1..]
    } else {
        &[]
    };

    let judged_steps = judged.len();
    let mut compared_steps = 0usize;
    let mut compared_fields = 0usize;
    let mut compared_nodes = BTreeSet::new();
    let mut first_divergence: Option<(usize, i64, BTreeSet<String>)> = None;

    for (step_i, step_t_ms, outcome) in judged {
        let cmp = outcome.compared();
        if cmp > 0 {
            compared_steps += 1;
            compared_fields += cmp;
            compared_nodes.extend(outcome.compared_nodes());
        }
        if first_divergence.is_none() && outcome.diverges() {
            first_divergence = Some((*step_i, *step_t_ms, outcome.diverging_nodes()));
        }
    }

    if compared_fields == 0 || judged_steps == 0 {
        return Err(exit::error(
            exit::Code::NoVerdict,
            "no fields were compared during LARP run",
        ));
    }

    let ratio = (compared_steps as f64) / (judged_steps as f64);
    if ratio < MIN_COMPARED_RATIO {
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!(
                "too few steps compared: {compared_steps}/{judged_steps} ({:.0}% < {:.0}% minimum)",
                ratio * 100.0,
                MIN_COMPARED_RATIO * 100.0
            ),
        ));
    }

    let outcome = match (host.counterexample, &first_divergence, &host.divergence) {
        (true, None, _) => OutcomeKind::ReproducesBug,
        (true, Some((_, div_t_ms, div_nodes)), Some((exp_step_i, exp_node))) => {
            let exp_t_ms = script
                .steps
                .iter()
                .find(|s| s.i == *exp_step_i)
                .map(|s| s.t_ms);
            let within_one_tick = exp_t_ms.is_some_and(|t| (div_t_ms - t).abs() <= script.tick_ms);
            let same_node = div_nodes.len() == 1 && div_nodes.contains(exp_node);
            if within_one_tick && same_node {
                OutcomeKind::LeavesTrace
            } else {
                OutcomeKind::Differs
            }
        }
        (true, Some(_), None) => OutcomeKind::Differs,
        (false, None, _) => OutcomeKind::Matches,
        (false, Some(_), _) => OutcomeKind::Differs,
    };

    Ok(Summary {
        outcome,
        compared_fields,
        compared_steps,
        judged_steps,
        compared_nodes,
        expected_nodes,
        first_divergence: first_divergence.map(|(i, _, nodes)| (i, nodes)),
        verified_firmware: BTreeMap::new(),
    })
}

/// Checks sensor `LEVEL` phase alignment modulo their measured period, and
/// returns the bench timestamp (`earliest_next_level - tick_ms`) at which to
/// send `set_plant` so it lands before the plant tick preceding the next
/// `LEVEL` of every sensor.
fn compute_set_plant_time(
    sensors: &[String],
    sensor_levels: &BTreeMap<String, Vec<i64>>,
    tick_ms: i64,
) -> Result<Option<i64>> {
    let mut stats: Vec<(&String, i64, i64)> = Vec::new();
    for s in sensors {
        if let Some(ts) = sensor_levels.get(s)
            && ts.len() >= 2
        {
            let last = ts[ts.len() - 1];
            let prev = ts[ts.len() - 2];
            let period = (last - prev).max(tick_ms);
            stats.push((s, last, period));
        }
    }
    if stats.is_empty() {
        return Ok(None);
    }

    let half_tick = tick_ms / 2;
    if stats.len() >= 2 {
        // Measure pairwise circular phase distance modulo the reference period.
        let period = stats[0].2;
        let mut max_gap = 0i64;
        for i in 0..stats.len() {
            for j in (i + 1)..stats.len() {
                let d = (stats[i].1 - stats[j].1).rem_euclid(period);
                let gap = d.min(period - d);
                max_gap = max_gap.max(gap);
            }
        }
        if max_gap > half_tick {
            return Err(exit::error(
                exit::Code::NoVerdict,
                format!(
                    "sensor LEVEL frames are {max_gap} ms apart (limit {half_tick} ms). \
                     Run `.agents/skills/boards/reset_sensors.py <tank> <cistern>`, wait 3 s and run again"
                ),
            ));
        }
    }

    let now_t = stats.iter().map(|(_, last, _)| *last).max().unwrap_or(0);
    let earliest_next = stats
        .iter()
        .map(|(_, last, period)| {
            let mut next = *last + *period;
            while next <= now_t {
                next += *period;
            }
            next
        })
        .min()
        .unwrap_or(now_t);

    Ok(Some(earliest_next - tick_ms))
}

fn read_event(
    link: &mut dyn Link,
    logger: &mut BufWriter<File>,
    state: &mut SessionState,
    stall_timeout: Duration,
    stop: &AtomicBool,
) -> Result<Option<Event>> {
    let line = link.read_line(Duration::from_millis(100)).map_err(|err| {
        exit::error(
            exit::Code::NoVerdict,
            format!("bench serial read failed: {err:#}"),
        )
    })?;

    if stop.load(Ordering::Relaxed) {
        return Err(exit::error(exit::Code::NoVerdict, "interrupted by Ctrl-C"));
    }

    let Some(line) = line else {
        if state.last_event_at.elapsed() >= stall_timeout {
            return Err(exit::error(
                exit::Code::NoVerdict,
                format!(
                    "bench stall: no @L line for {:.1} s",
                    stall_timeout.as_secs_f64()
                ),
            ));
        }
        return Ok(None);
    };

    let _ = writeln!(logger, "{line}");
    let ev = match bench::parse_line(&line) {
        Ok(Some(ev)) => ev,
        Ok(None) | Err(_) => {
            if state.last_event_at.elapsed() >= stall_timeout {
                return Err(exit::error(
                    exit::Code::NoVerdict,
                    format!(
                        "bench stall: no @L line for {:.1} s",
                        stall_timeout.as_secs_f64()
                    ),
                ));
            }
            return Ok(None);
        }
    };

    state.last_event_at = Instant::now();
    if is_bench_frame(&ev) {
        state.heard_bench = true;
    }

    let t = ev.t_ms();
    if let Some(prev_t) = state.last_bench_t
        && state.anchor.is_some()
        && prev_t - t > REBOOT_BACKWARD_JUMP_MS
    {
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!("bench timestamp jumped backwards from {prev_t} ms to {t} ms (bench reset?)"),
        ));
    }
    state.last_bench_t = Some(t);
    if let Event::Fw { node, sha256, .. } = &ev {
        verify_reported_firmware(state, node, sha256)?;
    }
    state.judge.observe(&ev);
    Ok(Some(ev))
}

fn normalize_sha256(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

fn verify_reported_firmware(state: &mut SessionState, node: &str, raw_sha256: &str) -> Result<()> {
    let actual = normalize_sha256(raw_sha256).ok_or_else(|| {
        exit::error(
            exit::Code::NoVerdict,
            format!("board `{node}` reported invalid firmware_sha256 `{raw_sha256}`"),
        )
    })?;
    if let Some(expected) = state.expected_firmware.get(node)
        && expected != &actual
    {
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!(
                "board `{node}` is running firmware `{actual}`, expected `{expected}` from out/{node}/manifest.json. Flash the board first"
            ),
        ));
    }
    state.verified_firmware.insert(node.to_string(), actual);
    Ok(())
}

/// Reads `images[role == "app"].sha256` from `out/<node>/manifest.json` for each
/// node that has a build manifest on disk.
pub fn load_expected_firmware_hashes(
    root: &Path,
    nodes: &[String],
) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for node in nodes {
        let path = root.join("out").join(node).join("manifest.json");
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("cannot read {}", path.display()));
            }
        };
        let value: serde_json::Value = serde_json::from_str(&text)
            .with_context(|| format!("invalid JSON in {}", path.display()))?;
        let app_sha = value
            .get("images")
            .and_then(|v| v.as_array())
            .and_then(|imgs| {
                imgs.iter()
                    .find(|img| img.get("role").and_then(|r| r.as_str()) == Some("app"))
            })
            .and_then(|img| img.get("sha256"))
            .and_then(|s| s.as_str())
            .and_then(normalize_sha256);
        if let Some(sha) = app_sha {
            out.insert(node.clone(), sha);
        }
    }
    Ok(out)
}

fn is_bench_frame(ev: &Event) -> bool {
    match ev {
        Event::Plant { .. }
        | Event::Ack { .. }
        | Event::Fault { .. }
        | Event::Relay { .. }
        | Event::Fw { .. } => true,
        Event::Msg { src, .. } => src == "bench",
    }
}

#[allow(clippy::too_many_arguments)]
fn send_and_wait_ack(
    link: &mut dyn Link,
    logger: &mut BufWriter<File>,
    state: &mut SessionState,
    cmd_id: u32,
    cmd_line: &str,
    ack_timeout: Duration,
    stall_timeout: Duration,
    stop: &AtomicBool,
) -> Result<i64> {
    for attempt in 0..=MAX_CMD_RETRIES {
        link.write_line(cmd_line).map_err(|err| {
            exit::error(
                exit::Code::NoVerdict,
                format!("bench serial write failed: {err:#}"),
            )
        })?;
        let deadline = Instant::now() + ack_timeout;
        while Instant::now() < deadline {
            let Some(ev) = read_event(link, logger, state, stall_timeout, stop)? else {
                continue;
            };
            if let Event::Ack { t, id, ok } = ev
                && id == cmd_id
            {
                if ok {
                    return Ok(t);
                }
                return Err(exit::error(
                    exit::Code::NoVerdict,
                    format!("bench rejected command id {cmd_id}: {}", cmd_line.trim()),
                ));
            }
        }
        if attempt == MAX_CMD_RETRIES {
            return Err(exit::error(
                exit::Code::NoVerdict,
                format!(
                    "no ack for command id {cmd_id} after {} attempts",
                    MAX_CMD_RETRIES + 1
                ),
            ));
        }
    }
    unreachable!()
}

fn send_clear(
    link: &mut dyn Link,
    logger: &mut BufWriter<File>,
    state: &mut SessionState,
    timeout: Duration,
) -> Result<()> {
    state.anchor = None;
    state.last_bench_t = None;
    state.last_event_at = Instant::now();
    let cmd_id = alloc_id(state);
    let line = bench::format_cmd(cmd_id, "clear", &Map::new())?;
    link.write_line(&line)?;
    let deadline = Instant::now() + timeout;
    let never_stop = AtomicBool::new(false);
    while Instant::now() < deadline {
        if let Ok(Some(Event::Ack { id, .. })) =
            read_event(link, logger, state, timeout, &never_stop)
            && id == cmd_id
        {
            return Ok(());
        }
    }
    Ok(())
}

fn alloc_id(state: &mut SessionState) -> u32 {
    let id = state.next_cmd_id;
    state.next_cmd_id = state.next_cmd_id.wrapping_add(1).max(1);
    id
}

fn check_interrupt_and_overrun(
    stop: &AtomicBool,
    run_start: Instant,
    max_wall: Duration,
) -> Result<()> {
    if stop.load(Ordering::Relaxed) {
        return Err(exit::error(exit::Code::NoVerdict, "interrupted by Ctrl-C"));
    }
    if run_start.elapsed() > max_wall {
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!(
                "LARP run exceeded maximum duration ({:.1} s)",
                max_wall.as_secs_f64()
            ),
        ));
    }
    Ok(())
}

/// Passive prober used during port discovery so `slop larp` never opens or
/// resets any board other than `--bench`.
struct PassiveProber;

impl devices::Prober for PassiveProber {
    fn probe(&self, _port: &str) -> Result<Option<devices::ProbeResult>> {
        Ok(None)
    }
}

fn verify_bench_port(project: &Project, port: &str) -> Result<()> {
    let boards = BoardMap::load(&project.root)?;
    let raw_ports = devices::enumerate_ports().unwrap_or_default();
    let discovered =
        devices::discover_devices(&raw_ports, boards.as_ref(), &PassiveProber).unwrap_or_default();
    devices::verify_board_identity(
        boards.as_ref(),
        Some(&project.manifest),
        "bench",
        port,
        &discovered,
        &EsptoolProber,
    )
    .map_err(|err| exit::error(exit::Code::NoVerdict, format!("{err:#}")))?;
    Ok(())
}

fn resolve_trace_paths(root: &Path, arg: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    let full = if arg.is_absolute() || arg.exists() {
        arg.to_path_buf()
    } else {
        root.join(arg)
    };
    let name = full
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| anyhow!("invalid trace path: {}", full.display()))?;

    if let Some(stem) = name.strip_suffix(".larp.json") {
        let itf = full.with_file_name(format!("{stem}.itf.json"));
        Ok((full, itf.exists().then_some(itf)))
    } else if name.ends_with(".itf.json") {
        let script = script::path_for(&full)?;
        ensure!(
            script.exists(),
            "missing LARP script {} for trace {}. Run `slop trace --itf {}` first",
            script.display(),
            full.display(),
            full.display()
        );
        Ok((script, Some(full)))
    } else {
        bail!(
            "expected a `.larp.json` script or `.itf.json` trace, got {}",
            full.display()
        );
    }
}

fn serial_log_path(root: &Path, script_path: &Path) -> PathBuf {
    let name = script_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("run")
        .strip_suffix(".larp.json")
        .unwrap_or("run");
    root.join("out")
        .join("larp")
        .join(format!("{name}.serial.log"))
}

fn extract_node_modes(rendered: &[generate::Rendered]) -> BTreeMap<String, Vec<String>> {
    let mut modes = BTreeMap::new();
    for item in rendered {
        let state_rec = &item.module.records[item.module.state];
        if let Some((_, Ty::Enum(enum_idx))) = state_rec.fields.iter().find(|(n, _)| n == "mode") {
            let variants = item.module.enums[*enum_idx].variants.clone();
            modes.insert(item.label.clone(), variants);
        }
    }
    modes
}

fn compute_host_expectation(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    itf_path: &Option<PathBuf>,
) -> Result<HostExpectation> {
    let Some(itf_path) = itf_path else {
        return Ok(HostExpectation {
            counterexample: true,
            divergence: None,
        });
    };
    let trace = Trace::load(itf_path)?;
    let mut earliest: Option<(usize, String)> = None;
    for node in &project.manifest.nodes {
        match replay::divergence(project, quint, spec, &node.name, &trace) {
            Ok(Some(step_i)) => {
                if earliest.as_ref().is_none_or(|(best, _)| step_i < *best) {
                    earliest = Some((step_i, node.name.clone()));
                }
            }
            Ok(None) => {}
            Err(err) if err.downcast_ref::<replay::Restart>().is_some() => {
                return Err(exit::error(
                    exit::Code::NoVerdict,
                    format!("host replay cannot judge trace with node restart: {err:#}"),
                ));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(HostExpectation {
        counterexample: trace.violation,
        divergence: earliest,
    })
}

fn print_summary(summary: &Summary, host: &HostExpectation, log_path: &Path) {
    let uncompared: Vec<&str> = summary
        .expected_nodes
        .difference(&summary.compared_nodes)
        .map(String::as_str)
        .collect();
    if !uncompared.is_empty() {
        let compared: Vec<&str> = summary.compared_nodes.iter().map(String::as_str).collect();
        println!(
            "note: compared {} only ({} sent no STATE changes; nodes send STATE only on change)",
            compared.join(", "),
            uncompared.join(", ")
        );
    }
    if let Some((step_i, nodes)) = &summary.first_divergence {
        let list: Vec<&str> = nodes.iter().map(String::as_str).collect();
        println!("first divergence: step {step_i} on {}", list.join(", "));
    }
    if let Some((exp_i, exp_node)) = &host.divergence {
        println!("host replay expects divergence at step {exp_i} on {exp_node}");
    }
    let unverified_fw: Vec<&str> = summary
        .expected_nodes
        .iter()
        .filter(|n| !summary.verified_firmware.contains_key(n.as_str()))
        .map(String::as_str)
        .collect();
    if !summary.verified_firmware.is_empty() {
        let verified: Vec<String> = summary
            .verified_firmware
            .iter()
            .map(|(n, h)| format!("{n}={}", &h[..12]))
            .collect();
        println!("firmware verified: {}", verified.join(", "));
    }
    if !unverified_fw.is_empty() {
        println!(
            "note: firmware_sha256 not reported by boards: {}",
            unverified_fw.join(", ")
        );
    }
    println!(
        "compared: {} fields across {}/{} steps",
        summary.compared_fields, summary.compared_steps, summary.judged_steps
    );
    println!(
        "outcome: {} (report verdict: {})",
        summary.outcome.name(),
        summary.outcome.report_verdict()
    );
    println!("serial log: {}", log_path.display());
}

fn install_ctrlc_flag() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let _ = ctrlc::set_handler(move || {
        flag.store(true, Ordering::Relaxed);
    });
    stop
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

    struct FakeLink {
        incoming: VecDeque<String>,
        sent: Vec<String>,
        auto_ack: bool,
        bench_t: i64,
    }

    impl FakeLink {
        fn new(lines: Vec<String>) -> Self {
            Self {
                incoming: lines.into(),
                sent: Vec::new(),
                auto_ack: true,
                bench_t: 1000,
            }
        }
    }

    impl Link for FakeLink {
        fn read_line(&mut self, _timeout: Duration) -> Result<Option<String>> {
            Ok(self.incoming.pop_front())
        }

        fn write_line(&mut self, line: &str) -> Result<()> {
            self.sent.push(line.to_owned());
            if self.auto_ack
                && let Some(payload) = line.strip_prefix("@C ")
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(payload.trim())
                && let Some(id) = v.get("id").and_then(|x| x.as_u64())
            {
                let ack = format!(
                    r#"@L {{"t":{},"ev":"ack","id":{id},"ok":true}}"#,
                    self.bench_t
                );
                self.incoming.push_front(ack);
            }
            Ok(())
        }
    }

    fn demo_modes() -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([
            ("controller".into(), vec!["Off".into(), "On".into()]),
            ("tank".into(), vec!["Boot".into(), "Run".into()]),
            ("cistern".into(), vec!["Boot".into(), "Run".into()]),
        ])
    }

    fn demo_script() -> Script {
        let mk_expect = |state: &str, pump: bool| {
            let mut ctrl = Map::new();
            ctrl.insert("state".into(), json!(state));
            ctrl.insert("pump".into(), json!(pump));
            let mut tank = Map::new();
            tank.insert("state".into(), json!("Run"));
            let mut cistern = Map::new();
            cistern.insert("state".into(), json!("Run"));
            BTreeMap::from([
                ("cistern".into(), cistern),
                ("controller".into(), ctrl),
                ("tank".into(), tank),
            ])
        };

        let mut plant_args = Map::new();
        plant_args.insert("tank".into(), json!(400));
        plant_args.insert("cistern".into(), json!(1000));

        let mut fault_args = Map::new();
        fault_args.insert("kind".into(), json!("node_down"));
        fault_args.insert("node".into(), json!("tank"));

        Script {
            spec: "quint/tank_pump/system_v1.qnt".into(),
            spec_sha256: "abc".into(),
            invariant: "safe".into(),
            tick_ms: 100,
            steps: vec![
                Step {
                    i: 1,
                    t_ms: 0,
                    action: "set_plant".into(),
                    args: plant_args,
                    expect: mk_expect("Off", false),
                },
                Step {
                    i: 2,
                    t_ms: 100,
                    action: "tick".into(),
                    args: Map::new(),
                    expect: mk_expect("On", true),
                },
                Step {
                    i: 3,
                    t_ms: 200,
                    action: "fault_on".into(),
                    args: fault_args,
                    expect: mk_expect("On", true),
                },
                Step {
                    i: 4,
                    t_ms: 300,
                    action: "tick".into(),
                    args: Map::new(),
                    expect: mk_expect("On", true),
                },
            ],
            unbound_actions: Vec::new(),
        }
    }

    fn startup_lines() -> Vec<String> {
        vec![
            r#"@L {"t":800,"ev":"plant","tank":500,"cistern":500,"pump":false}"#.into(),
            r#"@L {"t":810,"ev":"msg","src":"tank","dst":"controller","type":"LEVEL","seq":1,"val":500,"act":"fwd"}"#.into(),
            r#"@L {"t":820,"ev":"msg","src":"cistern","dst":"controller","type":"LEVEL","seq":1,"val":500,"act":"fwd"}"#.into(),
            r#"@L {"t":830,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":1,"val":0,"act":"fwd"}"#.into(),
            r#"@L {"t":910,"ev":"msg","src":"tank","dst":"controller","type":"LEVEL","seq":2,"val":500,"act":"fwd"}"#.into(),
            r#"@L {"t":920,"ev":"msg","src":"cistern","dst":"controller","type":"LEVEL","seq":2,"val":500,"act":"fwd"}"#.into(),
        ]
    }

    fn fast_opts() -> RunOptions {
        RunOptions {
            stall_timeout: Duration::from_millis(200),
            ack_timeout: Duration::from_millis(200),
            startup_timeout: Duration::from_secs(2),
            clear_timeout: Duration::from_millis(100),
            overrun_slack: Duration::from_secs(2),
            expected_firmware: BTreeMap::new(),
            require_firmware_match: false,
        }
    }

    #[test]
    fn counterexample_followed_to_end_is_reproduces_bug() {
        let mut lines = startup_lines();
        lines.extend([
            r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"STATE","seq":2,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":3,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1200,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":4,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1300,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":5,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1400,"ev":"plant","tank":450,"cistern":950,"pump":true}"#.into(),
        ]);
        let mut link = FakeLink::new(lines);
        let dir = tempdir().unwrap();
        let log = dir.path().join("v1.serial.log");
        let nodes = vec!["controller".into(), "tank".into(), "cistern".into()];
        let host = HostExpectation {
            counterexample: true,
            divergence: None,
        };
        let stop = AtomicBool::new(false);

        let summary = run_with_link(
            &mut link,
            &demo_script(),
            demo_modes(),
            &nodes,
            &host,
            &log,
            fast_opts(),
            &stop,
        )
        .unwrap();

        assert_eq!(summary.outcome, OutcomeKind::ReproducesBug);
        assert_eq!(summary.outcome.name(), "reproduces_bug");
        assert_eq!(summary.outcome.report_verdict(), "fail");
        assert_eq!(summary.outcome.exit_code(), exit::Code::Fail);
        assert!(link.sent.iter().any(|c| c.contains(r#""cmd":"clear""#)));
        assert!(log.exists());
    }

    #[test]
    fn counterexample_left_at_host_step_is_leaves_trace() {
        let mut lines = startup_lines();
        lines.extend([
            r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"STATE","seq":2,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":3,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1200,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":4,"val":1,"act":"fwd"}"#.into(),
            // Controller leaves trace at step 4 (t=300 -> bench 1300): shuts pump off.
            r#"@L {"t":1300,"ev":"msg","src":"controller","dst":"bench","type":"STATE","seq":5,"val":0,"act":"fwd"}"#.into(),
            r#"@L {"t":1300,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":6,"val":0,"act":"fwd"}"#.into(),
            r#"@L {"t":1400,"ev":"plant","tank":450,"cistern":950,"pump":false}"#.into(),
        ]);
        let mut link = FakeLink::new(lines);
        let dir = tempdir().unwrap();
        let log = dir.path().join("v2.serial.log");
        let nodes = vec!["controller".into(), "tank".into(), "cistern".into()];
        let host = HostExpectation {
            counterexample: true,
            divergence: Some((4, "controller".into())),
        };
        let stop = AtomicBool::new(false);

        let summary = run_with_link(
            &mut link,
            &demo_script(),
            demo_modes(),
            &nodes,
            &host,
            &log,
            fast_opts(),
            &stop,
        )
        .unwrap();

        assert_eq!(summary.outcome, OutcomeKind::LeavesTrace);
        assert_eq!(summary.outcome.name(), "leaves_trace");
        assert_eq!(summary.outcome.report_verdict(), "pass");
        assert_eq!(summary.outcome.exit_code(), exit::Code::Ok);
    }

    #[test]
    fn non_counterexample_matches_and_differs() {
        let script = demo_script();
        let match_row = judge::Row {
            node: "controller".into(),
            field: "pump".into(),
            expected: "true".into(),
            actual: Some("true".into()),
            matched: Some(true),
        };
        let diverge_row = judge::Row {
            node: "controller".into(),
            field: "pump".into(),
            expected: "true".into(),
            actual: Some("false".into()),
            matched: Some(false),
        };

        let host = HostExpectation {
            counterexample: false,
            divergence: None,
        };
        let ok_outcomes = vec![
            (
                1,
                0,
                Outcome {
                    rows: vec![match_row.clone()],
                },
            ),
            (
                2,
                100,
                Outcome {
                    rows: vec![match_row.clone()],
                },
            ),
            (
                3,
                200,
                Outcome {
                    rows: vec![match_row.clone()],
                },
            ),
            (
                4,
                300,
                Outcome {
                    rows: vec![match_row.clone()],
                },
            ),
        ];
        assert_eq!(
            evaluate(&script, &host, &ok_outcomes).unwrap().outcome,
            OutcomeKind::Matches
        );

        let bad_outcomes = vec![
            (
                1,
                0,
                Outcome {
                    rows: vec![match_row.clone()],
                },
            ),
            (
                2,
                100,
                Outcome {
                    rows: vec![match_row.clone()],
                },
            ),
            (
                3,
                200,
                Outcome {
                    rows: vec![diverge_row],
                },
            ),
            (
                4,
                300,
                Outcome {
                    rows: vec![match_row],
                },
            ),
        ];
        assert_eq!(
            evaluate(&script, &host, &bad_outcomes).unwrap().outcome,
            OutcomeKind::Differs
        );
    }

    #[test]
    fn below_minimum_compared_ratio_returns_no_verdict() {
        let script = demo_script();
        let match_row = judge::Row {
            node: "controller".into(),
            field: "pump".into(),
            expected: "true".into(),
            actual: Some("true".into()),
            matched: Some(true),
        };
        let unseen_row = judge::Row {
            node: "controller".into(),
            field: "pump".into(),
            expected: "true".into(),
            actual: None,
            matched: None,
        };
        // Only 1 of 3 judged steps compared (33% < 50%).
        let outcomes = vec![
            (
                1,
                0,
                Outcome {
                    rows: vec![unseen_row.clone()],
                },
            ),
            (
                2,
                100,
                Outcome {
                    rows: vec![match_row],
                },
            ),
            (
                3,
                200,
                Outcome {
                    rows: vec![unseen_row.clone()],
                },
            ),
            (
                4,
                300,
                Outcome {
                    rows: vec![unseen_row],
                },
            ),
        ];
        let host = HostExpectation {
            counterexample: true,
            divergence: None,
        };
        let err = evaluate(&script, &host, &outcomes).unwrap_err();
        assert_eq!(exit::code(&err), exit::Code::NoVerdict);
    }

    #[test]
    fn stall_returns_no_verdict_and_sends_clear() {
        // Startup completes, then bench goes silent.
        let mut link = FakeLink::new(startup_lines());
        let dir = tempdir().unwrap();
        let log = dir.path().join("stall.serial.log");
        let nodes = vec!["controller".into(), "tank".into(), "cistern".into()];
        let host = HostExpectation {
            counterexample: true,
            divergence: None,
        };
        let stop = AtomicBool::new(false);

        let err = run_with_link(
            &mut link,
            &demo_script(),
            demo_modes(),
            &nodes,
            &host,
            &log,
            fast_opts(),
            &stop,
        )
        .unwrap_err();

        assert_eq!(exit::code(&err), exit::Code::NoVerdict);
        assert!(link.sent.iter().any(|c| c.contains(r#""cmd":"clear""#)));
    }

    #[test]
    fn sensor_alignment_uses_phase_modulo_period_and_schedules_set_plant() {
        let sensors = vec!["tank".into(), "cistern".into()];
        // Tank is on cycle 2 (2000 ms), cistern last sample was on cycle 1 (1010 ms),
        // period = 1000 ms -> circular phase gap is 10 ms <= 50 ms.
        let levels = BTreeMap::from([
            ("tank".into(), vec![1000, 2000]),
            ("cistern".into(), vec![10, 1010]),
        ]);
        let send_at = compute_set_plant_time(&sensors, &levels, 100).unwrap();
        // Next LEVEL after now_t=2000: cistern at 2010, tank at 3000 -> earliest 2010, minus 100 = 1910.
        assert_eq!(send_at, Some(1910));

        // Misaligned sensors: 400 ms apart modulo 1000 ms -> NoVerdict (exit 3).
        let misaligned = BTreeMap::from([
            ("tank".into(), vec![1000, 2000]),
            ("cistern".into(), vec![400, 1400]),
        ]);
        let err = compute_set_plant_time(&sensors, &misaligned, 100).unwrap_err();
        assert_eq!(exit::code(&err), exit::Code::NoVerdict);
    }

    #[test]
    fn script_with_unbound_actions_returns_no_verdict() {
        let mut script = demo_script();
        script.unbound_actions.push(script::UnboundAction {
            i: 2,
            action: "sensor_break".into(),
        });
        let err = check_unbound_actions(&script).unwrap_err();
        assert_eq!(exit::code(&err), exit::Code::NoVerdict);
        assert!(err.to_string().contains("sensor_break"));
        assert!(err.to_string().contains("step 2"));
    }

    #[test]
    fn firmware_hash_match_is_recorded_and_mismatch_or_missing_fails_with_no_verdict() {
        let good_ctrl = "a".repeat(64);
        let good_tank = "b".repeat(64);
        let good_cist = "c".repeat(64);
        let bad_ctrl = "f".repeat(64);

        let expected = BTreeMap::from([
            ("controller".to_string(), good_ctrl.clone()),
            ("tank".to_string(), good_tank.clone()),
            ("cistern".to_string(), good_cist.clone()),
        ]);

        let make_lines = |ctrl_hash: &str| {
            let mut lines = vec![
                format!(r#"@L {{"t":750,"ev":"fw","node":"controller","sha256":"{ctrl_hash}"}}"#),
                format!(r#"@L {{"t":760,"ev":"fw","node":"tank","sha256":"{good_tank}"}}"#),
                format!(r#"@L {{"t":770,"ev":"fw","node":"cistern","sha256":"{good_cist}"}}"#),
            ];
            lines.extend(startup_lines());
            lines.extend([
                r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"STATE","seq":2,"val":1,"act":"fwd"}"#.into(),
                r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":3,"val":1,"act":"fwd"}"#.into(),
                r#"@L {"t":1200,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":4,"val":1,"act":"fwd"}"#.into(),
                r#"@L {"t":1300,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":5,"val":1,"act":"fwd"}"#.into(),
                r#"@L {"t":1400,"ev":"plant","tank":450,"cistern":950,"pump":true}"#.into(),
            ]);
            lines
        };

        let dir = tempdir().unwrap();
        let nodes = vec!["controller".into(), "tank".into(), "cistern".into()];
        let host = HostExpectation {
            counterexample: true,
            divergence: None,
        };
        let stop = AtomicBool::new(false);

        // 1. All matching with require_firmware_match=true -> passes and records verified hashes.
        let mut opts_ok = fast_opts();
        opts_ok.expected_firmware = expected.clone();
        opts_ok.require_firmware_match = true;
        let mut link_ok = FakeLink::new(make_lines(&good_ctrl));
        let summary = run_with_link(
            &mut link_ok,
            &demo_script(),
            demo_modes(),
            &nodes,
            &host,
            &dir.path().join("ok.log"),
            opts_ok,
            &stop,
        )
        .unwrap();
        assert_eq!(summary.verified_firmware, expected);

        // 2. Mismatched controller hash -> immediate NoVerdict naming both hashes.
        let mut opts_mismatch = fast_opts();
        opts_mismatch.expected_firmware = expected.clone();
        let mut link_bad = FakeLink::new(make_lines(&bad_ctrl));
        let err = run_with_link(
            &mut link_bad,
            &demo_script(),
            demo_modes(),
            &nodes,
            &host,
            &dir.path().join("bad.log"),
            opts_mismatch,
            &stop,
        )
        .unwrap_err();
        assert_eq!(exit::code(&err), exit::Code::NoVerdict);
        assert!(err.to_string().contains(&bad_ctrl), "{err}");
        assert!(err.to_string().contains(&good_ctrl), "{err}");

        // 3. Missing ev:"fw" with require_firmware_match=true -> NoVerdict.
        let mut opts_req = fast_opts();
        opts_req.expected_firmware = expected;
        opts_req.require_firmware_match = true;
        let mut lines_no_fw = startup_lines();
        lines_no_fw.extend([
            r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"STATE","seq":2,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1100,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":3,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1200,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":4,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1300,"ev":"msg","src":"controller","dst":"bench","type":"PUMP_CMD","seq":5,"val":1,"act":"fwd"}"#.into(),
            r#"@L {"t":1400,"ev":"plant","tank":450,"cistern":950,"pump":true}"#.into(),
        ]);
        let mut link_no_fw = FakeLink::new(lines_no_fw);
        let err_missing = run_with_link(
            &mut link_no_fw,
            &demo_script(),
            demo_modes(),
            &nodes,
            &host,
            &dir.path().join("missing.log"),
            opts_req,
            &stop,
        )
        .unwrap_err();
        assert_eq!(exit::code(&err_missing), exit::Code::NoVerdict);
        assert!(
            err_missing.to_string().contains("did not report"),
            "{err_missing}"
        );
    }

    #[test]
    fn load_expected_firmware_hashes_reads_app_sha256_and_skips_missing() {
        let dir = tempdir().unwrap();
        let ctrl_dir = dir.path().join("out/controller");
        fs::create_dir_all(&ctrl_dir).unwrap();
        let sha = "A".repeat(64);
        fs::write(
            ctrl_dir.join("manifest.json"),
            serde_json::json!({
                "images": [
                    { "role": "bootloader", "sha256": "0".repeat(64) },
                    { "role": "app", "sha256": sha }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let loaded = load_expected_firmware_hashes(
            dir.path(),
            &["controller".to_string(), "tank".to_string()],
        )
        .unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded.get("controller").map(String::as_str),
            Some("a".repeat(64).as_str())
        );
    }
}
