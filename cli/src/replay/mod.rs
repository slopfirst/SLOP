//! `slop replay host <trace> --node <node>`: runs a trace on the generated
//! logic of one node, built for this computer, and names the first step where
//! the logic and the trace differ.
//!
//! The steps:
//! 1. `generate::render` writes the node logic for `--spec` into memory.
//! 2. `harness` compiles it with a small driver in a temporary folder.
//! 3. `binding` derives the node inputs of every trace step from the system
//!    variables. The trace does not store node inputs.
//! 4. The driver runs all inputs at once, open loop: the logic never changes
//!    the trace. Its state and outputs after each trace step are compared with
//!    the trace.
//!
//! Verdict. A trace with `#meta.status` = `violation` is a counterexample.
//! It must name its spec in `#meta.source`. Replay first runs it on the node
//! logic of that spec, which must follow every step. If it does not, the
//! generator or `binding` is wrong, and replay stops with an error. Without
//! this check such a bug would read as PASS. Then, on the logic of `--spec`:
//! - The logic differs at some step: it leaves the unsafe run there. PASS.
//!   This shows only that the logic does not take this path. `slop check`
//!   shows that it is safe.
//! - The logic follows every step and is the same as in the trace's spec:
//!   NOT INVOLVED, exit code 0. The fix lies in another node.
//! - The logic follows every step otherwise: it reproduces the unsafe run.
//!   FAIL. This includes `--spec` being the trace's own spec.
//!
//! Any other trace must match at every step. A difference is a FAIL.
//!
//! An input that `--spec` passes, such as a new constant, may differ from the
//! one the run had. Then the logic of the trace's own spec is NOT INVOLVED, or
//! a PASS on any other trace, and other logic gets no verdict
//! ([`same_inputs`]).
//!
//! A trace where power returns to a sensor node gives NO VERDICT, exit code 3
//! ([`Restart`]): the spec restarts the node in its init state, and the
//! harness cannot restart the logic.
//!
//! Supports C nodes (`logic.c`/`logic.h`, built with `cc`) and Rust nodes
//! (`logic.rs`, built with `rustc`).
//!
//! Why not the `quint-connect` crate: its runner always generates fresh
//! traces with `quint run` from PATH, and its trace reader is private. It
//! cannot replay a given ITF file, which is what this command does.

pub(crate) mod binding;
mod eval;
mod harness;
pub(crate) mod itf;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::config::{Lang, Project};
use crate::exit;
use crate::generate;
use crate::json_out::JsonVerdict;
use crate::quint::Quint;
use binding::Origin;
use harness::{Harness, Leaf, LeafType, Val};
use itf::Trace;

pub fn run_cli(
    config: Option<&Path>,
    spec_override: Option<&Path>,
    trace: &Path,
    node: &str,
    json: bool,
) -> Result<()> {
    let mut spec_label = None;
    let outcome = (|| -> Result<HostOutcome> {
        let project = Project::load(config)?;
        let spec = project.spec(spec_override)?;
        spec_label = Some(generate::slash(&spec));
        let quint = Quint::find(&project.root)?.with_quiet_stdout(json);
        host_inner(&project, &quint, &spec, trace, node, json)
    })();
    if json {
        let trace_label = generate::slash(trace);
        let payload = match &outcome {
            Ok(out) => match (&out.verdict, &out.result) {
                (Verdict::Leaves { step }, Ok(())) => JsonVerdict::ok("replay host", "pass")
                    .field("steps", json!(out.steps))
                    .field("divergence_step", json!(step)),
                (Verdict::Matches, Ok(())) => {
                    JsonVerdict::ok("replay host", "pass").field("steps", json!(out.steps))
                }
                (Verdict::Unchanged, Ok(())) => {
                    JsonVerdict::ok("replay host", "not_involved").field("steps", json!(out.steps))
                }
                (Verdict::Reproduces, Err(err)) => {
                    JsonVerdict::fail("replay host", "fail", err).field("steps", json!(out.steps))
                }
                (Verdict::Differs { step }, Err(err)) => {
                    JsonVerdict::fail("replay host", "fail", err)
                        .field("steps", json!(out.steps))
                        .field("divergence_step", json!(step))
                }
                (_, Err(err)) => JsonVerdict::fail("replay host", "error", err),
                (_, Ok(())) => JsonVerdict::ok("replay host", "pass"),
            },
            Err(err) if exit::code(err) == exit::Code::NoVerdict => {
                JsonVerdict::fail("replay host", "no_verdict", err)
            }
            Err(err) => JsonVerdict::fail("replay host", "error", err),
        }
        .spec(spec_label)
        .field("node", json!(node))
        .field("trace", json!(trace_label));
        payload.print();
    }
    match outcome {
        Ok(out) => out.result,
        Err(err) => Err(err),
    }
}

