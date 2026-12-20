//! Claude Code logs: `<config>/projects/<cwd>/<session>.jsonl` and the subagent logs under `<session>/`.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Request, Session, Tokens, Trace, find_trace, session_ref, trim_ts};

/// Logs of one main session: the main file and its subagent files.
pub struct Candidate {
    pub main: PathBuf,
    pub subs: Vec<PathBuf>,
}

/// The log folder of the project that was opened in `cwd`.
pub fn project_dir(cwd: &Path) -> Result<PathBuf> {
    let root = match env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".claude"),
    };
    let tries = [Some(cwd.to_path_buf()), cwd.canonicalize().ok()];
    for dir in tries.iter().flatten() {
        let found = root.join("projects").join(mangle(dir));
        if found.is_dir() {
            return Ok(found);
        }
    }
    bail!(
        "no Claude Code logs for {} under {} (pass --project <dir> or --session <file>)",
        cwd.display(),
        root.join("projects").display()
    )
}

/// Claude Code names the folder after the path with every other character turned into `-`.
fn mangle(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Every main session of a project, newest first.
pub fn candidates(project: &Path) -> Result<Vec<Candidate>> {
    let mut mains: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in
        fs::read_dir(project).with_context(|| format!("cannot read {}", project.display()))?
    {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "jsonl") {
            let modified = path
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            mains.push((modified, path));
        }
    }
    mains.sort_by(|a, b| b.cmp(a));
    Ok(mains.into_iter().map(|(_, main)| candidate(main)).collect())
}

/// A main session file given by path, or by session id inside `project`.
pub fn candidate_of(arg: &str, project: Option<&Path>) -> Result<Candidate> {
    let path = PathBuf::from(arg);
    if path.is_file() {
        return Ok(candidate(path));
    }
    let named = project.map(|p| p.join(format!("{arg}.jsonl")));
    match named {
        Some(p) if p.is_file() => Ok(candidate(p)),
        _ => bail!("session {arg} not found"),
    }
}

fn candidate(main: PathBuf) -> Candidate {
    let mut subs = Vec::new();
    collect_jsonl(&main.with_extension(""), &mut subs);
    subs.sort();
    Candidate { main, subs }
}

fn collect_jsonl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else { return };
    for path in read.flatten().map(|e| e.path()) {
        if path.is_dir() {
            collect_jsonl(&path, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
}

/// The trace tag in the first user message of a subagent log: its brief.
pub fn trace_of(path: &Path) -> Option<Trace> {
    let file = File::open(path).ok()?;
    for line in BufReader::new(file).lines().take(40) {
        let value: Value = serde_json::from_str(&line.ok()?).ok()?;
        if value["type"] == "user" {
            return find_trace(&message_text(&value["message"]["content"]));
        }
    }
    None
}

fn message_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Reads one log file. `seen` holds the request keys of files read before, so a request
/// that two logs repeat (a resumed or forked session) counts once.
pub fn load(
    path: &Path,
    trace: Option<Trace>,
    lead: bool,
    seen: &mut HashSet<String>,
) -> Result<Session> {
    let file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut requests: Vec<(String, Request)> = Vec::new();
    let (mut session_id, mut agent_id) = (None, None);
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { continue };
        if session_id.is_none() && line.contains("\"sessionId\"") {
            let v: Value = serde_json::from_str(&line).unwrap_or_default();
            session_id = v["sessionId"].as_str().map(str::to_string);
            agent_id = v["agentId"].as_str().map(str::to_string);
        }
        if !line.contains("\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some((key, request)) = request_of(&v, &format!("{stem}:{}", requests.len())) else {
            continue;
        };
        match by_key.get(&key) {
            Some(&at)
                if (
                    requests[at].1.tokens.output,
                    requests[at].1.tokens.reasoning,
                ) >= (request.tokens.output, request.tokens.reasoning) => {}
            Some(&at) => requests[at].1 = request,
            None => {
                by_key.insert(key.clone(), requests.len());
                requests.push((key, request));
            }
        }
    }
    let requests = requests
        .into_iter()
        .filter(|(key, _)| seen.insert(key.clone()))
        .map(|(_, r)| r)
        .collect();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let agent = agent_id.or_else(|| (!lead).then(|| stem.clone()));
    Ok(Session {
        session_ref: session_ref(session_id.as_deref().unwrap_or(&stem)),
        agent_ref: agent.as_deref().map(session_ref),
        trace,
        lead,
        requests,
    })
}

/// The dedup key and the usage of one `assistant` log line.
fn request_of(v: &Value, fallback: &str) -> Option<(String, Request)> {
    if v["type"] != "assistant" {
        return None;
    }
    let message = &v["message"];
    let model = message["model"].as_str().filter(|m| !m.starts_with('<'))?;
    let usage = &message["usage"];
    let tokens = tokens_of(usage);
    if tokens.is_empty() {
        return None;
    }
    let key = v["requestId"]
        .as_str()
        .or_else(|| message["id"].as_str())
        .map_or_else(|| fallback.to_string(), str::to_string);
    let ts = v["timestamp"].as_str().map(trim_ts).unwrap_or_default();
    Some((
        key,
        Request {
            ts,
            model: model.to_string(),
            tokens,
        },
    ))
}

fn tokens_of(usage: &Value) -> Tokens {
    if let Some(iters) = usage["iterations"].as_array()
        && iters.iter().any(|it| it["type"] == "compaction")
    {
        let mut total = Tokens::default();
        for it in iters {
            total.add(&single_tokens_of(it));
        }
        if total.reasoning == 0 {
            total.reasoning = reasoning_of(usage).min(total.output);
        }
        return total;
    }
    single_tokens_of(usage)
}

fn reasoning_of(u: &Value) -> u64 {
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    let details = &u["output_tokens_details"];
    n(&details["thinking_tokens"]).max(n(&details["reasoning_tokens"]))
}

fn single_tokens_of(u: &Value) -> Tokens {
    let n = |x: &Value| x.as_u64().unwrap_or(0);
    let output = n(&u["output_tokens"]);
    let reasoning = reasoning_of(u).min(output);
    let write = n(&u["cache_creation_input_tokens"]);
    let write_1h = n(&u["cache_creation"]["ephemeral_1h_input_tokens"]).min(write);
    Tokens {
        input: n(&u["input_tokens"]),
        output,
        reasoning,
        cache_read: n(&u["cache_read_input_tokens"]),
        cache_write_5m: write - write_1h,
        cache_write_1h: write_1h,
    }
}
