//! Price table for `slop usage`: API list prices per model, embedded and versioned.

use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

use super::Tokens;

const BUILTIN: &str = include_str!("pricing.json");

#[derive(Deserialize, Clone, Copy)]
struct Tier {
    input: f64,
    cache_write_5m: f64,
    cache_write_1h: f64,
    cache_read: f64,
    output: f64,
}

#[derive(Deserialize)]
struct LongPrompt {
    above_tokens: u64,
    #[serde(flatten)]
    tier: Tier,
}

#[derive(Deserialize)]
struct Entry {
    ids: Vec<String>,
    #[serde(flatten)]
    tier: Tier,
    long_prompt: Option<LongPrompt>,
}

#[derive(Deserialize)]
struct Table {
    version: String,
    models: Vec<Entry>,
}

pub struct Pricing {
    pub version: String,
    tables: Vec<Table>,
}

impl Pricing {
    /// The embedded table, with the entries of `over` (when given) taking precedence.
    pub fn load(over: Option<&Path>) -> Result<Self> {
        let mut tables: Vec<Table> = Vec::new();
        if let Some(path) = over {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("cannot read {}", path.display()))?;
            tables.push(
                serde_json::from_str(&text)
                    .with_context(|| format!("invalid price table {}", path.display()))?,
            );
        }
        tables.push(serde_json::from_str(BUILTIN).context("invalid built-in price table")?);
        let version = tables[0].version.clone();
        Ok(Self { version, tables })
    }

    /// Estimated USD for one request. `None` when the model has no price.
    pub fn cost(&self, model: &str, t: &Tokens) -> Option<f64> {
        let id = normalize(model);
        let find = |needle: &str| {
            self.tables
                .iter()
                .flat_map(|table| &table.models)
                .find(|e| e.ids.iter().any(|x| x == needle))
        };
        let entry = find(&id).or_else(|| strip_effort(&id).and_then(find))?;
        let prompt = t.input + t.cache_read + t.cache_write_5m + t.cache_write_1h;
        let tier = match &entry.long_prompt {
            Some(long) if prompt > long.above_tokens => long.tier,
            _ => entry.tier,
        };
        let per_million = t.input as f64 * tier.input
            + t.cache_write_5m as f64 * tier.cache_write_5m
            + t.cache_write_1h as f64 * tier.cache_write_1h
            + t.cache_read as f64 * tier.cache_read
            + t.output as f64 * tier.output;
        Some(per_million / 1e6)
    }
}

/// `claude-opus-4-5-20251101`, `claude-opus-4-5@20251101` and `claude-opus-4-5[1m]` all price as
/// `claude-opus-4-5`.
fn normalize(model: &str) -> String {
    let id = model.to_ascii_lowercase();
    let id = id.split(['@', '[']).next().unwrap_or_default();
    match id.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) => {
            head.to_string()
        }
        _ => id.to_string(),
    }
}