struct HostOutcome {
    verdict: Verdict,
    steps: usize,
    result: Result<()>,
}

/// The replay ran, and the node logic failed the trace. `slop` exits with 1.
#[derive(Debug)]
pub struct Fails(pub String);

impl std::fmt::Display for Fails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fails {}

/// Power returns to a sensor node in the trace, so the spec restarts it in its
/// init state. The harness keeps one logic state from start to end and cannot
/// restart it, so replay gives no verdict. `slop` exits with [`Restart::CODE`].
#[derive(Debug)]
pub struct Restart;

impl Restart {
    #[allow(dead_code)] // `slop larp` maps it to the same exit code.
    pub const CODE: u8 = 3;
}

impl std::fmt::Display for Restart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "NO VERDICT: power returns to the node here and the spec restarts it in its init \
             state. slop replay host cannot restart the node logic",
        )
    }
}

impl std::error::Error for Restart {}

#[allow(dead_code)] // Used by `slop mcp` (D6).
pub fn host(project: &Project, quint: &Quint, spec: &Path, trace: &Path, node: &str) -> Result<()> {
    host_inner(project, quint, spec, trace, node, false)?.result
}

fn host_inner(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    trace: &Path,
    node: &str,
    quiet_stdout: bool,
) -> Result<HostOutcome> {
    let manifest = &project.manifest;
    let Some(entry) = manifest.nodes.iter().find(|n| n.name == node) else {
        let names: Vec<&str> = manifest.nodes.iter().map(|n| n.name.as_str()).collect();
        bail!("no node `{node}` in slop.toml. Nodes: {}", names.join(", "));
    };
    let lang = match entry.lang {
        Lang::C => "c",
        Lang::Rust => "rust",
    };
    let trace_path = trace;
    let trace = Trace::load(trace_path)?;
    let resolve = |path: &Path| project.root.join(path).canonicalize().ok();
    let source = own_spec(project, &trace, &trace_path.display().to_string())?;
    let same_spec = source
        .as_ref()
        .is_some_and(|(_, path)| Some(path) == resolve(spec).as_ref());

    let mut logic = replay(project, quint, spec, node, entry.lang, &trace)?;
    let source_logic = match &source {
        Some((name, path)) if !same_spec => Some(own_logic(
            project,
            quint,
            node,
            entry.lang,
            &trace,
            name,
            path,
            quiet_stdout,
        )?),
        _ => None,
    };
    same_inputs(
        project,
        quint,
        spec,
        node,
        entry.lang,
        &trace,
        source_logic.as_ref(),
        &mut logic,
    )?;
    let same_logic = source_logic.is_some_and(|own| own.code == logic.code);

    let last = trace.states.len() - 1;
    if !quiet_stdout {
        println!("node `{node}` ({lang}), logic from {}", spec.display());
        println!(
            "trace {}: {last} steps, {}",
            trace_path.display(),
            match &source {
                Some((name, _)) => format!("a counterexample from {name}"),
                None => "no violation".to_string(),
            }
        );
        if !logic.unmatched.is_empty() {
            println!(
                "not compared: output {} has no variable in the trace",
                logic.unmatched.join(", ")
            );
        }
        if !logic.missing.is_empty() {
            println!(
                "not compared: state field {} is not in the trace variable `{}`, which comes \
                 from an older `State`. The logic starts it from the `init` of module `{node}`, \
                 as this spec does",
                logic.missing.join(", "),
                logic.state_var
            );
        }
        if let Some((k, fields)) = &logic.divergence {
            print_difference(&trace, *k, fields);
        }
    }
    let failed = |why: String| -> Result<()> {
        Err(Fails(format!(
            "trace {} fails on node `{node}`{why}",
            trace_path.display()
        ))
        .into())
    };
    let v = verdict(
        trace.violation,
        same_spec,
        same_logic,
        logic.divergence.as_ref().map(|d| d.0),
    );
    if !logic.unknown.is_empty() && !exact(&v, same_spec) {
        return Err(unbound(node, &logic.unknown));
    }
    let result = match &v {
        Verdict::Bug { step } => {
            return Err(own_differs(
                format!("the `{node}` logic differs from the trace of its own spec at step {step}"),
                logic.now_ms,
            ));
        }
        Verdict::Leaves { step } => {
            if !quiet_stdout {
                println!(
                    "PASS: the logic leaves the counterexample at step {step}, before the violation at step {last}"
                );
            }
            Ok(())
        }
        Verdict::Unchanged => {
            if !quiet_stdout {
                println!(
                    "NOT INVOLVED: the node logic is the same in both specs, so this counterexample cannot judge it"
                );
            }
            Ok(())
        }
        Verdict::Reproduces => {
            if !quiet_stdout {
                println!(
                    "FAIL: the logic follows the counterexample to the violation at step {last}"
                );
            }
            failed(format!(
                ": the logic reproduces the violation at step {last}"
            ))
        }
        Verdict::Differs { step } => {
            if !quiet_stdout {
                println!("FAIL: the logic differs from the trace at step {step}");
            }
            failed(format!(" at step {step}"))
        }
        Verdict::Matches => {
            if !quiet_stdout {
                println!("PASS: the logic matches all {last} steps");
            }
            Ok(())
        }
    };
    Ok(HostOutcome {
        verdict: v,
        steps: last,
        result,
    })
}

