//! Run ledger: every `slop` command appends one JSON line when it ends. Agents and the
//! observability dashboard read the lines.
//!
//! On by default. Lines go to `<root>/v1/dt=YYYY-MM-DD/<run_id>.jsonl`, a layout that
//! uploads as is to S3 or R2 (`aws s3 sync <root> s3://bucket/prefix/`): Hive-style
//! date partitions, one object per run, and a separate object per ad-hoc command, so
//! two machines never write the same key.
//!
//! The ledger never changes a command's result: a write error prints a warning on stderr.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use clap::CommandFactory;
use clap::parser::ValueSource;
use serde_json::{Map, Value, json};

/// A file to append to instead of the default layout, or `off` to write nothing.
pub const LEDGER_VAR: &str = "SLOP_RUN_LEDGER";
/// Root of the default layout. Default: the user data dir, see [`default_root`].
pub const DIR_VAR: &str = "SLOP_RUN_DIR";
/// Groups the steps of one agent run into one file. Default: a new id per command.
pub const RUN_ID_VAR: &str = "SLOP_RUN_ID";
/// Optional `owner/repo` of an audit target.
pub const TARGET_VAR: &str = "SLOP_TARGET";

/// Fields of the last `--json` envelope this process printed.
static LAST_VERDICT: Mutex<Option<Map<String, Value>>> = Mutex::new(None);

/// The mode a command resolved from its config when no mode flag picked it, see [`note_mode`].
static RESOLVED_MODE: Mutex<Option<&'static str>> = Mutex::new(None);

/// Called by a command that picks its mode from config when no flag is given (`prove`
/// reads `[prove] proofs`), so the ledger records the job that ran, not only the flags typed.
/// `mode` is the name of the flag that selects the same mode, without dashes.
pub fn note_mode(mode: &'static str) {
    if let Ok(mut m) = RESOLVED_MODE.lock() {
        *m = Some(mode);
    }
}

/// Called by `JsonVerdict::print`, so the ledger line carries the same verdict.
pub fn note_verdict(envelope: &Value) {
    if let (Some(obj), Ok(mut last)) = (envelope.as_object(), LAST_VERDICT.lock()) {
        *last = Some(obj.clone());
    }
}

/// One command, from start to exit.
pub struct Step {
    started: SystemTime,
    clock: Instant,
}

impl Step {
    pub fn start() -> Self {
        Self {
            started: SystemTime::now(),
            clock: Instant::now(),
        }
    }

    /// Appends the line, unless `SLOP_RUN_LEDGER=off` or no data dir is known.
    pub fn finish(self, exit_code: u8) {
        let var = |k: &str| env::var(k).ok().filter(|v| !v.trim().is_empty());
        let run_id = var(RUN_ID_VAR).unwrap_or_else(|| adhoc_run_id(self.started));
        let Some(path) = destination(var, self.started, &run_id) else {
            return;
        };
        let verdict = LAST_VERDICT.lock().ok().and_then(|mut v| v.take());
        let mode = RESOLVED_MODE.lock().ok().and_then(|mut m| m.take());
        let line = step_line(
            &with_mode(command_path(env::args_os().collect()), mode),
            exit_code,
            verdict.as_ref(),
            self.started,
            self.clock.elapsed().as_millis(),
            &run_id,
            var(TARGET_VAR).as_deref(),
        );
        let written = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| OpenOptions::new().create(true).append(true).open(&path))
            .and_then(|mut f| writeln!(f, "{line}"));
        if let Err(err) = written {
            eprintln!(
                "warning: cannot append to the run ledger {}: {err}",
                path.display()
            );
        }
    }
}

/// Where the line goes. `var` reads a non-empty environment variable.
pub fn destination(
    var: impl Fn(&str) -> Option<String>,
    started: SystemTime,
    run_id: &str,
) -> Option<PathBuf> {
    if let Some(file) = var(LEDGER_VAR) {
        let off = ["off", "0", "false", "no", "none"];
        return if off.contains(&file.trim().to_ascii_lowercase().as_str()) {
            None
        } else {
            Some(PathBuf::from(file))
        };
    }
    let root = var(DIR_VAR)
        .map(PathBuf::from)
        .or_else(|| default_root(&var))?;
    let day = &rfc3339(started)[..10];
    Some(
        root.join("v1")
            .join(format!("dt={day}"))
            .join(format!("{}.jsonl", object_name(run_id))),
    )
}

/// `$XDG_DATA_HOME/slop/runs`, then `%LOCALAPPDATA%\slop\runs` on Windows,
/// then `$HOME/.local/share/slop/runs`.
pub fn default_root(var: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let windows = if cfg!(windows) {
        var("LOCALAPPDATA").map(PathBuf::from)
    } else {
        None
    };
    let base = var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or(windows)
        .or_else(|| var("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))?;
    Some(base.join("slop").join("runs"))
}

/// A run id as a file name and object key: `[A-Za-z0-9._-]` only, at most 100 bytes.
pub fn object_name(run_id: &str) -> String {
    let mut name: String = run_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    name.truncate(100);
    let name = name.trim_start_matches('.');
    if name.is_empty() {
        "run".to_string()
    } else {
        name.to_string()
    }
}

/// `adhoc-<UTC time>-<8 random hex>`: one file per command run outside an agent run.
fn adhoc_run_id(started: SystemTime) -> String {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = started
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        bytes = (nanos ^ std::process::id()).to_be_bytes();
    }
    let stamp: String = rfc3339(started)[..19]
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'T')
        .collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("adhoc-{stamp}Z-{hex}")
}