/// Effort-suffixed Gemini ids such as `gemini-4-neon-medium` fall back to `gemini-4-neon`
/// only when the full id has no direct entry.
fn strip_effort(id: &str) -> Option<&str> {
    if !id.starts_with("gemini-") {
        return None;
    }
    match id.rsplit_once('-') {
        Some((head, "minimal" | "low" | "medium" | "high" | "xhigh")) => Some(head),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(input: u64, output: u64, read: u64, w5: u64, w1: u64) -> Tokens {
        Tokens {
            input,
            output,
            reasoning: 0,
            cache_read: read,
            cache_write_5m: w5,
            cache_write_1h: w1,
        }
    }

    #[test]
    fn prices_each_token_kind_apart() {
        let p = Pricing::load(None).unwrap();
        let mut t = tokens(1_000_000, 1_000_000, 1_000_000, 1_000_000, 1_000_000);
        // Reasoning tokens are a subset of output and must not be billed twice.
        t.reasoning = 400_000;
        let cost = p.cost("claude-opus-5-5", &t).unwrap();
        assert!((cost - (4.0 + 20.0 + 0.2 + 5.0 + 8.0)).abs() < 1e-9);
    }

    #[test]
    fn dated_and_suffixed_ids_match() {
        let p = Pricing::load(None).unwrap();
        let t = tokens(1_000_000, 0, 0, 0, 0);
        for id in [
            "claude-sonnet-4-5-20250929",
            "claude-sonnet-4-5[1m]",
            "claude-sonnet-4-5@20250929",
        ] {
            assert_eq!(p.cost(id, &t), Some(3.0), "{id}");
        }
    }

    #[test]
    fn unknown_model_has_no_price() {
        let p = Pricing::load(None).unwrap();
        assert_eq!(
            p.cost("gemini-unknown-worker", &tokens(1, 1, 0, 0, 0)),
            None
        );
        assert_eq!(p.cost("gemini-4-neon-9", &tokens(1, 1, 0, 0, 0)), None);
        assert_eq!(p.cost("gemini-unknown-high", &tokens(1, 1, 0, 0, 0)), None);
        assert_eq!(p.cost("claude-opus-5-5-high", &tokens(1, 1, 0, 0, 0)), None);
        assert_eq!(p.cost("claude-opus-5-9", &tokens(1, 1, 0, 0, 0)), None);
    }

    #[test]
    fn haiku_long_prompt_tier_counts_cache_tokens() {
        let p = Pricing::load(None).unwrap();
        let short = p
            .cost("claude-haiku-5-5", &tokens(100_000, 0, 0, 0, 0))
            .unwrap();
        let long = p
            .cost("claude-haiku-5-5", &tokens(0, 0, 100_001, 0, 0))
            .unwrap();
        assert!((short - 0.01).abs() < 1e-9);
        assert!((long - 100_001.0 * 0.05 / 1e6).abs() < 1e-9);
    }

    #[test]
    fn gemini_ids_are_priced_and_have_a_long_prompt_tier() {
        let p = Pricing::load(None).unwrap();
        let t = tokens(1_000_000, 1_000_000, 1_000_000, 0, 0);
        let neon = p.cost("gemini-4-neon", &t).unwrap();
        assert!((neon - (3.0 + 15.0 + 0.15)).abs() < 1e-9);
        for id in [
            "gemini-4-neon-low",
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
            "gemini-4-neon-xhigh",
            "gemini-pro-orchestrator-neon",
        ] {
            assert_eq!(p.cost(id, &t), Some(neon), "{id}");
        }
        let carbon = p.cost("gemini-4-carbon", &t).unwrap();
        assert_eq!(p.cost("gemini-4-carbon-high", &t), Some(carbon));
        assert_eq!(p.cost("gemini-4-argon", &t), Some(carbon));
        let hydrogen = p.cost("gemini-4-hydrogen", &t).unwrap();
        assert_eq!(p.cost("gemini-flash-worker-agy", &t), Some(hydrogen));
        let short = p.cost("gemini-3.1-pro-preview", &tokens(200_000, 0, 0, 0, 0));
        let long = p.cost("gemini-3.1-pro-preview", &tokens(200_001, 0, 0, 0, 0));
        assert!((short.unwrap() - 0.4).abs() < 1e-9);
        assert!((long.unwrap() - 200_001.0 * 4.0 / 1e6).abs() < 1e-9);
    }

    #[test]
    fn override_wins_over_built_in() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.json");
        std::fs::write(
            &file,
            r#"{"version":"x","models":[{"ids":["claude-opus-5-5"],"input":1,"cache_write_5m":1,"cache_write_1h":1,"cache_read":1,"output":1}]}"#,
        )
        .unwrap();
        let p = Pricing::load(Some(&file)).unwrap();
        assert_eq!(p.version, "x");
        assert_eq!(
            p.cost("claude-opus-5-5", &tokens(1_000_000, 0, 0, 0, 0)),
            Some(1.0)
        );
    }

    #[test]
    fn effort_suffix_fallback_does_not_mangle_exact_entries() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("p.json");
        std::fs::write(
            &file,
            r#"{"version":"x","models":[
                {"ids":["custom-model-high"],"input":7,"cache_write_5m":7,"cache_write_1h":7,"cache_read":1,"output":14},
                {"ids":["gemini-4-neon-high"],"input":9,"cache_write_5m":9,"cache_write_1h":9,"cache_read":1,"output":18}
            ]}"#,
        )
        .unwrap();
        let p = Pricing::load(Some(&file)).unwrap();
        let t = tokens(1_000_000, 0, 0, 0, 0);
        assert_eq!(p.cost("custom-model-high", &t), Some(7.0));
        assert_eq!(p.cost("gemini-4-neon-high", &t), Some(9.0));
        assert_eq!(p.cost("gemini-4-neon-medium", &t), Some(3.0));
    }
}