/// The first step where the `node` logic of `spec` differs from `trace`, the
/// way `slop replay host` finds it. `slop larp` checks the boards against it.
/// A counterexample must first follow the logic of its own spec, as in `host`.
/// A counterexample is judged against the spec that made it: its name from
/// `#meta.source` and its path in this project. `None` for any other trace.
fn own_spec(project: &Project, trace: &Trace, label: &str) -> Result<Option<(String, PathBuf)>> {
    if !trace.violation {
        return Ok(None);
    }
    let source = trace.source.as_deref().ok_or_else(|| {
        anyhow!("trace {label} is a counterexample without `#meta.source`. Replay needs the spec that made it")
    })?;
    let path = source_path(project, source).ok_or_else(|| {
        anyhow!("the spec of trace {label} ({source}, from `#meta.source`) is not in this project")
    })?;
    Ok(Some((source.to_string(), path)))
}

/// The spec file `source` of a trace, if this project has it.
fn source_path(project: &Project, source: &str) -> Option<PathBuf> {
    let path = project.root.join(source).canonicalize().ok()?;
    path.is_file().then_some(path)
}

/// `path` relative to the project root when it lies inside it, as
/// `Project::spec` gives it. A canonical path starts with `\\?\` on Windows.
/// Quint joins an import to it with `/`, and such a path cannot be opened.
fn from_root<'a>(project: &Project, path: &'a Path) -> &'a Path {
    path.strip_prefix(&project.root).unwrap_or(path)
}

/// The logic of the trace's own spec must follow the whole trace, or the
/// input rules or the generator are wrong. Without that check a bug would
/// read as PASS.
#[allow(clippy::too_many_arguments)]
fn own_logic(
    project: &Project,
    quint: &Quint,
    node: &str,
    lang: Lang,
    trace: &Trace,
    name: &str,
    path: &Path,
    quiet_stdout: bool,
) -> Result<Replayed> {
    let own = replay(project, quint, from_root(project, path), node, lang, trace)?;
    if let Some((k, fields)) = &own.divergence {
        if !quiet_stdout {
            print_difference(trace, *k, fields);
        }
        if !own.unknown.is_empty() {
            return Err(unbound(node, &own.unknown));
        }
        return Err(own_differs(
            format!(
                "the `{node}` logic of {name}, the spec of the trace, differs from the trace at step {k}"
            ),
            own.now_ms,
        ));
    }
    Ok(own)
}

