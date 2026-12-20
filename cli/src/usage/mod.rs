//! `slop usage`: tokens and estimated cost of agent sessions, per role, audit and audit round.
//!
//! Reads the logs of the agent (Claude Code or Antigravity). A subagent brief that starts a line
//! with `SLOP-AUDIT-TRACE: <round> | <target> | <role>` ties that subagent to an audit.

mod antigravity;
mod claude;
mod pricing;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::json_out::JsonVerdict;
use crate::ledger;
use pricing::Pricing;

const TRACE_PREFIX: &str = "SLOP-AUDIT-TRACE:";
const NOTE: &str = "Estimate at API list prices. Subscription plans bill differently.";

#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub enum Harness {
    ClaudeCode,
    Antigravity,
}

impl Harness {
    fn name(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::Antigravity => "antigravity",
        }
    }

    fn provider(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "anthropic",
            Harness::Antigravity => "google",
        }
    }
}

#[derive(Args)]
pub struct UsageArgs {
    /// Agent that wrote the logs
    #[arg(long, value_enum, default_value = "claude-code")]
    harness: Harness,
    /// Session log file or id to read, repeatable [default: the newest session]
    #[arg(long, value_name = "FILE|ID")]
    session: Vec<String>,
    /// Folder whose Claude Code logs to read [default: the current folder]
    #[arg(long, value_name = "DIR")]
    project: Option<PathBuf>,
    /// Keep the subagents tagged with this round, and the lead while they ran
    #[arg(long, value_name = "ID")]
    round: Option<String>,
    /// Keep only the subagents tagged with this target. This drops the lead
    #[arg(long, value_name = "OWNER/REPO")]
    target: Option<String>,
    /// Keep requests at or after this UTC time, such as 2026-12-19T08:00:00Z
    #[arg(long, value_name = "TIME")]
    since: Option<String>,
    /// Keep requests at or before this UTC time
    #[arg(long, value_name = "TIME")]
    until: Option<String>,
    /// Verdict of the audit, written to the report
    #[arg(long, value_name = "VERDICT")]
    verdict: Option<String>,
    /// Price table that takes precedence over the built-in one
    #[arg(long, value_name = "FILE")]
    pricing: Option<PathBuf>,
    /// Write the report to this file
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Sum usage reports into one round report instead of reading logs
    #[arg(
        long,
        num_args = 1..,
        value_name = "FILE",
        conflicts_with_all = ["session", "project", "round", "target", "since", "until", "verdict"]
    )]
    rollup: Vec<PathBuf>,
    /// Print the report as one JSON object on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
}

impl Tokens {
    fn is_empty(&self) -> bool {
        *self == Tokens::default()
    }

    fn add(&mut self, o: &Tokens) {
        self.input += o.input;
        self.output += o.output;
        self.reasoning += o.reasoning;
        self.cache_read += o.cache_read;
        self.cache_write_5m += o.cache_write_5m;
        self.cache_write_1h += o.cache_write_1h;
    }

    fn cache_write(&self) -> u64 {
        self.cache_write_5m + self.cache_write_1h
    }

    fn to_json(self) -> Value {
        json!({
            "input": self.input,
            "output": self.output,
            "reasoning": self.reasoning,
            "cache_read": self.cache_read,
            "cache_write": self.cache_write(),
            "cache_write_1h": self.cache_write_1h,
        })
    }

    fn from_json(v: &Value) -> Self {
        let n = |k: &str| v[k].as_u64().unwrap_or(0);
        let output = n("output");
        let write_1h = n("cache_write_1h").min(n("cache_write"));
        Self {
            input: n("input"),
            output,
            reasoning: n("reasoning").min(output),
            cache_read: n("cache_read"),
            cache_write_5m: n("cache_write") - write_1h,
            cache_write_1h: write_1h,
        }
    }
}

pub struct Request {
    pub ts: String,
    pub model: String,
    pub tokens: Tokens,
}

pub struct Trace {
    pub round: String,
    pub target: String,
    pub role: String,
}

/// One log file: the main session of an agent, or one of its subagents.
pub struct Session {
    pub session_ref: String,
    pub agent_ref: Option<String>,
    pub trace: Option<Trace>,
    pub lead: bool,
    pub requests: Vec<Request>,
}

/// One model in one log file.
struct Run {
    harness: String,
    provider: String,
    role: String,
    target: Option<String>,
    model: String,
    session_ref: String,
    agent_ref: Option<String>,
    requests: u64,
    started_at: String,
    ended_at: String,
    tokens: Tokens,
    cost: Option<f64>,
}