/// Builds one ledger line. Pure.
pub fn step_line(
    command: &str,
    exit_code: u8,
    verdict: Option<&Map<String, Value>>,
    started: SystemTime,
    duration_ms: u128,
    run_id: &str,
    target: Option<&str>,
) -> String {
    let field = |k: &str| {
        verdict
            .and_then(|v| v.get(k))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let mut line = json!({
        "type": "step",
        "v": 1,
        "command": command,
        "exit_code": exit_code,
        "outcome": outcome(exit_code),
        "verdict": field("verdict"),
        "started_at": rfc3339(started),
        "duration_ms": duration_ms as u64,
        "slop_version": env!("CARGO_PKG_VERSION"),
        "run_id": run_id,
    });
    let obj = line.as_object_mut().expect("json! object");
    for key in ["spec", "invariant", "node"] {
        let value = field(key);
        if !value.is_null() {
            obj.insert(key.to_string(), value);
        }
    }
    if let Some(target) = target {
        obj.insert("target".to_string(), Value::String(target.to_string()));
    }
    serde_json::to_string(&line).expect("ledger line serialization cannot fail")
}

/// Same names as the exit code table in AGENTS.md.
pub fn outcome(exit_code: u8) -> &'static str {
    match exit_code {
        0 => "ok",
        1 => "fail",
        2 => "usage",
        3 => "no_verdict",
        _ => "child_error",
    }
}

/// Flags that change what a command does, not only how it prints. The ledger records
/// their names when given, never their values.
const MODE_FLAGS: &[(&str, &[&str])] = &[
    ("check", &["exhaustive"]),
    ("gen", &["check"]),
    ("prove", &["proofs", "inductive", "synthesize"]),
    ("trace", &["itf"]),
];

/// Subcommand path and the mode flags given, from the real argument list, for example
/// `replay host`, `check` or `gen --check`.
fn command_path(args: Vec<std::ffi::OsString>) -> String {
    let Ok(matches) = crate::Cli::command().try_get_matches_from(args) else {
        return "unknown".to_string();
    };
    let mut names = Vec::new();
    let mut current = &matches;
    while let Some((name, sub)) = current.subcommand() {
        names.push(name.to_string());
        current = sub;
    }
    if names.is_empty() {
        return "slop".to_string();
    }
    let path = names.join(" ");
    let modes = MODE_FLAGS
        .iter()
        .find(|(p, _)| *p == path)
        .map_or(&[][..], |(_, flags)| *flags);
    for flag in modes {
        if current.value_source(flag) == Some(ValueSource::CommandLine) {
            names.push(format!("--{flag}"));
        }
    }
    names.join(" ")
}

/// Adds `--<mode>` to `path` unless the flag was already typed.
fn with_mode(path: String, mode: Option<&str>) -> String {
    match mode {
        Some(m) if !path.split(' ').any(|w| w.strip_prefix("--") == Some(m)) => {
            format!("{path} --{m}")
        }
        _ => path,
    }
}

/// UTC time as `YYYY-MM-DDTHH:MM:SS.mmmZ`, without a date crate.
pub fn rfc3339(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, day) = civil_from_days(days as i64);
    format!(
        "{y:04}-{m:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        d.subsec_millis()
    )
}