/// Judges `logic` only on inputs that the run of the trace had. The spec of
/// `logic` passes what it passes: another variable, a new constant, a value
/// that it computes with the fixed logic of another node. `own`, the logic of
/// the spec that made the trace, followed it on the true inputs. When an input
/// differs from the one `own` got, up to the step that decides, the same logic
/// still follows the trace, and other logic has no verdict. An input that
/// `own` lacks must be in the trace.
#[allow(clippy::too_many_arguments)]
fn same_inputs(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    node: &str,
    lang: Lang,
    trace: &Trace,
    own: Option<&Replayed>,
    logic: &mut Replayed,
) -> Result<()> {
    let last = logic.divergence.as_ref().map_or(usize::MAX, |(k, _)| *k);
    let given: Vec<_> = logic
        .inputs
        .iter()
        .filter(|((k, _), (_, origin))| *k <= last && *origin != Origin::Unknown)
        .collect();
    let in_trace = given
        .iter()
        .all(|(_, (_, origin))| *origin == Origin::Trace);
    let no_verdict = |why: String| {
        exit::error(
            exit::Code::NoVerdict,
            format!("node `{node}`: {why}. Replay cannot judge this node"),
        )
    };
    let read;
    let own = match own {
        Some(own) => own,
        // `spec` made this counterexample.
        None if trace.violation => return Ok(()),
        None => {
            let source = trace.source.as_deref().unwrap_or_default();
            let Some(path) = source_path(project, source) else {
                if in_trace {
                    return Ok(());
                }
                return Err(no_verdict(
                    "this spec gives inputs that are not in the trace, and `#meta.source` of the \
                     trace names no spec in this project, so replay cannot tell whether the run \
                     had these inputs"
                        .to_string(),
                ));
            };
            if Some(&path) == project.root.join(spec).canonicalize().ok().as_ref() {
                return Ok(());
            }
            read = replay(project, quint, from_root(project, &path), node, lang, trace)?;
            if read.divergence.is_some() {
                if in_trace {
                    return Ok(());
                }
                return Err(no_verdict(format!(
                    "this spec gives inputs that are not in the trace, and the logic of {source}, \
                     the spec of the trace, differs from it, so replay cannot tell whether the \
                     run had these inputs"
                )));
            }
            &read
        }
    };
    for (at, (value, origin)) in given {
        let was = match own.inputs.get(at) {
            None if *origin == Origin::Trace => continue,
            Some((was, origin)) if was == value && *origin != Origin::Unknown => continue,
            Some((_, Origin::Unknown)) => "passed a value that replay does not know".to_string(),
            Some((was, _)) => format!("passed {was}"),
            None => "does not pass this input there".to_string(),
        };
        if own.code == logic.code {
            logic.divergence = None;
            return Ok(());
        }
        let (k, path) = at;
        return Err(no_verdict(format!(
            "input `{path}`, action `{}`: at step {k} this spec passes {value}, but the spec of \
             the trace {was}, so the run does not show what the logic does with {value}",
            trace.action(*k)
        )));
    }
    Ok(())
}

/// The logic of the trace's own spec differs from the trace. A step call
/// that passes the time before the step is the usual cause; otherwise the
/// generator or the input rules are wrong. `now_ms`: the node has that input.
fn own_differs(what: String, now_ms: bool) -> anyhow::Error {
    let time = if now_ms {
        "Check the time first: replay gives the input `now_ms` the time of the trace state \
         after the step. A step call that passes the time before the step (`now_ms: now_ms` \
         in an action that sets `now_ms' = now_ms + TICK_MS`) differs from the trace: pass \
         the time that the action sets for `now_ms'`. Otherwise the"
    } else {
        "The"
    };
    anyhow!("{what}. {time} generator or the input rules in cli/src/replay/binding.rs are wrong")
}