impl Run {
    fn key(&self) -> String {
        format!("{}|{:?}|{}", self.session_ref, self.agent_ref, self.model)
    }

    fn to_json(&self) -> Value {
        let mut v = json!({
            "role": self.role,
            "harness": self.harness,
            "provider": self.provider,
            "model": self.model,
            "session_ref": self.session_ref,
            "requests": self.requests,
            "started_at": self.started_at,
            "ended_at": self.ended_at,
            "tokens": self.tokens.to_json(),
            "estimated_cost_usd": self.cost.map(round_usd),
        });
        if let Some(target) = &self.target {
            v["target"] = json!(target);
        }
        if let Some(agent) = &self.agent_ref {
            v["agent_ref"] = json!(agent);
        }
        v
    }

    fn from_json(v: &Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().map(str::to_string);
        Some(Self {
            harness: text("harness").unwrap_or_default(),
            provider: text("provider").unwrap_or_default(),
            role: text("role")?,
            target: text("target"),
            model: text("model")?,
            session_ref: text("session_ref")?,
            agent_ref: text("agent_ref"),
            requests: v["requests"].as_u64().unwrap_or(0),
            started_at: text("started_at").unwrap_or_default(),
            ended_at: text("ended_at").unwrap_or_default(),
            tokens: Tokens::from_json(&v["tokens"]),
            cost: v["estimated_cost_usd"].as_f64(),
        })
    }
}

/// Sum of runs. The cost is a lower bound while `unpriced` is not empty.
#[derive(Default)]
struct Sum {
    runs: u64,
    requests: u64,
    tokens: Tokens,
    cost: f64,
    unpriced: BTreeSet<String>,
}

impl Sum {
    fn add(&mut self, run: &Run) {
        self.runs += 1;
        self.requests += run.requests;
        self.tokens.add(&run.tokens);
        match run.cost {
            Some(c) => self.cost += c,
            None => {
                self.unpriced.insert(run.model.clone());
            }
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "runs": self.runs,
            "requests": self.requests,
            "tokens": self.tokens.to_json(),
            "estimated_cost_usd": round_usd(self.cost),
            "cost_complete": self.unpriced.is_empty(),
            "unpriced_models": self.unpriced,
        })
    }
}

pub fn run(args: &UsageArgs) -> Result<()> {
    let result = build(args).and_then(|doc| {
        if let Some(out) = &args.out {
            write_report(out, &doc)?;
        }
        Ok(doc)
    });
    if args.json {
        match &result {
            Ok(doc) => JsonVerdict::ok("usage", "ok")
                .field("usage", doc.clone())
                .print(),
            Err(err) => JsonVerdict::fail("usage", "error", err).print(),
        }
    }
    let doc = result?;
    if !args.json {
        print_table(&doc);
    }
    Ok(())
}

fn build(args: &UsageArgs) -> Result<Value> {
    let pricing = Pricing::load(args.pricing.as_deref())?;
    if !args.rollup.is_empty() {
        return rollup(&args.rollup, &pricing);
    }
    let sessions = collect(args)?;
    let runs = runs_of(&sessions, args.harness, &pricing);
    if runs.is_empty() {
        bail!("no usage found for this selection");
    }
    Ok(report(args, &runs, &pricing))
}

fn collect(args: &UsageArgs) -> Result<Vec<Session>> {
    let since = args.since.as_deref().map(parse_time).transpose()?;
    let until = args.until.as_deref().map(parse_time).transpose()?;
    let mut sessions = match args.harness {
        Harness::ClaudeCode => collect_claude(args)?,
        Harness::Antigravity => collect_antigravity(args)?,
    };
    if args.round.is_some() {
        clip_lead_to_round(&mut sessions);
    }
    let timed = since.is_some() || until.is_some();
    for s in &mut sessions {
        s.requests.retain(|r| {
            (!timed || r.ts.len() == 20)
                && since.as_ref().is_none_or(|t| r.ts >= *t)
                && until.as_ref().is_none_or(|t| r.ts <= *t)
        });
    }
    sessions.retain(|s| !s.requests.is_empty());
    Ok(sessions)
}

fn wanted(args: &UsageArgs, trace: Option<&Trace>) -> bool {
    match (&args.round, &args.target) {
        (None, None) => true,
        (round, target) => trace.is_some_and(|t| {
            round.as_ref().is_none_or(|r| *r == t.round)
                && target.as_ref().is_none_or(|x| *x == t.target)
        }),
    }
}