/// Howard Hinnant's days-to-civil algorithm (proleptic Gregorian calendar).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::Duration;

    const T: u64 = 1_797_320_831_250; // 2026-12-15T07:47:11.250Z

    fn at(ms: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn formats_utc_times() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(at(T)), "2026-12-15T07:47:11.250Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400); // 2000-02-29
        assert_eq!(rfc3339(leap), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn line_carries_the_json_verdict() {
        let mut verdict = Map::new();
        verdict.insert("verdict".into(), json!("violated"));
        verdict.insert("spec".into(), json!("quint/x/system_v1.qnt"));
        verdict.insert("invariant".into(), json!("safe"));
        let line = step_line("check", 1, Some(&verdict), UNIX_EPOCH, 42, "r1", None);
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "step");
        assert_eq!(v["command"], "check");
        assert_eq!(v["outcome"], "fail");
        assert_eq!(v["verdict"], "violated");
        assert_eq!(v["invariant"], "safe");
        assert_eq!(v["duration_ms"], 42);
        assert_eq!(v["run_id"], "r1");
        assert!(v.get("target").is_none());
        assert!(!line.contains('\n'));
    }

    fn path_of(args: &[&str]) -> String {
        command_path(
            std::iter::once("slop")
                .chain(args.iter().copied())
                .map(Into::into)
                .collect(),
        )
    }

    #[test]
    fn command_keeps_mode_flags_and_drops_values() {
        assert_eq!(path_of(&["gen"]), "gen");
        assert_eq!(path_of(&["gen", "--check", "--json"]), "gen --check");
        assert_eq!(path_of(&["gen", "--node", "pump"]), "gen");
        assert_eq!(path_of(&["check", "--exhaustive"]), "check --exhaustive");
        assert_eq!(path_of(&["check", "--verify", "-v"]), "check --exhaustive");
        assert_eq!(path_of(&["--spec", "s.qnt", "check", "--json"]), "check");
        assert_eq!(
            path_of(&["trace", "--itf", "/home/a/t.itf.json"]),
            "trace --itf"
        );
        assert_eq!(path_of(&["trace", "--out", "/home/a/t.itf.json"]), "trace");
        assert_eq!(path_of(&["prove", "--inductive"]), "prove --inductive");
        assert_eq!(path_of(&["prove", "--proofs", "p.lean"]), "prove --proofs");
        assert_eq!(path_of(&["prove", "--synthesize"]), "prove --synthesize");
        assert_eq!(
            path_of(&["replay", "host", "t.json", "--node", "n"]),
            "replay host"
        );
        assert_eq!(path_of(&["report", "sign", "--node", "n"]), "report sign");
        assert_eq!(path_of(&["nope"]), "unknown");
    }

    #[test]
    fn command_records_a_mode_resolved_from_config() {
        // `slop prove` with `[prove] proofs` in slop.toml runs the Lean check.
        assert_eq!(with_mode("prove".into(), Some("proofs")), "prove --proofs");
        assert_eq!(
            with_mode("prove".into(), Some("inductive")),
            "prove --inductive"
        );
        // A typed flag is not repeated.
        assert_eq!(
            with_mode("prove --inductive".into(), Some("inductive")),
            "prove --inductive"
        );
        assert_eq!(with_mode("gen".into(), None), "gen");
    }

    #[test]
    fn mode_flags_exist() {
        let cli = crate::Cli::command();
        for (path, flags) in MODE_FLAGS {
            let sub = cli.find_subcommand(path).expect(path);
            for flag in *flags {
                assert!(
                    sub.get_arguments()
                        .any(|a| a.get_id() == *flag && a.get_long() == Some(*flag)),
                    "{path} --{flag}"
                );
            }
        }
    }

    #[test]
    fn outcomes_follow_the_exit_code_table() {
        assert_eq!(outcome(0), "ok");
        assert_eq!(outcome(3), "no_verdict");
        assert_eq!(outcome(127), "child_error");
    }

    #[test]
    fn default_layout_is_date_partitioned_per_run() {
        let env = env_of(&[(DIR_VAR, "/runs")]);
        let path = destination(env, at(T), "cc-1").unwrap();
        assert_eq!(path, Path::new("/runs/v1/dt=2026-12-15/cc-1.jsonl"));
    }

    #[test]
    fn explicit_file_wins_and_off_disables() {
        let file = env_of(&[(LEDGER_VAR, "/tmp/run.jsonl"), (DIR_VAR, "/runs")]);
        assert_eq!(
            destination(file, at(T), "x").unwrap(),
            Path::new("/tmp/run.jsonl")
        );
        for off in ["off", "OFF", "0", "false", "none"] {
            let env = env_of(&[(LEDGER_VAR, off), (DIR_VAR, "/runs")]);
            assert_eq!(destination(env, at(T), "x"), None, "{off}");
        }
    }

    #[test]
    fn default_root_uses_the_user_data_dir() {
        let xdg = env_of(&[("XDG_DATA_HOME", "/data"), ("HOME", "/home/a")]);
        assert_eq!(default_root(&xdg).unwrap(), Path::new("/data/slop/runs"));
        if !cfg!(windows) {
            let home = env_of(&[("HOME", "/home/a")]);
            assert_eq!(
                default_root(&home).unwrap(),
                Path::new("/home/a/.local/share/slop/runs")
            );
        }
        assert_eq!(default_root(&env_of(&[])), None);
        assert_eq!(destination(env_of(&[]), at(T), "x"), None);
    }

    #[test]
    fn run_ids_become_safe_object_names() {
        assert_eq!(object_name("cc-1"), "cc-1");
        assert_eq!(
            object_name("bdring/FluidNC round 2"),
            "bdring_FluidNC_round_2"
        );
        assert_eq!(object_name("../etc"), "_etc");
        assert_eq!(object_name(""), "run");
        assert_eq!(object_name(&"a".repeat(300)).len(), 100);
    }

    #[test]
    fn adhoc_ids_are_unique_and_safe() {
        let a = adhoc_run_id(at(T));
        let b = adhoc_run_id(at(T));
        assert!(a.starts_with("adhoc-20261215T074711Z-"), "{a}");
        assert_eq!(object_name(&a), a);
        assert_ne!(a, b);
    }
}