#[allow(dead_code)] // `slop larp` compares the boards with this step.
pub(crate) fn divergence(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    node: &str,
    trace: &Trace,
) -> Result<Option<usize>> {
    let lang = project
        .manifest
        .nodes
        .iter()
        .find(|n| n.name == node)
        .map(|n| n.lang)
        .ok_or_else(|| anyhow!("no node `{node}` in slop.toml"))?;
    let source = own_spec(project, trace, "of the LARP script")?;
    let resolve = |path: &Path| project.root.join(path).canonicalize().ok();
    let same_spec = source
        .as_ref()
        .is_some_and(|(_, path)| Some(path) == resolve(spec).as_ref());
    let own = match &source {
        Some((name, path)) if !same_spec => Some(own_logic(
            project, quint, node, lang, trace, name, path, false,
        )?),
        _ => None,
    };
    let mut logic = replay(project, quint, spec, node, lang, trace)?;
    same_inputs(
        project,
        quint,
        spec,
        node,
        lang,
        trace,
        own.as_ref(),
        &mut logic,
    )?;
    if let Some((k, fields)) = &logic.divergence {
        print_difference(trace, *k, fields);
    }
    resolve_divergence(
        node,
        source.as_ref().map(|(name, _)| name.as_str()),
        same_spec,
        own.as_ref().map(|own| own.code.as_slice()),
        &logic,
    )
}

fn resolve_divergence(
    node: &str,
    source_name: Option<&str>,
    same_spec: bool,
    own_code: Option<&[String]>,
    logic: &Replayed,
) -> Result<Option<usize>> {
    let step = logic.divergence.as_ref().map(|(k, _)| *k);
    if same_spec && let Some(k) = step {
        if !logic.unknown.is_empty() {
            return Err(unbound(node, &logic.unknown));
        }
        let name = source_name.unwrap_or("the trace's spec");
        return Err(own_differs(
            format!(
                "the `{node}` logic of {name}, the spec of the trace, differs from the trace at step {k}"
            ),
            logic.now_ms,
        ));
    }
    // The boards run with the true inputs, so a step found with a tried
    // value would judge them against the wrong step. The logic of the
    // trace's own spec is exact: it made the trace, with the true inputs.
    let same_logic = same_spec || own_code.is_some_and(|code| code == logic.code.as_slice());
    if !logic.unknown.is_empty() && !same_logic {
        return Err(unbound(node, &logic.unknown));
    }
    Ok(step)
}

/// The outcome of a replay. Exit code 0 for `Leaves`, `Unchanged` and `Matches`.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Counterexample: the logic differs at `step`, so it avoids the unsafe run.
    Leaves { step: usize },
    /// Counterexample: the logic follows it to the violation.
    Reproduces,
    /// Counterexample: the logic is the logic of the trace's own spec, from
    /// another spec. It follows the trace, but the fix lies elsewhere.
    Unchanged,
    /// Counterexample: the logic of its own spec differs from it.
    Bug { step: usize },
    /// Any other trace: the logic follows every step.
    Matches,
    /// Any other trace: the logic differs at `step`.
    Differs { step: usize },
}

/// `same_spec`: `--spec` made the trace. `same_logic`: `--spec` gives the same
/// node logic as the spec that made the trace. `divergence`: the first step
/// where the logic differs.
fn verdict(
    violation: bool,
    same_spec: bool,
    same_logic: bool,
    divergence: Option<usize>,
) -> Verdict {
    match (violation, divergence) {
        (true, Some(step)) if same_spec => Verdict::Bug { step },
        (true, Some(step)) => Verdict::Leaves { step },
        (true, None) if same_logic && !same_spec => Verdict::Unchanged,
        (true, None) => Verdict::Reproduces,
        (false, None) => Verdict::Matches,
        (false, Some(step)) => Verdict::Differs { step },
    }
}

/// The node state and outputs at one trace state. `state` has `None` for a
/// field the trace lacks. `out` holds only the outputs that the trace stores.
struct Snapshot {
    state: Vec<Option<Val>>,
    out: Vec<Val>,
}