fn collect_claude(args: &UsageArgs) -> Result<Vec<Session>> {
    let project = || -> Result<PathBuf> {
        let cwd = match &args.project {
            Some(p) => p.clone(),
            None => std::env::current_dir().context("cannot read the current folder")?,
        };
        claude::project_dir(&cwd)
    };
    let candidates = if args.session.is_empty() {
        let all = claude::candidates(&project()?)?;
        if args.round.is_some() {
            all
        } else {
            all.into_iter().take(1).collect()
        }
    } else {
        let dir = project().ok();
        args.session
            .iter()
            .map(|s| claude::candidate_of(s, dir.as_deref()))
            .collect::<Result<Vec<_>>>()?
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for cand in candidates {
        let subs: Vec<_> = cand
            .subs
            .iter()
            .map(|p| (p, claude::trace_of(p)))
            .filter(|(_, t)| wanted(args, t.as_ref()))
            .collect();
        if args.round.is_some() && subs.is_empty() {
            continue;
        }
        // Subagent logs first: a main log of an older version repeats their requests.
        for (path, trace) in subs {
            out.push(claude::load(path, trace, false, &mut seen)?);
        }
        if args.target.is_none() {
            out.push(claude::load(&cand.main, None, true, &mut seen)?);
        }
    }
    Ok(out)
}

fn collect_antigravity(args: &UsageArgs) -> Result<Vec<Session>> {
    let paths = if args.session.is_empty() {
        vec![antigravity::newest()?]
    } else {
        args.session
            .iter()
            .map(|s| antigravity::resolve(s))
            .collect::<Result<_>>()?
    };
    let mut out = Vec::new();
    for path in paths {
        let session = antigravity::load(&path)?;
        if wanted(args, session.trace.as_ref()) {
            out.push(session);
        }
    }
    Ok(out)
}

/// The lead pays for the whole session. A round keeps the lead requests from the one that
/// launched the first subagent to the last subagent request.
fn clip_lead_to_round(sessions: &mut [Session]) {
    let mut window: BTreeMap<String, (String, String)> = BTreeMap::new();
    for s in sessions.iter().filter(|s| !s.lead) {
        for r in &s.requests {
            let w = window
                .entry(s.session_ref.clone())
                .or_insert((r.ts.clone(), r.ts.clone()));
            if r.ts < w.0 {
                w.0 = r.ts.clone();
            }
            if r.ts > w.1 {
                w.1 = r.ts.clone();
            }
        }
    }
    for s in sessions.iter_mut().filter(|s| s.lead && s.trace.is_none()) {
        let Some((first, last)) = window.get(&s.session_ref) else {
            s.requests.clear();
            continue;
        };
        let launch = s
            .requests
            .iter()
            .map(|r| &r.ts)
            .filter(|t| *t <= first)
            .max()
            .unwrap_or(first)
            .clone();
        s.requests.retain(|r| r.ts >= launch && r.ts <= *last);
    }
}

fn runs_of(sessions: &[Session], harness: Harness, pricing: &Pricing) -> Vec<Run> {
    let mut runs: BTreeMap<(bool, String, String, Option<String>, String), Run> = BTreeMap::new();
    for s in sessions {
        let role = match (&s.trace, s.lead) {
            (Some(t), _) => t.role.clone(),
            (None, true) => "lead".to_string(),
            (None, false) => "other".to_string(),
        };
        let target = s.trace.as_ref().map(|t| t.target.clone());
        for r in &s.requests {
            let key = (
                !s.lead,
                role.clone(),
                s.session_ref.clone(),
                s.agent_ref.clone(),
                r.model.clone(),
            );
            let run = runs.entry(key).or_insert_with(|| Run {
                harness: harness.name().to_string(),
                provider: harness.provider().to_string(),
                role: role.clone(),
                target: target.clone(),
                model: r.model.clone(),
                session_ref: s.session_ref.clone(),
                agent_ref: s.agent_ref.clone(),
                requests: 0,
                started_at: r.ts.clone(),
                ended_at: r.ts.clone(),
                tokens: Tokens::default(),
                cost: Some(0.0),
            });
            run.requests += 1;
            run.tokens.add(&r.tokens);
            if r.ts < run.started_at {
                run.started_at = r.ts.clone();
            }
            if r.ts > run.ended_at {
                run.ended_at = r.ts.clone();
            }
            run.cost = run
                .cost
                .zip(pricing.cost(&r.model, &r.tokens))
                .map(|(a, b)| a + b);
        }
    }
    runs.into_values().collect()
}

fn report(args: &UsageArgs, runs: &[Run], pricing: &Pricing) -> Value {
    let mut total = Sum::default();
    let mut by_role: BTreeMap<&str, Sum> = BTreeMap::new();
    for run in runs {
        total.add(run);
        by_role.entry(&run.role).or_default().add(run);
    }
    let roles: Vec<Value> = by_role
        .iter()
        .map(|(role, sum)| {
            let mut v = sum.to_json();
            v["role"] = json!(role);
            v
        })
        .collect();
    json!({
        "schema_version": 1,
        "tool": "slop usage",
        "slop_version": env!("CARGO_PKG_VERSION"),
        "generated_at": ledger::rfc3339(SystemTime::now()),
        "pricing_version": pricing.version,
        "note": NOTE,
        "harness": args.harness.name(),
        "round_id": args.round,
        "target": args.target,
        "verdict": args.verdict,
        "runs": runs.iter().map(Run::to_json).collect::<Vec<_>>(),
        "by_role": roles,
        "totals": total.to_json(),
    })
}

/// Sums usage reports. A run that two reports hold counts once.
fn rollup(files: &[PathBuf], pricing: &Pricing) -> Result<Value> {
    let mut seen = HashSet::new();
    let mut runs = Vec::new();
    let (mut verdicts, mut versions) = (BTreeMap::new(), BTreeSet::new());
    let mut round: Option<String> = None;
    for file in files {
        let text = std::fs::read_to_string(file)
            .with_context(|| format!("cannot read {}", file.display()))?;
        let doc: Value = serde_json::from_str(&text)
            .with_context(|| format!("{} is not JSON", file.display()))?;
        if doc["schema_version"] != 1 || doc["tool"] != "slop usage" {
            bail!("{} is not a slop usage report", file.display());
        }
        match (&round, doc["round_id"].as_str()) {
            (Some(a), Some(b)) if a != b => bail!("reports of different rounds: {a} and {b}"),
            (None, Some(b)) => round = Some(b.to_string()),
            _ => {}
        }
        versions.extend(doc["pricing_version"].as_str().map(str::to_string));
        if let (Some(t), Some(v)) = (doc["target"].as_str(), doc["verdict"].as_str()) {
            verdicts.insert(t.to_string(), v.to_string());
        }
        for v in doc["runs"].as_array().into_iter().flatten() {
            if let Some(run) = Run::from_json(v)
                && seen.insert(run.key())
            {
                runs.push(run);
            }
        }
    }
    let harnesses: BTreeSet<&str> = runs.iter().map(|r| r.harness.as_str()).collect();
    let mut total = Sum::default();
    let mut audits: BTreeMap<String, Sum> = BTreeMap::new();
    let mut shared = Sum::default();
    for run in &runs {
        total.add(run);
        match &run.target {
            Some(t) => audits.entry(t.clone()).or_default().add(run),
            None => shared.add(run),
        }
    }
    let confirmed = verdicts.values().filter(|v| *v == "CONFIRMED").count();
    let rows: Vec<Value> = audits
        .iter()
        .map(|(target, sum)| {
            let mut v = sum.to_json();
            v["target"] = json!(target);
            v["verdict"] = json!(verdicts.get(target));
            v
        })
        .collect();
    Ok(json!({
        "schema_version": 1,
        "tool": "slop usage",
        "kind": "rollup",
        "slop_version": env!("CARGO_PKG_VERSION"),
        "generated_at": ledger::rfc3339(SystemTime::now()),
        "pricing_version": pricing.version,
        "pricing_versions": versions,
        "note": NOTE,
        "harnesses": harnesses,
        "round_id": round,
        "audits": rows,
        "shared": shared.to_json(),
        "totals": total.to_json(),
        "confirmed": confirmed,
        "cost_per_confirmed_usd": (confirmed > 0).then(|| round_usd(total.cost / confirmed as f64)),
    }))
}

fn write_report(path: &Path, doc: &Value) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(doc)? + "\n";
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

fn print_table(doc: &Value) {
    let head = |first: &str, second: &str| {
        println!(
            "{first:<12} {second:<40} {:>5} {:>11} {:>10} {:>12} {:>11} {:>9}",
            "REQ", "INPUT", "OUTPUT", "CACHE_READ", "CACHE_WRITE", "COST"
        );
    };
    let row = |first: &str, second: &str, v: &Value| {
        let t = &v["tokens"];
        println!(
            "{first:<12} {second:<40} {:>5} {:>11} {:>10} {:>12} {:>11} {:>9}",
            v["requests"].as_u64().unwrap_or(0),
            t["input"].as_u64().unwrap_or(0),
            t["output"].as_u64().unwrap_or(0),
            t["cache_read"].as_u64().unwrap_or(0),
            t["cache_write"].as_u64().unwrap_or(0),
            cost_text(&v["estimated_cost_usd"]),
        );
    };
    if doc["kind"] == "rollup" {
        head("VERDICT", "TARGET");
        for a in doc["audits"].as_array().into_iter().flatten() {
            row(
                a["verdict"].as_str().unwrap_or("-"),
                a["target"].as_str().unwrap_or("-"),
                a,
            );
        }
        row("-", "shared (lead, other)", &doc["shared"]);
        row("TOTAL", "", &doc["totals"]);
        if let Some(c) = doc["cost_per_confirmed_usd"].as_f64() {
            println!(
                "{} CONFIRMED, {} per finding",
                doc["confirmed"],
                cost_text(&json!(c))
            );
        }
    } else {
        head("ROLE", "TARGET MODEL");
        for r in doc["runs"].as_array().into_iter().flatten() {
            let which = format!(
                "{} {}",
                r["target"].as_str().unwrap_or("-"),
                r["model"].as_str().unwrap_or("-")
            );
            row(r["role"].as_str().unwrap_or("-"), &which, r);
        }
        row("TOTAL", "", &doc["totals"]);
    }
    let unpriced = &doc["totals"]["unpriced_models"];
    if unpriced.as_array().is_some_and(|a| !a.is_empty()) {
        println!("No price for {unpriced}: the cost is a lower bound.");
    }
    println!("{}", doc["note"].as_str().unwrap_or(NOTE));
}

fn cost_text(v: &Value) -> String {
    v.as_f64().map_or("n/a".to_string(), |c| format!("${c:.2}"))
}

fn round_usd(c: f64) -> f64 {
    (c * 1e6).round() / 1e6
}

/// UTC time to the second, `YYYY-MM-DDTHH:MM:SSZ`, so that text order is time order.
fn trim_ts(s: &str) -> String {
    match s.get(..19) {
        Some(head) if s.ends_with('Z') => format!("{head}Z"),
        _ => s.to_string(),
    }
}

fn parse_time(s: &str) -> Result<String> {
    let t = trim_ts(s);
    let shape = b"dddd-dd-ddTdd:dd:ddZ";
    let ok = t.len() == shape.len()
        && t.bytes().zip(shape).all(|(c, k)| match k {
            b'd' => c.is_ascii_digit(),
            other => c == *other,
        });
    if !ok {
        bail!("time {s} must look like 2026-12-19T08:00:00Z");
    }
    Ok(t)
}

fn session_ref(id: &str) -> String {
    crate::generate::hex(&Sha256::digest(id.as_bytes())[..6])
}

/// The tag line of a brief: `SLOP-AUDIT-TRACE: <round> | <target> | <role>`.
pub fn find_trace(text: &str) -> Option<Trace> {
    let line = text.lines().find_map(|l| {
        l.trim_start_matches(|c: char| c.is_whitespace() || "*`>-".contains(c))
            .strip_prefix(TRACE_PREFIX)
    })?;
    let mut parts = line
        .trim_end_matches(['`', '*'])
        .split('|')
        .map(|p| p.trim().to_string());
    let (round, target, role) = (parts.next()?, parts.next()?, parts.next()?);
    (!round.is_empty() && !target.is_empty() && !role.is_empty()).then_some(Trace {
        round,
        target,
        role,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_tag_in_a_brief() {
        let t = find_trace("Intro\nSLOP-AUDIT-TRACE: r1 | acme/app | analyst\nmore").unwrap();
        assert_eq!(
            (t.round.as_str(), t.target.as_str(), t.role.as_str()),
            ("r1", "acme/app", "analyst")
        );
        assert!(find_trace("see SLOP-AUDIT-TRACE: r1 | a/b | x").is_none());
        assert!(find_trace("SLOP-AUDIT-TRACE: r1 | a/b").is_none());
    }

    #[test]
    fn tag_survives_markdown_decoration() {
        let t = find_trace("> `SLOP-AUDIT-TRACE: r1 | a/b | refuter`").unwrap();
        assert_eq!(t.role, "refuter");
    }

    #[test]
    fn times_compare_as_text() {
        assert_eq!(trim_ts("2026-12-19T08:00:00.123Z"), "2026-12-19T08:00:00Z");
        assert!(parse_time("2026-12-19").is_err());
        assert!(parse_time("2026-12-19T08:00:00Z").is_ok());
    }

    #[test]
    fn session_ref_hides_the_id() {
        let r = session_ref("0d2a8f62-aaaa");
        assert_eq!(r.len(), 12);
        assert!(!r.contains("0d2a"));
    }
}
