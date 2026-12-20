//! Antigravity logs: `<brain>/<conversation>/.system_generated/logs/transcript.jsonl`.

use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::{Request, Session, Tokens, find_trace, session_ref, trim_ts};

const TRANSCRIPT: &str = ".system_generated/logs/transcript.jsonl";

/// The newest conversation of the user.
pub fn newest() -> Result<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
    let brain = home.join(".gemini/antigravity-cli/brain");
    let newest = fs::read_dir(&brain)
        .with_context(|| format!("no Antigravity logs under {}", brain.display()))?
        .flatten()
        .map(|e| e.path().join(TRANSCRIPT))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .max();
    match newest {
        Some((_, path)) => Ok(path),
        None => bail!(
            "no transcript under {} (pass --session <file>)",
            brain.display()
        ),
    }
}

/// A transcript file, or a conversation folder that holds one.
pub fn resolve(arg: &str) -> Result<PathBuf> {
    let path = PathBuf::from(arg);
    let inner = path.join(TRANSCRIPT);
    if inner.is_file() {
        Ok(inner)
    } else if path.is_file() {
        Ok(path)
    } else {
        bail!("transcript {arg} not found")
    }
}

/// One conversation is one run. The model calls are the entries that carry token counts.
pub fn load(path: &Path) -> Result<Session> {
    let file = File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let (mut trace, mut model) = (None, String::new());
    let mut requests = Vec::new();
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if trace.is_none() && v["type"] == "USER_INPUT" {
            trace = v["content"].as_str().and_then(find_trace);
        }
        if let Some(m) = v["model"].as_str() {
            model = m.to_string();
        }
        let n = |k: &str| match &v[k] {
            Value::String(s) => s.parse().unwrap_or(0),
            other => other.as_u64().unwrap_or(0),
        };
        // Antigravity counts only uncached input in `input_tokens`; cache writes and thought
        // tokens are optional and default to 0 when absent.
        let output = n("output_tokens");
        let reasoning = n("thought_tokens")
            .max(n("thinking_tokens"))
            .max(n("reasoning_tokens"))
            .min(output);
        let tokens = Tokens {
            input: n("input_tokens"),
            output,
            reasoning,
            cache_read: n("cache_read_tokens"),
            cache_write_5m: n("cache_write_tokens"),
            cache_write_1h: 0,
        };
        if !tokens.is_empty() && !model.is_empty() {
            let ts = v["created_at"].as_str().map(trim_ts).unwrap_or_default();
            requests.push(Request {
                ts,
                model: model.clone(),
                tokens,
            });
        }
    }
    let conversation = path
        .ancestors()
        .nth(3)
        .and_then(|p| p.file_name())
        .map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
    Ok(Session {
        session_ref: session_ref(&conversation),
        agent_ref: None,
        trace,
        lead: true,
        requests,
    })
}