/// One replay of the trace on the node logic of one spec.
struct Replayed {
    /// The generated logic, without its banner, to compare two specs.
    code: Vec<String>,
    divergence: Option<(usize, Diff)>,
    /// Output fields with no variable in the trace: not compared.
    unmatched: Vec<String>,
    /// The trace variable of the node state, and the state fields it lacks:
    /// not compared.
    state_var: String,
    missing: Vec<String>,
    /// Inputs that neither the trace nor the spec gives, with their action.
    unknown: Vec<String>,
    /// The node has a `now_ms` input.
    now_ms: bool,
    /// The value of each input per trace step, and how replay knows it.
    inputs: BTreeMap<(usize, String), (Val, Origin)>,
}

/// A verdict that rests on an input that neither the trace nor the spec
/// gives. Replay tries a few values for it, but the true value may be
/// another one (a logic that compares it with 7 never sees 7), so PASS and
/// FAIL alike may be false. Replay gives no verdict (exit 3) instead.
fn unbound(node: &str, unknown: &[String]) -> anyhow::Error {
    crate::exit::error(
        crate::exit::Code::NoVerdict,
        format!(
            "node `{node}`: the input(s) {} come from neither the trace nor the system \
             spec, and the verdict depends on their true values. Replay cannot judge this node. \
             {}",
            unknown.join(", "),
            binding::BIND_HINT
        ),
    )
}

/// Whether verdict `v` holds whatever values the unknown inputs take.
/// `Unchanged` compares only the code. `Reproduces` on the trace's own spec
/// is the logic that made the trace, so it follows it with the true values.
fn exact(v: &Verdict, same_spec: bool) -> bool {
    match v {
        Verdict::Unchanged => true,
        Verdict::Reproduces => same_spec,
        _ => false,
    }
}

fn replay(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    node: &str,
    lang: Lang,
    trace: &Trace,
) -> Result<Replayed> {
    let rendered = generate::render(project, quint, spec, Some(node))?
        .into_iter()
        .find(|r| r.label == node)
        .ok_or_else(|| anyhow!("slop gen made no logic for node `{node}`"))?;
    let code = rendered
        .files
        .iter()
        .map(|(_, text)| {
            text.split_once('\n')
                .map_or("", |(_, rest)| rest)
                .to_string()
        })
        .collect();
    let harness = Harness::build(&rendered.module, lang, &rendered.files)?;
    let binding = binding::for_node(
        project,
        quint,
        spec,
        trace,
        node,
        &harness.input,
        &harness.state,
        &harness.output,
    )?;

    // Output fields that the trace stores, as (index in the output, variable).
    let outputs = binding
        .outputs
        .iter()
        .map(|(name, var)| {
            let i = harness.output.iter().position(|l| l.path == *name);
            i.map(|i| (i, var.as_str()))
                .ok_or_else(|| anyhow!("node `{node}` has no output `{name}`"))
        })
        .collect::<Result<Vec<_>>>()?;

    // The node at every trace state.
    let mut expected = Vec::new();
    for (k, state) in trace.states.iter().enumerate() {
        let node_state = values(
            itf::var(state, &binding.state_var)?,
            &harness.state,
            &binding.missing,
        )
        .with_context(|| format!("cannot read trace state {k}"))?;
        let out = outputs
            .iter()
            .map(|&(i, var)| value(itf::var(state, var)?, &harness.output[i]))
            .collect::<Result<Vec<_>>>()
            .with_context(|| format!("cannot read trace state {k}"))?;
        expected.push(Snapshot {
            state: node_state,
            out,
        });
    }

    // Run once per value of the inputs that the trace and the spec do not
    // give. If the verdict changes with them, replay cannot judge the node.
    let mut given = BTreeMap::new();
    let mut divergence: Option<Option<(usize, Diff)>> = None;
    for fill in 0..binding.fills() {
        let mut counts = Vec::new();
        let mut inputs = Vec::new();
        for k in 1..trace.states.len() {
            let step = binding
                .inputs(
                    k,
                    trace.action(k),
                    &trace.states[k - 1],
                    &trace.states[k],
                    fill,
                )
                .with_context(|| {
                    format!("cannot derive the inputs of node `{node}` at step {k}")
                })?;
            counts.push(step.len());
            for input in step {
                for (path, value) in &input {
                    let origin = binding.origin(trace.action(k), path);
                    given.insert((k, path.clone()), (value.clone(), origin));
                }
                inputs.push(order(input, &harness.input)?);
            }
        }
        let run = harness.run(&inputs)?;
        let found = first_difference(&harness, &outputs, &expected, &counts, run);
        match &divergence {
            None => divergence = Some(found),
            Some(first) if *first == found => {}
            Some(_) => {
                return Err(crate::exit::error(
                    crate::exit::Code::NoVerdict,
                    format!(
                        "the verdict for node `{node}` depends on the input(s) {}, which neither \
                         the trace nor the system spec gives. Replay cannot judge this node. {}",
                        binding.unknown.join(", "),
                        binding::BIND_HINT
                    ),
                ));
            }
        }
    }
    let divergence = divergence.unwrap_or(None);
    let unmatched = binding.unmatched.clone();
    Ok(Replayed {
        code,
        divergence,
        unmatched,
        state_var: binding.state_var.clone(),
        missing: binding.missing.clone(),
        unknown: binding.unknown.clone(),
        now_ms: harness.input.iter().any(|leaf| leaf.path == "now_ms"),
        inputs: given,
    })
}

fn print_difference(trace: &Trace, k: usize, fields: &Diff) {
    let now = trace.states[k].get("now_ms").and_then(|v| itf::int(v).ok());
    let at = now.map(|n| format!(", now_ms {n}")).unwrap_or_default();
    let action = if k == 0 { "init" } else { trace.action(k) };
    println!("step {k} ({action}{at}): the logic differs from the trace");
    for (path, want, got) in fields {
        println!("  {path}: trace {want}, logic {got}");
    }
}

/// The fields where the trace and the logic differ, as (path, trace, logic).
type Diff = Vec<(String, Val, Val)>;

/// The first trace state where the logic differs, and how. `counts` gives
/// the number of logic steps of each trace step.
fn first_difference(
    harness: &Harness,
    outputs: &[(usize, &str)],
    expected: &[Snapshot],
    counts: &[usize],
    run: harness::Run,
) -> Option<(usize, Diff)> {
    let mut steps = run.steps.into_iter();
    let mut state = run.init;
    for (k, want) in expected.iter().enumerate() {
        let count = if k == 0 { 0 } else { counts[k - 1] };
        let mut out = None;
        for _ in 0..count {
            let (s, o) = steps.next().expect("one result per input");
            state = s;
            out = Some(o);
        }
        let mut fields: Diff = Vec::new();
        for ((leaf, w), got) in harness.state.iter().zip(&want.state).zip(&state) {
            if let Some(w) = w
                && w != got
            {
                fields.push((leaf.path.clone(), w.clone(), got.clone()));
            }
        }
        // Outputs count only on steps where the node ran.
        if let Some(out) = &out {
            for (&(i, _), w) in outputs.iter().zip(&want.out) {
                if *w != out[i] {
                    fields.push((harness.output[i].path.clone(), w.clone(), out[i].clone()));
                }
            }
        }
        if !fields.is_empty() {
            return Some((k, fields));
        }
    }
    None
}

/// The values of `leaves` in a trace record, `None` for the `missing` ones.
fn values(record: &Value, leaves: &[Leaf], missing: &[String]) -> Result<Vec<Option<Val>>> {
    leaves
        .iter()
        .map(|leaf| {
            if missing.contains(&leaf.path) {
                return Ok(None);
            }
            value(itf::field(record, &leaf.path)?, leaf).map(Some)
        })
        .collect()
}

fn value(value: &Value, leaf: &Leaf) -> Result<Val> {
    Ok(match &leaf.kind {
        LeafType::Int => Val::Int(binding::i32_of(itf::int(value)?, &leaf.path)?),
        LeafType::Bool => Val::Bool(itf::boolean(value)?),
        LeafType::Enum(variants) => {
            let name = itf::tag(value)?;
            if !variants.iter().any(|v| v == name) {
                bail!("`{}` has no variant {name}", leaf.path);
            }
            Val::Enum(name.to_string())
        }
    })
}

/// Puts named input values in the order of the input leaves.
fn order(input: binding::Input, leaves: &[Leaf]) -> Result<Vec<Val>> {
    leaves
        .iter()
        .map(|leaf| {
            input
                .iter()
                .find(|(name, _)| *name == leaf.path)
                .map(|(_, v)| v.clone())
                .ok_or_else(|| anyhow!("no value for input `{}`", leaf.path))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Replayed, Verdict, own_differs, resolve_divergence, verdict};
    use crate::exit;

    fn replayed(code: &str, divergence: Option<usize>, unknown: &[&str], now_ms: bool) -> Replayed {
        Replayed {
            code: vec![code.to_string()],
            divergence: divergence.map(|k| (k, Vec::new())),
            unmatched: Vec::new(),
            state_var: String::new(),
            missing: Vec::new(),
            unknown: unknown.iter().map(|s| (*s).to_string()).collect(),
            now_ms,
            inputs: Default::default(),
        }
    }

    #[test]
    fn same_spec_divergence_fails_as_own_spec_bug() {
        let logic = replayed("c1", Some(5), &[], true);
        let err = resolve_divergence("controller", Some("system_v1.qnt"), true, None, &logic)
            .unwrap_err();
        assert_eq!(exit::code(&err), exit::Code::Fail);
        assert!(
            err.to_string().contains(
                "logic of system_v1.qnt, the spec of the trace, differs from the trace at step 5"
            ),
            "{err}"
        );

        let with_unknown = replayed("c1", Some(5), &["x"], false);
        let err = resolve_divergence(
            "controller",
            Some("system_v1.qnt"),
            true,
            None,
            &with_unknown,
        )
        .unwrap_err();
        assert_eq!(exit::code(&err), exit::Code::NoVerdict);
    }

    #[test]
    fn same_spec_matching_trace_allows_unknown_inputs() {
        let logic = replayed("c1", None, &["x"], false);
        assert_eq!(
            resolve_divergence("controller", Some("system_v1.qnt"), true, None, &logic).unwrap(),
            None
        );
    }

    #[test]
    fn other_spec_with_unknown_inputs_checks_code_equality() {
        let own = vec!["c1".to_string()];
        let same = replayed("c1", None, &["x"], false);
        assert_eq!(
            resolve_divergence(
                "controller",
                Some("system_v1.qnt"),
                false,
                Some(&own),
                &same
            )
            .unwrap(),
            None
        );

        let changed = replayed("c2", Some(7), &["x"], false);
        let err = resolve_divergence(
            "controller",
            Some("system_v1.qnt"),
            false,
            Some(&own),
            &changed,
        )
        .unwrap_err();
        assert_eq!(exit::code(&err), exit::Code::NoVerdict);

        let clean = replayed("c2", Some(7), &[], false);
        assert_eq!(
            resolve_divergence(
                "controller",
                Some("system_v1.qnt"),
                false,
                Some(&own),
                &clean
            )
            .unwrap(),
            Some(7)
        );
    }

    /// A logic that reads the time is checked against the `now_ms` rule
    /// before the generator is blamed.
    #[test]
    fn a_differing_own_spec_points_at_the_time_rule_first() {
        let with_time = own_differs("differs at step 3".into(), true).to_string();
        assert!(with_time.contains("after the step"), "{with_time}");
        assert!(with_time.contains("Otherwise the generator"), "{with_time}");
        let without = own_differs("differs at step 3".into(), false).to_string();
        assert!(!without.contains("now_ms"), "{without}");
        assert!(without.contains("The generator"), "{without}");
    }

    #[test]
    fn a_counterexample_passes_only_when_the_logic_leaves_it() {
        assert_eq!(
            verdict(true, false, false, Some(34)),
            Verdict::Leaves { step: 34 }
        );
        assert_eq!(verdict(true, true, true, None), Verdict::Reproduces);
        assert_eq!(verdict(true, false, false, None), Verdict::Reproduces);
        assert_eq!(verdict(true, false, true, None), Verdict::Unchanged);
        assert_eq!(verdict(true, true, true, Some(5)), Verdict::Bug { step: 5 });
    }

    #[test]
    fn another_trace_must_match_every_step() {
        assert_eq!(verdict(false, false, false, None), Verdict::Matches);
        assert_eq!(
            verdict(false, false, false, Some(3)),
            Verdict::Differs { step: 3 }
        );
    }
}
