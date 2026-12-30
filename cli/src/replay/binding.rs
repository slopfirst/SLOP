//! How the system spec feeds one node.
//!
//! The trace stores system variables, not node inputs. The binding finds the
//! variable that holds the node state, the variables that hold its outputs,
//! and the inputs of every trace step. It reads the node shapes from the
//! generated module and the actions from the system spec, so a new system
//! does not need a hand-written entry here.
//!
//! A node with `now_ms`, `<sensor>_msg` and `<sensor>` inputs, and `has_<sensor>`
//! and `<sensor>_at_ms` in its state, is a controller: one step per LEVEL that
//! arrived, then the tick. Any other node steps on the actions that call its
//! `step`. The binding of each input is per action: a name means what it
//! means where that action calls `step`. Each input comes from the first rule
//! that applies:
//! 1. `now_ms` is the time of the trace state that the step made: the
//!    system spec passes the time after the step.
//! 2. A literal in every call of `<node>::step` in the action.
//! 3. A `nondet` name in scope at the call, read from `mbt::nondetPicks` of
//!    the trace state that the step made. The trace keeps one pick per name,
//!    so a name that the step can bind more than once is unknown.
//! 4. A system variable that no `val`, `nondet` or parameter hides at the
//!    call, read from the trace state before the step: the action reads its
//!    variables in that state.
//! 5. Any other expression that replay can compute from these sources: a
//!    `val`, a record field, an `if`, a `match`, a helper call, or an input
//!    record built outside the call, also in an action that the named action
//!    calls with arguments. See [`eval`] for what it computes. It must work
//!    on every step of the action in the trace, or the rule does not apply.
//! 6. A field of the node state with the same name and type: the one rule
//!    that assumes a node stores the input it was given.
//! 7. Otherwise the input is unknown. Replay runs the logic with several
//!    values for it and stops with no verdict (exit 3) if the verdict
//!    changes, so an input that matters is never guessed. A replay with an
//!    unknown input never fails (exit 1) either: it gives no verdict. A
//!    sum-type input stops at once, as there is no small set of values to try.
//!
//! A pick or a variable that does not fit the input also stops with no
//! verdict (exit 3), with the node, the input, the action and the reason. So
//! does a step where an action that the trace does not name calls `step` too.
//!
//! All of this gives what this spec passes. The spec that made the trace may
//! have passed another value: replay judges the node only when the two agree
//! (`same_inputs` in `mod.rs`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value};

use super::eval;
use super::harness::{Leaf, LeafType, Val};
use super::itf::{self, Trace};
use crate::config::Project;
use crate::exit;
use crate::quint::Quint;

/// Input field names and values for one call of `step`.
pub type Input = Vec<(String, Val)>;

pub type State = Map<String, Value>;

pub struct Binding {
    /// The system variable that holds the node state.
    pub state_var: String,
    /// State fields that the trace variable lacks: a trace of an older spec,
    /// whose `State` had fewer fields. Replay does not compare them.
    pub missing: Vec<String>,
    /// Output fields that the system stores, with their variable.
    pub outputs: Vec<(String, String)>,
    /// Output fields with no variable in the trace. Replay does not compare them.
    pub unmatched: Vec<String>,
    /// Inputs that nothing in the trace or the spec gives, each with the
    /// reason. See rule 7.
    pub unknown: Vec<String>,
    node: String,
    feed: Feed,
    /// Whether each system action calls this node's `step`.
    action_steps: BTreeMap<String, bool>,
}

enum Feed {
    /// One step per `<sensor>_msg` that arrived, then one for the tick.
    Controller { sensors: Vec<String> },
    /// One step on each action that calls the node's `step`, with the
    /// inputs that action passes.
    Steps {
        inputs: BTreeMap<String, Vec<(String, Source)>>,
    },
}

enum Source {
    NowMs,
    State(String, LeafType),
    Const(Val),
    /// `nondet` name, and the path inside the picked value.
    Pick(String, String, LeafType),
    /// System variable, and the path inside its value.
    Var(String, String, LeafType),
    /// The value that the action passes at each trace step where it ran.
    Computed(BTreeMap<usize, Val>),
    Unknown(LeafType, String),
}

/// How replay knows the value of an input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Origin {
    /// The trace holds it: rules 1, 3, 4 and 6.
    Trace,
    /// The system spec makes it: rules 2 and 5.
    Spec,
    /// Rule 7: the value is a tried one.
    Unknown,
}

/// Values tried for an unknown input, one per replay.
const FILLS: [i32; 4] = [0, 1, 1000, 1_000_000];

/// How a spec makes an unknown input readable from the trace.
pub const BIND_HINT: &str = "Replay reads an input from a literal, a `nondet` pick of the \
     action or a system variable in the state before the step, and computes `+`, `-`, `*`, \
     comparisons, `and`, `or`, `not`, `if`, `match`, records, `val` and helpers over these. \
     For any other value, write the input record inline in the action that calls `step`, pick \
     exactly that value there with `nondet x = Set(expr).oneOf()` and pass `x`: the model does \
     not change. A system variable set in the same action feeds the step one tick late";

/// Builds the binding for `node` from the manifest, the module shapes and the
/// system spec. An unknown shape stops with an error; it is never guessed.
#[allow(clippy::too_many_arguments)]
pub fn for_node(
    project: &Project,
    quint: &Quint,
    spec: &Path,
    trace: &Trace,
    node: &str,
    input: &[Leaf],
    state: &[Leaf],
    output: &[Leaf],
) -> Result<Binding> {
    if !project.manifest.nodes.iter().any(|n| n.name == node) {
        bail!("no node `{node}` in slop.toml");
    }
    let ir = SystemIr::load(quint, spec)?;
    let (state_var, missing) = state_var(trace, node, state, &ir.state_vars(node))?;
    let scan = ir.scan(node);
    let vars: BTreeSet<String> = trace.states[0]
        .keys()
        .filter(|name| !name.starts_with("mbt::"))
        .cloned()
        .collect();
    // Only the fields the trace holds can feed an input.
    let present: Vec<Leaf> = state
        .iter()
        .filter(|leaf| !missing.contains(&leaf.path))
        .cloned()
        .collect();
    let mut feed = feed(node, input, &present, &scan, &vars);
    // Only the actions the trace takes matter: a wrapper such as
    // `step = any { ... }` also calls `step`, but never shows in a trace.
    let taken: BTreeSet<&str> = (1..trace.states.len()).map(|k| trace.action(k)).collect();
    if !missing.is_empty() {
        // The harness starts the missing fields from the module's `init` and
        // changes them only in its `step`. Judge them so only when the system
        // spec does the same, else a value the spec gives them is never seen.
        let steps = |action: &str| {
            scan.actions.get(action).copied().unwrap_or(false)
                && (matches!(feed, Feed::Steps { .. }) || action == "tick")
        };
        if let Some(why) = ir.other_write(node, &state_var, &taken, steps) {
            return Err(exit::error(
                exit::Code::NoVerdict,
                format!(
                    "node `{node}`: the trace variable `{state_var}` lacks the state field(s) \
                     {} of the node's `State`, so the trace comes from an older spec. Replay \
                     follows such fields only when the system spec starts `{state_var}` from \
                     the `init` of module `{node}` and changes it only through its `step`, \
                     as the logic does. Here {why}. Replay cannot judge this node",
                    missing.join(", ")
                ),
            ));
        }
    }
    if let Some(action) = taken
        .iter()
        .find(|action| scan.duplicate_actions.contains(**action))
    {
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!(
                "node `{node}`, action `{action}`: more than one module defines an action named \
                 `{action}`. The trace names only `{action}`, so replay cannot tell which module \
                 ran. Replay cannot judge this node"
            ),
        ));
    }
    let runs_beside = |action: &&&str| {
        let picks = scan.picks.get(**action);
        picks.is_some_and(|picks| picks.contains_key(CALLS))
    };
    if let Some(action) = taken.iter().find(runs_beside) {
        return Err(exit::error(
            exit::Code::NoVerdict,
            format!(
                "node `{node}`, action `{action}`: an action around it or beside it, which can \
                 run in the same step, also calls the `step` of module `{node}`. The trace names \
                 only `{action}`, so replay cannot tell what the node got. Replay cannot judge \
                 this node"
            ),
        ));
    }
    if let Feed::Steps { inputs } = &mut feed {
        let calls = StepCalls::new(&ir, node);
        for (action, inputs) in inputs.iter_mut() {
            let picks = scan.picks.get(action).cloned().unwrap_or_default();
            if let Err(why) = compute(&calls, &state_var, action, &picks, trace, inputs)
                && taken.contains(action.as_str())
            {
                return Err(exit::error(
                    exit::Code::NoVerdict,
                    format!(
                        "node `{node}`, action `{action}`: {why}. Replay cannot judge this node"
                    ),
                ));
            }
        }
    }
    let mut unknown = Vec::new();
    if let Feed::Steps { inputs } = &feed {
        for (action, inputs) in inputs.iter().filter(|(a, _)| taken.contains(a.as_str())) {
            for (path, source) in inputs {
                let Source::Unknown(kind, why) = source else {
                    continue;
                };
                if matches!(kind, LeafType::Enum(_)) {
                    return Err(exit::error(
                        exit::Code::NoVerdict,
                        format!(
                            "node `{node}`, input `{path}`, action `{action}`: cannot bind the \
                             sum-type input: {why}. Replay cannot judge this node. {BIND_HINT}"
                        ),
                    ));
                }
                let entry = format!("{path} in action `{action}` ({why})");
                if !unknown.contains(&entry) {
                    unknown.push(entry);
                }
            }
        }
    }
    let (outputs, unmatched) = output_vars(output, trace)?;
    Ok(Binding {
        state_var,
        missing,
        outputs,
        unmatched,
        unknown,
        node: node.to_string(),
        feed,
        action_steps: scan.actions,
    })
}

impl Binding {
    /// How many replays an unknown input needs: one value of `FILLS` each.
    pub fn fills(&self) -> usize {
        if self.unknown.is_empty() {
            1
        } else {
            FILLS.len()
        }
    }

    /// How replay knows the input `path` of `action`.
    pub fn origin(&self, action: &str, path: &str) -> Origin {
        let Feed::Steps { inputs } = &self.feed else {
            return Origin::Trace;
        };
        let source = inputs
            .get(action)
            .and_then(|inputs| inputs.iter().find(|(name, _)| name == path));
        match source {
            Some((_, Source::Const(_) | Source::Computed(_))) => Origin::Spec,
            Some((_, Source::Unknown(..))) => Origin::Unknown,
            _ => Origin::Trace,
        }
    }

    /// The inputs of the node for trace step `k` from `prev` to `next`, made
    /// by `action`. `fill` picks the value of every unknown input.
    pub fn inputs(
        &self,
        k: usize,
        action: &str,
        prev: &State,
        next: &State,
        fill: usize,
    ) -> Result<Vec<Input>> {
        if action.is_empty() {
            bail!("the step has no action name. Name every action of the system spec");
        }
        if !self.action_steps.contains_key(action) {
            bail!("unknown action `{action}`. Replay knows only the actions of this system spec");
        }
        // When power returns, the spec restarts the node in its init state.
        // The harness keeps one logic state from start to end, so it cannot
        // follow. Stop instead of reporting a false divergence.
        if power_cut(prev, &self.node)? && !power_cut(next, &self.node)? {
            return Err(exit::error(
                exit::Code::NoVerdict,
                super::Restart.to_string(),
            ));
        }
        let action_steps = self.action_steps.get(action).copied().unwrap_or(false);
        match &self.feed {
            Feed::Controller { sensors } => {
                if action != "tick" || !action_steps {
                    return Ok(Vec::new());
                }
                if power_cut(prev, &self.node)? {
                    return Ok(Vec::new());
                }
                controller_inputs(sensors, &self.state_var, prev, next)
            }
            Feed::Steps { inputs } => {
                if !action_steps || power_cut(prev, &self.node)? {
                    return Ok(Vec::new());
                }
                let now_ms = i32_of(int(var(next, "now_ms")?)?, "now_ms")?;
                let node_state = var(next, &self.state_var)?;
                // An action with no entry calls `step` only with inputs that
                // need no binding.
                let inputs = inputs.get(action).map(Vec::as_slice).unwrap_or(&[]);
                let no_verdict = |path: &str, why: String| {
                    exit::error(
                        exit::Code::NoVerdict,
                        format!(
                            "node `{}`, input `{path}`, action `{action}`: {why}. Replay \
                             cannot judge this node",
                            self.node
                        ),
                    )
                };
                let mut values = Vec::new();
                for (path, source) in inputs {
                    let value = match source {
                        Source::NowMs => Val::Int(now_ms),
                        Source::State(path, kind) => read_path(node_state, path, kind)
                            .ok_or_else(|| anyhow!("cannot read `{path}` in the node state"))?,
                        Source::Const(value) => value.clone(),
                        Source::Pick(name, rest, kind) => {
                            let pick = itf::nondet_pick(next, name)
                                .map_err(|e| no_verdict(path, format!("{e:#}")))?;
                            fit(pick, rest, kind).map_err(|why| {
                                no_verdict(path, format!("the pick `{name}` does not fit: {why}"))
                            })?
                        }
                        Source::Var(name, rest, kind) => {
                            let value =
                                var(prev, name).map_err(|e| no_verdict(path, format!("{e:#}")))?;
                            fit(value, rest, kind).map_err(|why| {
                                no_verdict(
                                    path,
                                    format!("the variable `{name}` does not fit: {why}"),
                                )
                            })?
                        }
                        Source::Computed(values) => values
                            .get(&k)
                            .cloned()
                            .ok_or_else(|| anyhow!("no computed value for `{path}`"))?,
                        Source::Unknown(LeafType::Bool, _) => Val::Bool(fill % 2 == 1),
                        Source::Unknown(..) => Val::Int(FILLS[fill % FILLS.len()]),
                    };
                    values.push((path.clone(), value));
                }
                Ok(vec![values])
            }
        }
    }
}

fn feed(node: &str, input: &[Leaf], state: &[Leaf], scan: &Scan, vars: &BTreeSet<String>) -> Feed {
    let mut sensors = Vec::new();
    for leaf in input {
        let Some(sensor) = leaf.path.strip_suffix("_msg") else {
            continue;
        };
        if input.iter().any(|field| field.path == sensor)
            && state
                .iter()
                .any(|field| field.path == format!("has_{sensor}"))
            && state
                .iter()
                .any(|field| field.path == format!("{sensor}_at_ms"))
        {
            sensors.push(sensor.to_string());
        }
    }
    if !sensors.is_empty() && input.iter().any(|field| field.path == "now_ms") {
        return Feed::Controller { sensors };
    }

    let inputs = scan
        .calls
        .iter()
        .map(|(action, args)| {
            let inputs = input
                .iter()
                .map(|leaf| (leaf.path.clone(), source(node, leaf, state, args, vars)))
                .collect();
            (action.clone(), inputs)
        })
        .collect();
    Feed::Steps { inputs }
}

/// Rule 5: gives each input of `action` that only the rules after it cover
/// the value that the action passes, when replay can compute it on every step
/// of the trace that runs the node. An unknown input gets the reason if not.
fn compute(
    calls: &StepCalls,
    state_var: &str,
    action: &str,
    picks: &Picks,
    trace: &Trace,
    inputs: &mut [(String, Source)],
) -> std::result::Result<(), String> {
    let steps: Vec<(usize, eval::Got)> = (1..trace.states.len())
        .filter(|&k| trace.action(k) == action)
        .filter(|&k| matches!(power_cut(&trace.states[k - 1], calls.node), Ok(false)))
        .map(|k| {
            let step = eval::Action {
                calls,
                state_var,
                name: action,
                picks,
                prev: &trace.states[k - 1],
                next: &trace.states[k],
            };
            (k, step.input())
        })
        .collect();
    let other_value = format!("the action sets `{state_var}'` to another value here");
    if let Some((k, Err(why))) = steps
        .iter()
        .find(|(_, got)| matches!(got, Err(w) if w == &other_value))
    {
        return Err(format!("step {k}: {why}"));
    }
    for (path, source) in inputs {
        let (Source::State(_, kind) | Source::Unknown(kind, _)) = &*source else {
            continue;
        };
        let values = steps.iter().map(|(k, input)| {
            let value = path
                .split('.')
                .try_fold(input.clone()?, |of, part| eval::field(&of, part))?;
            Ok((*k, fit(&value, "", kind)?))
        });
        match values.collect::<std::result::Result<_, String>>() {
            Ok(values) => *source = Source::Computed(values),
            Err(why) => {
                if let Source::Unknown(_, reason) = source {
                    *reason = format!("{reason}; {why}");
                }
            }
        }
    }
    Ok(())
}

/// Where one input comes from, in an action whose calls pass `args`.
fn source(
    node: &str,
    leaf: &Leaf,
    state: &[Leaf],
    args: &BTreeMap<String, Arg>,
    vars: &BTreeSet<String>,
) -> Source {
    let (top, rest) = leaf.path.split_once('.').unwrap_or((&leaf.path, ""));
    let arg = args.get(top);
    if leaf.path == "now_ms" {
        return Source::NowMs;
    }
    match arg {
        Some(Arg::Lit(value)) if rest.is_empty() => return Source::Const(value.clone()),
        Some(Arg::Name(name, Bound::Nondet)) => {
            return Source::Pick(name.clone(), rest.to_string(), leaf.kind.clone());
        }
        Some(Arg::Name(name, Bound::Free)) if vars.contains(name) => {
            return Source::Var(name.clone(), rest.to_string(), leaf.kind.clone());
        }
        Some(Arg::Name(name, Bound::Shared)) => {
            let why = format!(
                "one step can bind `nondet {name}` more than once, and the trace keeps one pick \
                 per name. Give the bindings different names"
            );
            return Source::Unknown(leaf.kind.clone(), why);
        }
        _ => {}
    }
    if let Some(field) = state
        .iter()
        .find(|field| field.path == leaf.path && same_kind(&field.kind, &leaf.kind))
    {
        return Source::State(field.path.clone(), field.kind.clone());
    }
    let why = match arg {
        Some(Arg::Name(name, Bound::Local)) => format!(
            "`{name}` is a `val`, a parameter or a local definition at the call, not a system \
             variable or a nondet pick"
        ),
        Some(Arg::Name(name, _)) => {
            format!("`{name}` is not a system variable or a nondet pick")
        }
        Some(Arg::Lit(_)) => format!("the step call passes a literal for the record `{top}`"),
        Some(Arg::Expr) => {
            "the step call computes it, it is not a system variable or a nondet pick".to_string()
        }
        Some(Arg::Mixed) => format!("the calls of `{node}::step` pass different values"),
        None => "the step call does not pass it in an inline record".to_string(),
    };
    Source::Unknown(leaf.kind.clone(), why)
}

fn same_kind(a: &LeafType, b: &LeafType) -> bool {
    matches!(
        (a, b),
        (LeafType::Int, LeafType::Int) | (LeafType::Bool, LeafType::Bool)
    )
}

/// The trace variable that holds the node state, and the `State` fields it
/// lacks. First the record that has every field of the node's `State` in
/// every state. Else, for a trace of an older spec whose `State` had fewer
/// fields, the one variable that the system spec declares as the node's
/// `State`, if every field it has of that `State` has the same type.
fn state_var(
    trace: &Trace,
    node: &str,
    leaves: &[Leaf],
    declared: &BTreeSet<String>,
) -> Result<(String, Vec<String>)> {
    let mut candidates = Vec::new();
    for name in trace.states[0].keys() {
        if trace.states.iter().all(|state| {
            state
                .get(name)
                .is_some_and(|value| read_state(value, leaves).is_some())
        }) {
            candidates.push(name.clone());
        }
    }
    if candidates.is_empty() {
        let older: Vec<(&String, Vec<String>)> = declared
            .iter()
            .filter_map(|name| Some((name, lacks(trace, name, leaves)?)))
            .collect();
        if let [(name, missing)] = older.as_slice() {
            return Ok(((*name).clone(), missing.clone()));
        }
        let fields: Vec<&str> = leaves.iter().map(|leaf| leaf.path.as_str()).collect();
        bail!(
            "the trace has no variable with the state of node `{node}` ({} fields: {}). \
             Replay looks for a record with all of these fields, or, for a trace of an \
             older spec, for the one variable that the system spec declares as the node's \
             `State` and that has some of these fields with the same types",
            leaves.len(),
            fields.join(", ")
        );
    }
    // Prefer a variable named after the node (`tank_node` for `tank`). Take
    // any other variable only when it is the only one with this shape.
    let named: Vec<&String> = candidates
        .iter()
        .filter(|name| names_node(name, node))
        .collect();
    let pick = match (named.as_slice(), candidates.as_slice()) {
        ([one], _) => (*one).clone(),
        ([], [one]) => one.clone(),
        _ => {
            let shown = if named.is_empty() {
                candidates.iter().collect::<Vec<_>>()
            } else {
                named
            };
            bail!(
                "the trace has several variables that can hold node `{node}`: {}",
                shown
                    .iter()
                    .map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    };
    Ok((pick, Vec::new()))
}

/// The `State` fields that variable `name` lacks in every state of the
/// trace, when it has at least one and every one it has fits.
fn lacks(trace: &Trace, name: &str, leaves: &[Leaf]) -> Option<Vec<String>> {
    let mut lacks = None;
    for state in &trace.states {
        let value = state.get(name)?;
        if !is_record(value) {
            return None;
        }
        let mut missing = Vec::new();
        for leaf in leaves {
            let parts: Vec<&str> = leaf.path.split('.').collect();
            let mut cur = value;
            let mut found = true;
            for part in &parts[..parts.len() - 1] {
                match cur.get(*part) {
                    None => {
                        found = false;
                        break;
                    }
                    Some(next) if is_record(next) => cur = next,
                    // A non-record parent is a type change, not a missing field.
                    Some(_) => return None,
                }
            }
            if !found || cur.get(parts[parts.len() - 1]).is_none() {
                missing.push(leaf.path.clone());
            } else {
                fit(value, &leaf.path, &leaf.kind).ok()?;
            }
        }
        if missing.is_empty()
            || missing.len() == leaves.len()
            || lacks.as_ref().is_some_and(|m| *m != missing)
        {
            return None;
        }
        lacks = Some(missing);
    }
    lacks
}

/// Whether `value` is an ITF record, not a scalar or a tagged value such as
/// `{"#set": [...]}`.
pub(super) fn is_record(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    let tagged = obj.keys().any(|key| key.starts_with('#'));
    let variant =
        obj.len() == 2 && obj.get("tag").is_some_and(Value::is_string) && obj.contains_key("value");
    !tagged && !variant
}

/// `tank_node`, `tank_state` and `tank` all name node `tank`.
fn names_node(name: &str, node: &str) -> bool {
    let name = identifier(name);
    let stem = name.strip_suffix("node").unwrap_or(&name);
    let stem = stem.strip_suffix("state").unwrap_or(stem);
    stem == identifier(node)
}

/// The output fields with a trace variable, and the output fields without one.
type OutputVars = (Vec<(String, String)>, Vec<String>);

/// Output variables that the system stores, recognized by type and name.
/// Returns the matches and the output fields that have no variable. A name
/// that two variables match equally is an error: replay cannot pick one.
fn output_vars(output: &[Leaf], trace: &Trace) -> Result<OutputVars> {
    let mut found = Vec::new();
    let mut unmatched = Vec::new();
    for leaf in output {
        let short = leaf.path.rsplit('.').next().unwrap_or(&leaf.path);
        let mut candidates: Vec<(u8, &String)> = Vec::new();
        for name in trace.states[0].keys() {
            if !trace.states.iter().all(|state| {
                state
                    .get(name)
                    .is_some_and(|value| value_matches(value, &leaf.kind))
            }) {
                continue;
            }
            let score = output_name_score(name, short);
            if score < 2 {
                candidates.push((score, name));
            }
        }
        candidates.sort();
        match candidates.as_slice() {
            [] => unmatched.push(leaf.path.clone()),
            [(_, name)] => found.push((leaf.path.clone(), (*name).clone())),
            [(a, first), (b, second), ..] if a == b => bail!(
                "output `{}` matches the trace variables `{first}` and `{second}` equally. \
                 Name one of them after the output",
                leaf.path
            ),
            [(_, name), ..] => found.push((leaf.path.clone(), (*name).clone())),
        }
    }
    Ok((found, unmatched))
}

/// 0: the same name. 1: the variable name ends with the output name, on a
/// word boundary (`ctrl_pump` for `pump`, not `preheat` for `heat`). 2: no match.
fn output_name_score(name: &str, output: &str) -> u8 {
    let words = |text: &str| -> Vec<String> {
        text.split('_')
            .filter(|part| !part.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let (name, output) = (words(name), words(output));
    if name == output {
        0
    } else if !output.is_empty() && name.ends_with(&output) {
        1
    } else {
        2
    }
}

fn value_matches(value: &Value, kind: &LeafType) -> bool {
    match kind {
        LeafType::Int => itf::int(value).is_ok(),
        LeafType::Bool => value.as_bool().is_some(),
        LeafType::Enum(variants) => {
            itf::tag(value).is_ok_and(|tag| variants.iter().any(|v| v == tag))
        }
    }
}

fn read_state(value: &Value, leaves: &[Leaf]) -> Option<Vec<Val>> {
    leaves
        .iter()
        .map(|leaf| read_path(value, &leaf.path, &leaf.kind))
        .collect()
}

fn read_path(record: &Value, path: &str, kind: &LeafType) -> Option<Val> {
    fit(record, path, kind).ok()
}

/// The value at `path` in `record` as a `kind`, or why it does not fit.
fn fit(record: &Value, path: &str, kind: &LeafType) -> std::result::Result<Val, String> {
    let mut value = record;
    for part in path.split('.').filter(|part| !part.is_empty()) {
        value = value
            .get(part)
            .ok_or_else(|| format!("it has no field `{part}`"))?;
    }
    match kind {
        LeafType::Int => {
            let n = itf::int(value).map_err(|_| "it is not an int".to_string())?;
            i32::try_from(n)
                .map(Val::Int)
                .map_err(|_| format!("{n} does not fit in a 32-bit int"))
        }
        LeafType::Bool => value
            .as_bool()
            .map(Val::Bool)
            .ok_or_else(|| "it is not a bool".to_string()),
        LeafType::Enum(variants) => {
            let tag = itf::tag(value).map_err(|_| "it is not a sum-type value".to_string())?;
            if variants.iter().any(|variant| variant == tag) {
                Ok(Val::Enum(tag.to_string()))
            } else {
                Err(format!(
                    "`{tag}` is not a variant of the input type ({})",
                    variants.join(", ")
                ))
            }
        }
    }
}

fn controller_inputs(
    sensors: &[String],
    state_var: &str,
    prev: &State,
    next: &State,
) -> Result<Vec<Input>> {
    let now_ms = i32_of(int(var(next, "now_ms")?)?, "now_ms")?;
    // The trace does not record which frames the bench delivered. It can only
    // be derived when the network is quiet.
    if let Ok(net) = var(prev, "net") {
        for list in ["delayed", "held"] {
            if !itf::items(itf::field(net, list)?)?.is_empty() {
                bail!(
                    "the bench holds frames in `net.{list}`, so the controller inputs are unknown"
                );
            }
        }
    }
    if let Ok(faults) = var(prev, "faults") {
        for fault in itf::items(faults)? {
            let kind = itf::tag(fault)?;
            if matches!(kind, "Delay" | "Dup" | "Reorder") {
                bail!("a {kind} fault is on, so the controller inputs are unknown");
            }
        }
    }
    let ctrl = var(next, state_var)?;
    let now = Val::Int(now_ms);
    let mut inputs = Vec::new();
    for sensor in sensors {
        let arrived = itf::boolean(itf::field(ctrl, &format!("has_{sensor}"))?)?
            && itf::int(itf::field(ctrl, &format!("{sensor}_at_ms"))?)? == i64::from(now_ms);
        if arrived {
            let value = i32_of(itf::int(itf::field(ctrl, sensor)?)?, sensor)?;
            inputs.push(controller_input(sensors, &now, Some((sensor, value))));
        }
    }
    inputs.push(controller_input(sensors, &now, None));
    Ok(inputs)
}

fn controller_input(sensors: &[String], now: &Val, level: Option<(&str, i32)>) -> Input {
    let mut input = vec![("now_ms".to_string(), now.clone())];
    for sensor in sensors {
        let value = level
            .filter(|(from, _)| from == sensor)
            .map(|(_, value)| value);
        input.push((format!("{sensor}_msg"), Val::Bool(value.is_some())));
        input.push((sensor.clone(), Val::Int(value.unwrap_or(0))));
    }
    input
}

/// Whether a `Power(<node>)` fault is on in `state`.
fn power_cut(state: &State, node: &str) -> Result<bool> {
    let Ok(faults) = var(state, "faults") else {
        return Ok(false);
    };
    let node = identifier(node);
    for fault in itf::items(faults)? {
        if itf::tag(fault)? == "Power"
            && fault
                .get("value")
                .map(itf::tag)
                .transpose()?
                .is_some_and(|tag| identifier(tag) == node)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn identifier(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Generated code uses 32-bit ints. A trace value outside that range cannot
/// be replayed.
pub fn i32_of(n: i64, what: &str) -> Result<i32> {
    match i32::try_from(n) {
        Ok(n) => Ok(n),
        Err(_) => bail!("`{what}` = {n} does not fit in a 32-bit int"),
    }
}

fn int(value: &Value) -> Result<i64> {
    itf::int(value)
}

fn var<'a>(state: &'a State, name: &str) -> Result<&'a Value> {
    itf::var(state, name)
}

// ---------------------------------------------------------------------------
// System scan: which actions call this node's `step`, and with which literals.
// ---------------------------------------------------------------------------

pub(super) struct Def {
    pub(super) module: String,
    pub(super) qualifier: String,
    pub(super) body: Value,
}

/// The definitions of the system spec, with the scope rules of Quint: a name
/// resolves in its own module, then in the modules it imports with `*`. A
/// `<alias>::<name>` resolves in the module that `alias` names. A same-named
/// definition in another module never captures a call.
#[derive(Default)]
pub(super) struct SystemIr {
    /// The top-level module of the system spec (last in Quint IR).
    main: String,
    pub(super) defs: Vec<Def>,
    own: BTreeMap<(String, String), usize>,
    wildcard: BTreeMap<String, Vec<String>>,
    aliases: BTreeMap<(String, String), String>,
    /// (module, name) of every `var` declaration, so a module `var` is never
    /// shadowed by a wildcard-imported `pure val`.
    vars: BTreeSet<(String, String)>,
    /// (module, name, type) of every `var` declared with a named type, such
    /// as `H::State`.
    var_types: Vec<(String, String, String)>,
    /// (module, name, expression) of every action.
    pub(super) actions: Vec<(String, String, Value)>,
}

/// What the calls of the node's `step` pass for one input field.
#[derive(Clone, Debug, PartialEq)]
enum Arg {
    /// The same literal in every call.
    Lit(Val),
    /// The same bare name in every call, and what binds it there.
    Name(String, Bound),
    /// Another expression.
    Expr,
    /// Calls that disagree.
    Mixed,
}

/// What a name means where `step` is called.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Bound {
    /// A `nondet` binding: the trace records its pick.
    Nondet,
    /// A `nondet` binding of a name that the same step can bind again. The
    /// pick in the trace may be the other one.
    Shared,
    /// A `val`, a local definition or a parameter. It hides a system
    /// variable of the same name.
    Local,
    /// Nothing in scope binds it: a system variable or a top-level name.
    Free,
}

#[derive(Default)]
pub(super) struct Scan {
    actions: BTreeMap<String, bool>,
    /// Actions declared in more than one module.
    duplicate_actions: BTreeSet<String>,
    /// See [`SystemIr::step_picks`].
    pub(super) picks: BTreeMap<String, Picks>,
    /// For each action that calls the node's `step`: what every call in it
    /// passes for each input field. Empty when a call is opaque.
    calls: BTreeMap<String, BTreeMap<String, Arg>>,
}

/// How many `nondet` bindings of each name run in one step, at most. Also,
/// under [`CALLS`], how many calls of the node's `step`.
pub(super) type Picks = BTreeMap<String, usize>;

/// Not a name that a `nondet` can bind.
const CALLS: &str = "step()";

fn join(to: &mut Picks, more: &Picks, count: fn(usize, usize) -> usize) {
    for (name, n) in more {
        let seen = to.entry(name.clone()).or_default();
        *seen = count(*seen, *n);
    }
}

/// The bindings that run when an expression runs.
#[derive(Default)]
struct Runs {
    picks: Picks,
    /// The same for a step that the trace names after an action in it, but
    /// without the calls that this action makes itself.
    named: BTreeMap<String, Picks>,
}

impl Runs {
    /// `self` or `other` runs.
    fn or(&mut self, other: Runs) {
        join(&mut self.picks, &other.picks, usize::max);
        for (action, picks) in other.named {
            join(self.named.entry(action).or_default(), &picks, usize::max);
        }
    }

    /// `self` and `other` run in the same step.
    fn and(&mut self, mut other: Runs) {
        for picks in self.named.values_mut() {
            join(picks, &other.picks, std::ops::Add::add);
        }
        for picks in other.named.values_mut() {
            join(picks, &self.picks, std::ops::Add::add);
        }
        join(&mut self.picks, &other.picks, std::ops::Add::add);
        other.picks.clear();
        self.or(other);
    }
}

/// An expression, and the module it is written in.
type Part<'a> = (&'a str, &'a Value);

/// Counts the calls of the node's `step` that an expression can reach: every
/// branch, and every use of a definition on its own.
pub(super) struct StepCalls<'a> {
    pub(super) ir: &'a SystemIr,
    pub(super) node: &'a str,
    /// Per (module, name). 0 while it is counted, to stop on recursion.
    names: RefCell<BTreeMap<(String, String), usize>>,
}

impl<'a> StepCalls<'a> {
    pub(super) fn new(ir: &'a SystemIr, node: &'a str) -> Self {
        let names = RefCell::default();
        Self { ir, node, names }
    }

    /// The calls in `expr`, written in `module`.
    pub(super) fn of(&self, module: &str, expr: &Value) -> usize {
        let args = expr["args"].as_array().into_iter().flatten();
        let args = args.map(|arg| self.of(module, arg));
        match expr["kind"].as_str() {
            Some("let") => self
                .of(module, &expr["opdef"]["expr"])
                .saturating_add(self.of(module, &expr["expr"])),
            Some("lambda") => self.of(module, &expr["expr"]),
            Some("name" | "app") => {
                args.fold(self.named(module, used_name(expr)), usize::saturating_add)
            }
            _ => 0,
        }
    }

    /// The calls in one use of `name`. For an import that
    /// [`SystemIr::resolve`] does not follow: of every definition with that
    /// name.
    fn named(&self, module: &str, name: &str) -> usize {
        if self.ir.is_node_step(module, name, self.node) {
            return 1;
        }
        let key = (module.to_string(), name.to_string());
        if let Some(count) = self.names.borrow().get(&key) {
            return *count;
        }
        self.names.borrow_mut().insert(key.clone(), 0);
        let short = name.rsplit("::").next().unwrap_or(name);
        let found = self.ir.resolve(module, name);
        let count = self
            .ir
            .own
            .iter()
            .filter(|((_, name), index)| found.map_or(name == short, |found| found == **index))
            .map(|((module, name), index)| {
                if module == self.node && name == "step" {
                    1
                } else {
                    self.of(module, &self.ir.defs[*index].body)
                }
            })
            .fold(0, usize::saturating_add);
        self.names.borrow_mut().insert(key, count);
        count
    }
}

/// What a `name` or an `app` uses.
fn used_name(expr: &Value) -> &str {
    let key = if expr["kind"] == "app" {
        "opcode"
    } else {
        "name"
    };
    expr[key].as_str().unwrap_or_default()
}

/// The calls of the node's `step` in one action.
#[derive(Default)]
struct Calls {
    args: BTreeMap<String, Arg>,
    /// A call whose input is not a record literal: its fields are unknown.
    opaque: bool,
    /// How many calls the walk met.
    met: usize,
}

impl SystemIr {
    fn load(quint: &Quint, spec: &Path) -> Result<Self> {
        let (ir_text, _) = quint.parse_texts(spec)?;
        let ir: Value = serde_json::from_str(&ir_text).context("cannot parse the system IR")?;
        let modules = ir["modules"]
            .as_array()
            .context("the system IR has no modules")?;

        let mut this = Self {
            main: modules
                .last()
                .and_then(|m| m["name"].as_str())
                .unwrap_or_default()
                .to_string(),
            defs: Vec::new(),
            own: BTreeMap::new(),
            wildcard: BTreeMap::new(),
            aliases: BTreeMap::new(),
            vars: BTreeSet::new(),
            var_types: Vec::new(),
            actions: Vec::new(),
        };
        for module in modules {
            let module_name = module["name"].as_str().unwrap_or_default().to_string();
            for decl in module["declarations"].as_array().into_iter().flatten() {
                match decl["kind"].as_str() {
                    Some("import") => {
                        let Some(target) = decl["protoName"].as_str() else {
                            continue;
                        };
                        if let Some(alias) = decl["qualifiedName"].as_str() {
                            this.aliases.insert(
                                (module_name.clone(), alias.to_string()),
                                target.to_string(),
                            );
                        } else if decl["defName"] == "*" {
                            this.wildcard
                                .entry(module_name.clone())
                                .or_default()
                                .push(target.to_string());
                        }
                    }
                    Some("var") => {
                        if let Some(name) = decl["name"].as_str() {
                            this.vars.insert((module_name.clone(), name.to_string()));
                            if let Some(ty) = decl["typeAnnotation"]["name"].as_str() {
                                this.var_types.push((
                                    module_name.clone(),
                                    name.to_string(),
                                    ty.to_string(),
                                ));
                            }
                        }
                    }
                    Some("def") => {
                        let name = decl["name"].as_str().unwrap_or_default().to_string();
                        // Keep the lambda of a parameterized definition: its
                        // parameters hide system variables.
                        let body = decl["expr"].clone();
                        if decl["qualifier"] == "action" {
                            this.actions
                                .push((module_name.clone(), name.clone(), body.clone()));
                        }
                        let index = this.defs.len();
                        this.defs.push(Def {
                            module: module_name.clone(),
                            qualifier: decl["qualifier"].as_str().unwrap_or_default().to_string(),
                            body,
                        });
                        this.own.insert((module_name.clone(), name), index);
                    }
                    _ => {}
                }
            }
        }
        Ok(this)
    }

    /// How many modules declare a variable `name`, if one is in scope in
    /// `module`. A trace holds one variable per name.
    pub(super) fn var_modules(&self, module: &str, name: &str) -> Option<usize> {
        let declares = |module: &str| self.vars.contains(&(module.to_string(), name.to_string()));
        let imported = || self.wildcard.get(module).into_iter().flatten();
        (declares(module) || imported().any(|module| declares(module)))
            .then(|| self.vars.iter().filter(|(_, var)| var == name).count())
    }

    pub(super) fn resolve(&self, module: &str, opcode: &str) -> Option<usize> {
        if let Some((alias, name)) = opcode.split_once("::") {
            let target = self.aliases.get(&(module.to_string(), alias.to_string()))?;
            return self.own.get(&(target.clone(), name.to_string())).copied();
        }
        if let Some(index) = self.own.get(&(module.to_string(), opcode.to_string())) {
            return Some(*index);
        }
        self.wildcard
            .get(module)?
            .iter()
            .find_map(|target| self.own.get(&(target.clone(), opcode.to_string())))
            .copied()
    }

    /// The variables declared as `<alias>::State` of the module `node`.
    fn state_vars(&self, node: &str) -> BTreeSet<String> {
        self.var_types
            .iter()
            .filter(|(module, _, ty)| self.is_node_member(module, ty, node, "State"))
            .map(|(_, name, _)| name.clone())
            .collect()
    }

    /// Whether `name` in `module` is `<alias>::step` of the module `node`.
    pub(super) fn is_node_step(&self, module: &str, name: &str, node: &str) -> bool {
        self.is_node_member(module, name, node, "step")
    }

    /// Whether `name` in `module` is `<alias>::<member>` of the module `node`.
    fn is_node_member(&self, module: &str, name: &str, node: &str, member: &str) -> bool {
        let Some((alias, rest)) = name.split_once("::") else {
            return false;
        };
        rest == member
            && self
                .aliases
                .get(&(module.to_string(), alias.to_string()))
                .is_some_and(|target| target == node)
    }

    fn find_action(&self, start: &str, action: &str) -> Option<(&str, &Value)> {
        let mut seen = BTreeSet::new();
        let mut queue = vec![start];
        while let Some(module) = queue.pop() {
            if !seen.insert(module) {
                continue;
            }
            if let Some((m, _, body)) = self
                .actions
                .iter()
                .find(|(m, name, _)| m == module && name == action)
            {
                return Some((m.as_str(), body));
            }
            if let Some(imports) = self.wildcard.get(module) {
                for target in imports.iter().rev() {
                    queue.push(target.as_str());
                }
            }
        }
        None
    }

    /// Why the system spec may give `var`, the node state, values that the
    /// harness does not: it starts the node from the module's `init` and
    /// changes it only in the module's `step`, on the actions where `steps`
    /// holds. `None` when action `init` sets `var` to `<alias>::init`, and
    /// every action in `taken` sets it to `<alias>::step(var, ...).state`
    /// where the harness steps the node and to `var` where it does not.
    fn other_write(
        &self,
        node: &str,
        var: &str,
        taken: &BTreeSet<&str>,
        steps: impl Fn(&str) -> bool,
    ) -> Option<String> {
        let Some(decl_module) = self
            .var_types
            .iter()
            .find(|(module, name, ty)| {
                name == var && self.is_node_member(module, ty, node, "State")
            })
            .map(|(module, _, _)| module.as_str())
        else {
            return Some(format!("the system spec does not declare `{var}`"));
        };
        let entry = if self.main.is_empty() {
            decl_module
        } else {
            self.main.as_str()
        };
        let writes = |action: &str| {
            let (action_module, body) = self.find_action(entry, action)?;
            let mut writes = Writes::default();
            let mut walk = WriteWalk {
                node,
                var,
                stack: Vec::new(),
                scope: Vec::new(),
                writes: &mut writes,
            };
            self.walk_writes(action_module, body, &mut walk);
            Some(writes)
        };
        let bare = format!("`{var}`");
        let stepped = format!("`<alias>::step({var}, ...).state`");
        match writes("init") {
            None => return Some(format!("module `{entry}` has no action `init`")),
            Some(w) if w.init && !w.kept && !w.stepped && !w.other => {}
            Some(_) => {
                return Some(format!(
                    "action `init` does not set `{var}'` to `<alias>::init` of module `{node}` \
                     alone, as it is, so the new fields may start from other values"
                ));
            }
        }
        for action in taken.iter().filter(|action| **action != "init") {
            let Some(w) = writes(action) else {
                return Some(format!("module `{entry}` has no action `{action}`"));
            };
            if w.init || w.other {
                return Some(format!(
                    "action `{action}` sets `{var}'` to something other than {bare} or \
                     {stepped}, such as a `.with`, a spread or an `if`, so it may change the \
                     new fields outside `step`"
                ));
            }
            if steps(action) && w.kept {
                return Some(format!(
                    "action `{action}` calls the `step` of module `{node}` but also keeps \
                     {bare} as it is, while the logic steps there"
                ));
            }
            if !steps(action) && w.stepped {
                return Some(format!(
                    "action `{action}` sets `{var}'` to {stepped}, but replay does not step \
                     the logic there"
                ));
            }
            if steps(action) && !w.stepped {
                return Some(format!(
                    "action `{action}` does not set `{var}'` to {stepped}, while the logic \
                     steps there"
                ));
            }
            if !steps(action) && !w.kept {
                return Some(format!(
                    "action `{action}` does not keep `{var}'` equal to {bare}, while replay \
                     does not step the logic there"
                ));
            }
        }
        None
    }

    /// Notes every `var' = ...` in `expr`, following the definitions it
    /// names, as [`SystemIr::walk`] does.
    fn walk_writes(&self, module: &str, expr: &Value, walk: &mut WriteWalk) {
        match expr {
            Value::Array(items) => {
                for item in items {
                    self.walk_writes(module, item, walk);
                }
            }
            Value::Object(object) => match object.get("kind").and_then(Value::as_str) {
                Some("let") => {
                    let opdef = &object["opdef"];
                    self.walk_writes(module, opdef, walk);
                    let step = self.is_var_step(module, &opdef["expr"], walk);
                    let name = opdef["name"].as_str().unwrap_or_default().to_string();
                    walk.scope.push((name, step));
                    self.walk_writes(module, &object["expr"], walk);
                    walk.scope.pop();
                }
                Some("lambda") => {
                    let params = object["params"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    for param in params {
                        let name = param["name"].as_str().unwrap_or_default().to_string();
                        walk.scope.push((name, false));
                    }
                    self.walk_writes(module, &object["expr"], walk);
                    walk.scope.truncate(walk.scope.len() - params.len());
                }
                _ => {
                    let opcode = object.get("opcode").and_then(Value::as_str);
                    let args = object.get("args").and_then(Value::as_array);
                    if opcode == Some("assign")
                        && let Some([target, value]) = args.map(Vec::as_slice)
                        && target["name"] == walk.var
                    {
                        self.note_write(module, value, walk);
                    }
                    let name = match opcode {
                        Some(opcode) => Some(opcode),
                        None if object.get("kind").and_then(Value::as_str) == Some("name") => {
                            object.get("name").and_then(Value::as_str)
                        }
                        None => None,
                    };
                    if let Some(name) = name
                        && !walk.scope.iter().any(|(local, _)| local == name)
                        && let Some(index) = self.resolve(module, name)
                        && !walk.stack.contains(&index)
                    {
                        let scope = std::mem::take(&mut walk.scope);
                        walk.stack.push(index);
                        self.walk_writes(&self.defs[index].module, &self.defs[index].body, walk);
                        walk.stack.pop();
                        walk.scope = scope;
                    }
                    for value in object.values() {
                        self.walk_writes(module, value, walk);
                    }
                }
            },
            _ => {}
        }
    }

    /// Sorts one value assigned to the node state variable.
    fn note_write(&self, module: &str, value: &Value, walk: &mut WriteWalk) {
        let name = if value["kind"] == "name" {
            value["name"].as_str()
        } else {
            None
        };
        if name == Some(walk.var) && !walk.local(walk.var) {
            walk.writes.kept = true;
        } else if name.is_some_and(|name| self.is_node_member(module, name, walk.node, "init")) {
            walk.writes.init = true;
        } else if value["kind"] == "app"
            && value["opcode"] == "field"
            && let Some([of, field]) = value["args"].as_array().map(Vec::as_slice)
            && field["value"] == "state"
            && (self.is_var_step(module, of, walk)
                || (of["kind"] == "name"
                    && of["name"].as_str().is_some_and(|name| {
                        walk.scope
                            .iter()
                            .rev()
                            .find(|(local, _)| local == name)
                            .is_some_and(|(_, step)| *step)
                    })))
        {
            walk.writes.stepped = true;
        } else {
            walk.writes.other = true;
        }
    }

    /// Whether `expr` is `<alias>::step(var, ...)` of the node, with the
    /// state variable itself as the state.
    fn is_var_step(&self, module: &str, expr: &Value, walk: &WriteWalk) -> bool {
        expr["kind"] == "app"
            && expr["opcode"]
                .as_str()
                .is_some_and(|opcode| self.is_node_step(module, opcode, walk.node))
            && expr["args"][0]["kind"] == "name"
            && expr["args"][0]["name"] == walk.var
            && !walk.local(walk.var)
    }

    pub(super) fn scan(&self, node: &str) -> Scan {
        let mut scan = Scan::default();
        let step_calls = StepCalls::new(self, node);
        let mut seen_actions = BTreeSet::new();
        for (module, name, body) in &self.actions {
            if !seen_actions.insert(name.clone()) {
                scan.duplicate_actions.insert(name.clone());
            }
            let mut found = false;
            let mut calls = Calls::default();
            let mut walk = Walk {
                node,
                stack: Vec::new(),
                scope: Vec::new(),
                found: &mut found,
                calls: &mut calls,
            };
            self.walk(module, body, &mut walk);
            // The walk does not follow an import by name or of an instance.
            if calls.met != step_calls.of(module, body) {
                found = true;
                calls.opaque = true;
            }
            let entry = scan.actions.entry(name.clone()).or_insert(false);
            *entry |= found;
            if found {
                if calls.opaque {
                    calls.args.clear();
                }
                scan.calls.insert(name.clone(), calls.args);
            }
        }
        scan.picks = self.step_picks(&step_calls);
        for (action, args) in &mut scan.calls {
            for arg in args.values_mut() {
                if let Arg::Name(name, bound @ Bound::Nondet) = arg
                    && scan.picks.get(action).and_then(|picks| picks.get(name)) != Some(&1)
                {
                    *bound = Bound::Shared;
                }
            }
        }
        scan
    }

    /// For each action: the `nondet` bindings that can run in a step that the
    /// trace names after it. These are the ones in the action, but also those
    /// around it and beside it in an `all`: the trace names one action. Also
    /// the calls of the node's `step` around it and beside it.
    fn step_picks(&self, calls: &StepCalls) -> BTreeMap<String, Picks> {
        let mut runs = Runs::default();
        for (module, _, body) in &self.actions {
            runs.or(self.runs((module, body), calls, &mut Vec::new()));
        }
        runs.named
    }

    /// `within`: the expressions around `expr`, to stop on recursion.
    fn runs<'a>(
        &'a self,
        (module, expr): Part<'a>,
        calls: &StepCalls,
        within: &mut Vec<&'a Value>,
    ) -> Runs {
        let mut runs = Runs::default();
        if within.iter().any(|outer| std::ptr::eq(*outer, expr)) {
            return runs;
        }
        within.push(expr);
        let (every, one_of) = self.parts(module, expr);
        let opdef = &expr["opdef"];
        let count = match expr["kind"].as_str() {
            Some("let") if opdef["qualifier"] != "action" => calls.of(module, &opdef["expr"]),
            // `parts` follows actions.
            Some("name" | "app") if one_of.is_empty() => calls.named(module, used_name(expr)),
            _ => 0,
        };
        let mut picks = Picks::new();
        if count > 0 {
            picks.insert(CALLS.to_string(), count);
        }
        if opdef["qualifier"] == "nondet"
            && let Some(name) = opdef["name"].as_str()
        {
            picks.insert(name.to_string(), 1);
        }
        // A `nondet` in a `val` or a `def` can run any number of times, and
        // Quint may keep its pick or the one of the action: count it as two.
        let mut hidden = BTreeSet::new();
        match expr["kind"].as_str() {
            Some("let") if opdef["qualifier"] != "action" => {
                self.nondets(module, &opdef["expr"], &mut Vec::new(), &mut hidden);
            }
            Some("name" | "app") if one_of.is_empty() => {
                self.nondets_of(module, used_name(expr), &mut Vec::new(), &mut hidden);
            }
            _ => {}
        }
        for name in hidden {
            picks.insert(name, 2);
        }
        for part in one_of {
            runs.or(self.runs(part, calls, within));
        }
        for part in every {
            runs.and(self.runs(part, calls, within));
        }
        within.pop();
        runs.and(Runs {
            picks,
            named: BTreeMap::new(),
        });
        for (_, name, body) in &self.actions {
            if std::ptr::eq(body, expr) {
                let mut picks = runs.picks.clone();
                picks.remove(CALLS);
                join(
                    runs.named.entry(name.clone()).or_default(),
                    &picks,
                    usize::max,
                );
            }
        }
        runs
    }

    /// Every name that a `nondet` in `expr` binds, also in the definitions it
    /// uses. `seen`: definitions entered, to stop on recursion.
    fn nondets(
        &self,
        module: &str,
        expr: &Value,
        seen: &mut Vec<usize>,
        to: &mut BTreeSet<String>,
    ) {
        let opdef = &expr["opdef"];
        if opdef["qualifier"] == "nondet"
            && let Some(name) = opdef["name"].as_str()
        {
            to.insert(name.to_string());
        }
        if matches!(expr["kind"].as_str(), Some("name" | "app")) {
            self.nondets_of(module, used_name(expr), seen, to);
        }
        for part in [&opdef["expr"], &expr["expr"]] {
            if part.is_object() {
                self.nondets(module, part, seen, to);
            }
        }
        for arg in expr["args"].as_array().into_iter().flatten() {
            self.nondets(module, arg, seen, to);
        }
    }

    /// [`SystemIr::nondets`] of the definition `name`. For an import that
    /// [`SystemIr::resolve`] does not follow: of every one with that name.
    fn nondets_of(
        &self,
        module: &str,
        name: &str,
        seen: &mut Vec<usize>,
        to: &mut BTreeSet<String>,
    ) {
        let short = name.rsplit("::").next().unwrap_or(name);
        let found = self.resolve(module, name);
        for ((_, own), index) in &self.own {
            if found.map_or(own == short, |found| found == *index) && !seen.contains(index) {
                seen.push(*index);
                let def = &self.defs[*index];
                self.nondets(&def.module, &def.body, seen, to);
            }
        }
    }

    /// The parts of `expr` that can hold an action: those that all run in one
    /// step, and those of which one runs. An action that `expr` names is one
    /// of them.
    fn parts<'a>(&'a self, module: &'a str, expr: &'a Value) -> (Vec<Part<'a>>, Vec<Part<'a>>) {
        let args = expr["args"].as_array().into_iter().flatten();
        let args = args.map(|arg| (module, arg)).collect();
        let name = match expr["kind"].as_str() {
            Some("let") => {
                let (opdef, body) = (&expr["opdef"], (module, &expr["expr"]));
                if opdef["qualifier"] != "action" {
                    return (vec![body], Vec::new());
                }
                // A local action may run more than once.
                let local = (module, &opdef["expr"]);
                return (vec![local, local, body], Vec::new());
            }
            Some("lambda") => return (vec![(module, &expr["expr"])], Vec::new()),
            Some("name" | "app") => used_name(expr),
            _ => "",
        };
        match name {
            "actionAny" => (Vec::new(), args),
            // The condition always runs, then one branch.
            "ite" | "matchVariant" => {
                let mut args: Vec<Part> = args;
                let branches = args.split_off(args.len().min(1));
                (args, branches)
            }
            // These make one step after the other.
            "then" | "reps" | "expect" | "fail" => (Vec::new(), args),
            name => (args, self.actions_named(module, name)),
        }
    }

    /// The bodies of the actions that `name` in `module` may be. For an import
    /// that [`SystemIr::resolve`] does not follow: every action of that name.
    fn actions_named(&self, module: &str, name: &str) -> Vec<Part<'_>> {
        let short = name.rsplit("::").next().unwrap_or(name);
        let target = self.resolve(module, name).map(|i| &self.defs[i].module);
        self.actions
            .iter()
            .filter(|(m, n, _)| n == short && target.is_none_or(|target| target == m))
            .map(|(m, _, body)| (m.as_str(), body))
            .collect()
    }

    /// Resolves a module-level `pure val` with a literal value (`bool`, `int`,
    /// or nullary sum-type variant) — or a nullary variant constructor directly.
    /// Rejects `pure def`, `val` with computed expressions, etc.
    fn pure_val_literal(&self, module: &str, name: &str) -> Option<Val> {
        if self.vars.contains(&(module.to_string(), name.to_string())) {
            return None;
        }
        let index = self.resolve(module, name)?;
        let def = &self.defs[index];
        if let Some(variant) = nullary_variant_expr(&def.body) {
            return Some(variant);
        }
        if def.qualifier != "pureval" {
            return None;
        }
        if let Some(lit) = direct_literal(&def.body) {
            return Some(lit);
        }
        // `pure val MODE = Off` or `pure val MODE = H::Off`: one hop to a variant constructor.
        if def.body["kind"] == "name"
            && let Some(target_name) = def.body["name"].as_str()
            && let Some(v_index) = self.resolve(&def.module, target_name)
        {
            return nullary_variant_expr(&self.defs[v_index].body);
        }
        None
    }

    fn walk(&self, module: &str, expr: &Value, walk: &mut Walk) {
        match expr {
            Value::Array(items) => {
                for item in items {
                    self.walk(module, item, walk);
                }
            }
            Value::Object(object) => match object.get("kind").and_then(Value::as_str) {
                // `nondet x = e; body`, `val x = e; body`: `x` is bound in
                // `body` only.
                Some("let") => {
                    let opdef = &object["opdef"];
                    self.walk(module, opdef, walk);
                    let bound = if opdef["qualifier"] == "nondet" {
                        Bound::Nondet
                    } else {
                        Bound::Local
                    };
                    let name = opdef["name"].as_str().unwrap_or_default().to_string();
                    walk.scope.push((name, bound));
                    self.walk(module, &object["expr"], walk);
                    walk.scope.pop();
                }
                Some("lambda") => {
                    let params = object["params"]
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    for param in params {
                        let name = param["name"].as_str().unwrap_or_default().to_string();
                        walk.scope.push((name, Bound::Local));
                    }
                    self.walk(module, &object["expr"], walk);
                    walk.scope.truncate(walk.scope.len() - params.len());
                }
                _ => {
                    if let Some(opcode) = object.get("opcode").and_then(Value::as_str) {
                        if self.is_node_step(module, opcode, walk.node) {
                            *walk.found = true;
                            walk.calls.met += 1;
                            let args = object.get("args").and_then(Value::as_array);
                            record_call(
                                self,
                                module,
                                args.and_then(|a| a.get(1)),
                                &walk.scope,
                                walk.calls,
                            );
                        } else if let Some(index) = self.resolve(module, opcode)
                            && !walk.stack.contains(&index)
                        {
                            // A definition sees only its own parameters and
                            // the top-level names, not the caller's locals.
                            let scope = std::mem::take(&mut walk.scope);
                            walk.stack.push(index);
                            self.walk(&self.defs[index].module, &self.defs[index].body, walk);
                            walk.stack.pop();
                            walk.scope = scope;
                        }
                    } else if let Some(name) = object.get("name").and_then(Value::as_str) {
                        if self.is_node_step(module, name, walk.node) {
                            // `C::step` passed as a value: its inputs are built elsewhere.
                            *walk.found = true;
                            walk.calls.met += 1;
                            walk.calls.opaque = true;
                        } else if object.get("kind").and_then(Value::as_str) == Some("name")
                            && !walk.scope.iter().any(|(local, _)| local == name)
                            && let Some(index) = self.resolve(module, name)
                            && !walk.stack.contains(&index)
                        {
                            // A reference to a definition, as in `action step = tick`:
                            // the action runs its body, so it calls what the body calls.
                            // A `def` entry such as `val t = ...` only binds `t`.
                            let scope = std::mem::take(&mut walk.scope);
                            walk.stack.push(index);
                            self.walk(&self.defs[index].module, &self.defs[index].body, walk);
                            walk.stack.pop();
                            walk.scope = scope;
                        }
                    }
                    for value in object.values() {
                        self.walk(module, value, walk);
                    }
                }
            },
            _ => {}
        }
    }
}

/// The state of a walk through one action.
struct Walk<'a> {
    node: &'a str,
    /// Definitions entered, to stop on recursion.
    stack: Vec<usize>,
    /// Names bound at this point, innermost last.
    scope: Vec<(String, Bound)>,
    found: &'a mut bool,
    calls: &'a mut Calls,
}

/// The values that one action assigns to the node state variable.
#[derive(Default)]
struct Writes {
    /// `<alias>::init` of the node module.
    init: bool,
    /// The variable itself, unchanged.
    kept: bool,
    /// `<alias>::step(var, ...).state`, directly or through a `val`.
    stepped: bool,
    /// Anything else, such as `r.state.with(...)`.
    other: bool,
}

/// The state of a walk for the writes of the node state variable `var`.
struct WriteWalk<'a> {
    node: &'a str,
    var: &'a str,
    /// Definitions entered, to stop on recursion.
    stack: Vec<usize>,
    /// Names bound at this point, innermost last, and whether each is a
    /// `val` of `<alias>::step(var, ...)`.
    scope: Vec<(String, bool)>,
    writes: &'a mut Writes,
}

impl WriteWalk<'_> {
    /// Whether a `val`, a `nondet` or a parameter binds `name` here.
    fn local(&self, name: &str) -> bool {
        self.scope.iter().any(|(local, _)| local == name)
    }
}

/// Extracts a literal `bool`, `int` (including unary `-` on an int), or nullary
/// `variant("Label", Tup())` directly from a Quint IR expression.
fn direct_literal(expr: &Value) -> Option<Val> {
    match expr["kind"].as_str() {
        Some("bool") => expr["value"].as_bool().map(Val::Bool),
        Some("int") => expr["value"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Val::Int),
        Some("app") if expr["opcode"] == "iuminus" => {
            let args = expr["args"].as_array()?;
            if args.len() == 1 && args[0]["kind"] == "int" {
                let n = args[0]["value"].as_i64()?;
                let neg = n.checked_neg()?;
                return i32::try_from(neg).ok().map(Val::Int);
            }
            None
        }
        Some("app") if expr["opcode"] == "variant" => nullary_variant_expr(expr),
        _ => None,
    }
}

/// Extracts `Val::Enum(label)` from a nullary `variant("Label", Tup())` constructor.
pub(super) fn nullary_variant_expr(expr: &Value) -> Option<Val> {
    if expr["kind"] != "app" || expr["opcode"] != "variant" {
        return None;
    }
    let args = expr["args"].as_array()?;
    if args.len() != 2 || args[0]["kind"] != "str" {
        return None;
    }
    let payload = &args[1];
    let empty_tup = payload["kind"] == "app"
        && payload["opcode"] == "Tup"
        && payload["args"].as_array().is_some_and(Vec::is_empty);
    if !empty_tup {
        return None;
    }
    args[0]["value"]
        .as_str()
        .map(|label| Val::Enum(label.to_string()))
}

/// Notes what one call `<node>::step(state, input)` passes.
fn record_call(
    ir: &SystemIr,
    module: &str,
    input: Option<&Value>,
    scope: &[(String, Bound)],
    calls: &mut Calls,
) {
    let Some(input) = input else {
        calls.opaque = true;
        return;
    };
    if input["opcode"] != "Rec" {
        calls.opaque = true;
        return;
    }
    let args = input["args"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    for pair in args.as_chunks::<2>().0 {
        let Some(field) = pair[0]["value"].as_str() else {
            continue;
        };
        let arg = if let Some(lit) = direct_literal(&pair[1]) {
            Some(Arg::Lit(lit))
        } else if pair[1]["kind"] == "name" {
            pair[1]["name"].as_str().map(|n| {
                let bound = scope
                    .iter()
                    .rev()
                    .find(|(name, _)| name == n)
                    .map_or(Bound::Free, |(_, bound)| *bound);
                if bound == Bound::Free {
                    if let Some(lit) = ir.pure_val_literal(module, n) {
                        Arg::Lit(lit)
                    } else if ir.resolve(module, n).is_some()
                        || (!ir.vars.is_empty() && ir.var_modules(module, n) != Some(1))
                    {
                        Arg::Expr
                    } else {
                        Arg::Name(n.to_string(), Bound::Free)
                    }
                } else {
                    Arg::Name(n.to_string(), bound)
                }
            })
        } else {
            None
        }
        .unwrap_or(Arg::Expr);
        calls
            .args
            .entry(field.to_string())
            .and_modify(|seen| {
                if *seen != arg {
                    *seen = Arg::Mixed;
                }
            })
            .or_insert(arg);
    }
}

#[cfg(test)]
impl SystemIr {
    /// A module `system` with imports (alias, module), variables and
    /// definitions (qualifier, name, body).
    pub(super) fn for_test(
        aliases: &[(&str, &str)],
        vars: &[&str],
        defs: Vec<(&str, &str, Value)>,
    ) -> Self {
        let own = |name: &str| ("system".to_string(), name.to_string());
        let mut ir = Self::default();
        ir.aliases
            .extend(aliases.iter().map(|(a, m)| (own(a), m.to_string())));
        ir.vars.extend(vars.iter().map(|var| own(var)));
        for (qualifier, name, body) in defs {
            if qualifier == "action" {
                ir.actions
                    .push(("system".into(), name.into(), body.clone()));
            }
            ir.own.insert(own(name), ir.defs.len());
            ir.defs.push(Def {
                module: "system".into(),
                qualifier: qualifier.into(),
                body,
            });
        }
        ir
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::harness::LeafType;

    fn leaf(path: &str, kind: LeafType) -> Leaf {
        Leaf {
            path: path.into(),
            kind,
        }
    }

    fn heater_state() -> Vec<Leaf> {
        vec![
            leaf("mode", LeafType::Enum(vec!["Off".into(), "Heating".into()])),
            leaf("temp", LeafType::Int),
        ]
    }

    fn heater_input() -> Vec<Leaf> {
        vec![
            leaf("now_ms", LeafType::Int),
            leaf("has_temp", LeafType::Bool),
            leaf("temp", LeafType::Int),
        ]
    }

    #[test]
    fn feed_comes_from_the_input_and_state_shapes() {
        let controller = feed(
            "controller",
            &[
                leaf("now_ms", LeafType::Int),
                leaf("tank_msg", LeafType::Bool),
                leaf("tank", LeafType::Int),
                leaf("cistern_msg", LeafType::Bool),
                leaf("cistern", LeafType::Int),
            ],
            &[
                leaf("mode", LeafType::Enum(vec!["Off".into(), "On".into()])),
                leaf("has_tank", LeafType::Bool),
                leaf("tank_at_ms", LeafType::Int),
                leaf("tank", LeafType::Int),
                leaf("has_cistern", LeafType::Bool),
                leaf("cistern_at_ms", LeafType::Int),
                leaf("cistern", LeafType::Int),
            ],
            &Scan::default(),
            &BTreeSet::new(),
        );
        assert!(matches!(controller, Feed::Controller { .. }));
    }

    /// The inputs that `feed` gives the action `tick`.
    fn tick_inputs(
        state: &[Leaf],
        args: &[(&str, Arg)],
        vars: &BTreeSet<String>,
    ) -> Vec<(String, Source)> {
        let mut scan = Scan::default();
        scan.calls.insert(
            "tick".into(),
            args.iter()
                .map(|(field, arg)| (field.to_string(), arg.clone()))
                .collect(),
        );
        let Feed::Steps { mut inputs } = feed("heater", &heater_input(), state, &scan, vars) else {
            panic!("heater is not a controller");
        };
        inputs.remove("tick").unwrap()
    }

    #[test]
    fn an_input_comes_from_a_literal_or_the_state_and_is_otherwise_unknown() {
        // `has_temp: true` is a literal in the call. `temp` is stored in the state.
        let has_temp = ("has_temp", Arg::Lit(Val::Bool(true)));
        let inputs = tick_inputs(&heater_state(), &[has_temp], &BTreeSet::new());
        assert!(matches!(inputs[0].1, Source::NowMs));
        assert!(matches!(inputs[1].1, Source::Const(Val::Bool(true))));
        assert!(matches!(inputs[2].1, Source::State(..)));

        // Without the literal, and with no `temp` in the state, nothing is guessed.
        let state = vec![heater_state().remove(0)];
        let inputs = tick_inputs(&state, &[], &BTreeSet::new());
        assert!(matches!(inputs[1].1, Source::Unknown(LeafType::Bool, _)));
        assert!(matches!(inputs[2].1, Source::Unknown(LeafType::Int, _)));
    }

    #[test]
    fn an_input_named_after_a_system_variable_or_a_pick_is_read_from_the_trace() {
        // `{ has_temp: sensor_ok, temp: reading }`: `sensor_ok` is a system
        // variable, `reading` a `nondet` pick of the action.
        let vars = BTreeSet::from(["sensor_ok".to_string(), "reading".to_string()]);
        let state = vec![heater_state().remove(0)];
        let inputs = tick_inputs(
            &state,
            &[
                ("has_temp", Arg::Name("sensor_ok".into(), Bound::Free)),
                ("temp", Arg::Name("reading".into(), Bound::Nondet)),
            ],
            &vars,
        );
        assert!(
            matches!(&inputs[1].1, Source::Var(name, _, LeafType::Bool) if name == "sensor_ok")
        );
        assert!(matches!(&inputs[2].1, Source::Pick(name, _, LeafType::Int) if name == "reading"));

        // A `val` or a parameter that hides the variable is not the variable.
        let inputs = tick_inputs(
            &state,
            &[("has_temp", Arg::Name("sensor_ok".into(), Bound::Local))],
            &vars,
        );
        assert!(matches!(&inputs[1].1, Source::Unknown(LeafType::Bool, _)));
    }

    #[test]
    fn a_literal_that_calls_disagree_on_is_not_a_literal() {
        let mut calls = Calls::default();
        let call = |value: bool| {
            serde_json::json!({
                "opcode": "Rec",
                "args": [{"kind": "str", "value": "has_temp"}, {"kind": "bool", "value": value}]
            })
        };
        let ir = SystemIr::default();
        record_call(&ir, "system", Some(&call(true)), &[], &mut calls);
        record_call(&ir, "system", Some(&call(true)), &[], &mut calls);
        assert_eq!(calls.args["has_temp"], Arg::Lit(Val::Bool(true)));
        record_call(&ir, "system", Some(&call(false)), &[], &mut calls);
        assert_eq!(calls.args["has_temp"], Arg::Mixed);
    }

    #[test]
    fn a_name_is_bound_by_the_innermost_binding_in_scope() {
        let ir = SystemIr::default();
        let call = serde_json::json!({
            "opcode": "Rec",
            "args": [{"kind": "str", "value": "temp"}, {"kind": "name", "name": "t"}]
        });
        let bound = |scope: &[(String, Bound)]| {
            let mut calls = Calls::default();
            record_call(&ir, "system", Some(&call), scope, &mut calls);
            calls.args["temp"].clone()
        };
        assert_eq!(bound(&[]), Arg::Name("t".into(), Bound::Free));
        let scope = [
            ("t".to_string(), Bound::Nondet),
            ("t".to_string(), Bound::Local),
        ];
        assert_eq!(bound(&scope), Arg::Name("t".into(), Bound::Local));
        assert_eq!(bound(&scope[..1]), Arg::Name("t".into(), Bound::Nondet));
    }

    /// `n' = N::step(n, { temp: raw * 2 }).state`, with a trace of two steps.
    /// The exact value wins over the field `temp` of the node state, which
    /// need not hold the input. When one step has a value outside int32, the
    /// rule does not apply to any step and the old sources stay.
    #[test]
    fn a_computed_value_wins_over_the_node_state_and_must_fit_on_every_step() {
        use serde_json::json;
        let name = |name: &str| json!({ "kind": "name", "name": name });
        let text = |value: &str| json!({ "kind": "str", "value": value });
        let app =
            |opcode: &str, args: Value| json!({ "kind": "app", "opcode": opcode, "args": args });
        let two = json!({ "kind": "int", "value": 2 });
        let input = app(
            "Rec",
            json!([text("temp"), app("imul", json!([name("raw"), two]))]),
        );
        let call = app("N::step", json!([name("n"), input]));
        let state = app("field", json!([call, text("state")]));
        let tick = app("assign", json!([name("n"), state]));
        let ir = SystemIr::for_test(
            &[("N", "node")],
            &["n", "raw"],
            vec![("action", "tick", tick)],
        );
        let computed = |raws: [i64; 3], source: Source| {
            let states = raws.iter().map(|raw| {
                json!({ "n": { "temp": 9 }, "raw": raw, "mbt::actionTaken": "tick" })
                    .as_object()
                    .unwrap()
                    .clone()
            });
            let trace = Trace {
                source: None,
                violation: false,
                states: states.collect(),
            };
            let mut inputs = [("temp".to_string(), source)];
            let calls = StepCalls::new(&ir, "node");
            let _ = compute(&calls, "n", "tick", &Picks::new(), &trace, &mut inputs);
            let [(_, source)] = inputs;
            source
        };
        let stored = || Source::State("temp".into(), LeafType::Int);
        let Source::Computed(values) = computed([1, 5, 7], stored()) else {
            panic!("not computed");
        };
        assert_eq!(
            values,
            BTreeMap::from([(1, Val::Int(2)), (2, Val::Int(10))])
        );
        let big = 1 << 30;
        assert!(matches!(computed([1, big, 7], stored()), Source::State(..)));
        let unknown = Source::Unknown(LeafType::Int, "old reason".into());
        let Source::Unknown(_, why) = computed([1, big, 7], unknown) else {
            panic!("computed");
        };
        assert!(why.starts_with("old reason; "), "{why}");
        assert!(why.contains("32-bit"), "{why}");
        // A literal, a pick, a variable or the time stays what it was.
        let read = computed([1, 5, 7], Source::Const(Val::Int(3)));
        assert!(matches!(read, Source::Const(Val::Int(3))));
        assert!(matches!(computed([1, 5, 7], Source::NowMs), Source::NowMs));
    }

    /// A binding of the guard: `door` from a variable, `cmd` from a pick.
    fn guard(action: &str) -> Binding {
        let kind =
            |variants: &[&str]| LeafType::Enum(variants.iter().map(|v| v.to_string()).collect());
        let inputs = vec![
            ("now_ms".to_string(), Source::NowMs),
            (
                "door".to_string(),
                Source::Var("door".into(), String::new(), kind(&["Open", "Closed"])),
            ),
            (
                "cmd".to_string(),
                Source::Pick("cmd".into(), String::new(), kind(&["Run", "Halt"])),
            ),
        ];
        Binding {
            state_var: "guard".to_string(),
            missing: Vec::new(),
            outputs: Vec::new(),
            unmatched: Vec::new(),
            unknown: Vec::new(),
            node: "guard".to_string(),
            feed: Feed::Steps {
                inputs: BTreeMap::from([(action.to_string(), inputs)]),
            },
            action_steps: BTreeMap::from([(action.to_string(), true)]),
        }
    }

    fn guard_state(door: &str, cmd: &str) -> State {
        serde_json::json!({
            "now_ms": {"#bigint": "100"},
            "guard": {"mode": {"tag": "Stopped", "value": {"#tup": []}}},
            "door": {"tag": door, "value": {"#tup": []}},
            "mbt::nondetPicks": {
                "cmd": {"tag": "Some", "value": {"tag": cmd, "value": {"#tup": []}}}
            }
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn a_variable_is_read_before_the_step_also_on_step_1() {
        // State 0 holds the door before the first step; the step closes it.
        let (prev, next) = (guard_state("Open", "Run"), guard_state("Closed", "Run"));
        let inputs = guard("tick").inputs(1, "tick", &prev, &next, 0).unwrap();
        assert_eq!(inputs[0][1], ("door".to_string(), Val::Enum("Open".into())));
        assert_eq!(inputs[0][2], ("cmd".to_string(), Val::Enum("Run".into())));
    }

    #[test]
    fn a_pick_or_variable_that_does_not_fit_has_no_verdict_and_says_why() {
        let prev = guard_state("Open", "Run");
        let err = guard("tick")
            .inputs(1, "tick", &prev, &guard_state("Open", "Jog"), 0)
            .unwrap_err();
        assert_eq!(crate::exit::code(&err), crate::exit::Code::NoVerdict);
        let text = format!("{err:#}");
        for part in [
            "node `guard`",
            "input `cmd`",
            "action `tick`",
            "`Jog` is not a variant",
            "Run, Halt",
        ] {
            assert!(text.contains(part), "{text}");
        }

        let mut next = guard_state("Open", "Run");
        next.remove("mbt::nondetPicks");
        let err = guard("tick")
            .inputs(1, "tick", &prev, &next, 0)
            .unwrap_err();
        assert_eq!(crate::exit::code(&err), crate::exit::Code::NoVerdict);

        let mut prev = guard_state("Open", "Run");
        prev.insert("door".into(), serde_json::json!({"#bigint": "1"}));
        let err = guard("tick")
            .inputs(1, "tick", &prev, &next.clone(), 0)
            .unwrap_err();
        assert_eq!(crate::exit::code(&err), crate::exit::Code::NoVerdict);
        assert!(format!("{err:#}").contains("input `door`"), "{err:#}");
    }

    #[test]
    fn values_that_do_not_fit_say_why() {
        let big = serde_json::json!({"#bigint": "4294967296"});
        assert!(
            fit(&big, "", &LeafType::Int)
                .unwrap_err()
                .contains("32-bit")
        );
        assert!(
            fit(&big, "", &LeafType::Bool)
                .unwrap_err()
                .contains("not a bool")
        );
        let record = serde_json::json!({"a": true});
        assert!(
            fit(&record, "b", &LeafType::Bool)
                .unwrap_err()
                .contains("no field `b`")
        );
        assert_eq!(fit(&record, "a", &LeafType::Bool), Ok(Val::Bool(true)));
    }

    #[test]
    fn output_names_match_on_word_boundaries() {
        assert_eq!(output_name_score("heat", "heat"), 0);
        assert_eq!(output_name_score("ctrl_pump", "pump"), 1);
        assert_eq!(output_name_score("level", "pump"), 2);
        // A longer word that merely ends with the output name is another thing.
        assert_eq!(output_name_score("preheat", "heat"), 2);
        assert_eq!(output_name_score("pre_heat", "heat"), 1);
    }

    #[test]
    fn a_state_variable_is_named_after_its_node() {
        assert!(names_node("tank_node", "tank"));
        assert!(names_node("heater", "heater"));
        assert!(!names_node("controller_prev", "controller"));
    }

    #[test]
    fn a_same_named_definition_in_another_module_does_not_capture_a_call() {
        let ir = SystemIr {
            defs: vec![
                Def {
                    module: "other".into(),
                    qualifier: "def".into(),
                    body: Value::Null,
                },
                Def {
                    module: "system".into(),
                    qualifier: "def".into(),
                    body: Value::Null,
                },
            ],
            own: BTreeMap::from([
                (("other".to_string(), "helper".to_string()), 0),
                (("system".to_string(), "helper".to_string()), 1),
            ]),
            wildcard: BTreeMap::new(),
            aliases: BTreeMap::new(),
            vars: BTreeSet::new(),
            var_types: Vec::new(),
            actions: Vec::new(),
            ..SystemIr::default()
        };
        assert_eq!(ir.resolve("system", "helper"), Some(1));
        // A module that does not define or import `helper` finds nothing.
        assert_eq!(ir.resolve("third", "helper"), None);
    }

    /// The trace names one action and keeps one pick per `nondet` name. The
    /// parts of an `all` share a step, the branches of an `any` do not.
    #[test]
    fn a_step_binds_a_name_around_an_action_and_beside_it() {
        let name = |name: &str| serde_json::json!({ "kind": "name", "name": name });
        let app = |opcode: &str, args: &[Value]| serde_json::json!({ "kind": "app", "opcode": opcode, "args": args });
        let pick = |body: Value| {
            serde_json::json!({
                "kind": "let",
                "opdef": { "kind": "def", "qualifier": "nondet", "name": "p", "expr": name("Bool") },
                "expr": body,
            })
        };
        let all = |args: &[Value]| app("actionAll", args);
        let any = |args: &[Value]| app("actionAny", args);
        let tick = || name("tick");
        for (step, count) in [
            (tick(), 1),
            (any(&[tick(), name("gust")]), 1),
            (app("then", &[tick(), name("gust")]), 1),
            (pick(any(&[tick()])), 2),
            (any(&[all(&[tick(), name("gust")])]), 2),
            (all(&[name("gust"), any(&[tick(), name("idle")])]), 2),
            (any(&[tick(), all(&[tick(), name("gust")])]), 2),
            // `W::gust` comes from an import that replay does not follow.
            (all(&[tick(), name("W::gust")]), 2),
            (app("with_gust", &[tick()]), 2),
            (all(&[tick(), name("idle")]), 1),
        ] {
            let with_gust = serde_json::json!({
                "kind": "lambda", "params": [{ "name": "act" }],
                "expr": all(&[name("act"), name("gust")]),
            });
            let mut ir = SystemIr::default();
            for (name, body) in [
                ("tick", pick(any(&[]))),
                ("gust", pick(any(&[]))),
                ("idle", any(&[])),
                ("with_gust", with_gust),
                ("step", step.clone()),
            ] {
                ir.actions.push(("system".into(), name.into(), body));
            }
            assert_eq!(ir.scan("node").picks["tick"]["p"], count, "{step}");
        }
    }

    /// The calls of `step` in the named action are its own. One around it or
    /// beside it is not, also in a definition that an import hides.
    #[test]
    fn a_step_call_around_an_action_or_beside_it_counts() {
        use serde_json::json;
        let name = |name: &str| json!({ "kind": "name", "name": name });
        let app =
            |opcode: &str, args: &[Value]| json!({ "kind": "app", "opcode": opcode, "args": args });
        let all = |args: &[Value]| app("actionAll", args);
        let around = json!({
            "kind": "let",
            "opdef": { "kind": "def", "qualifier": "val", "name": "r", "expr": name("ask") },
            "expr": app("actionAny", &[name("tick")]),
        });
        for (step, beside) in [
            (name("tick"), None),
            (app("actionAny", &[name("tick"), name("look")]), None),
            (all(&[name("tick"), name("idle")]), None),
            (all(&[name("tick"), name("look")]), Some(&1)),
            (
                all(&[name("tick"), app("eq", &[name("W::ask"), name("x")])]),
                Some(&1),
            ),
            (around, Some(&1)),
        ] {
            let ir = SystemIr::for_test(
                &[("N", "node")],
                &["x"],
                vec![
                    ("val", "ask", app("N::step", &[name("x"), name("x")])),
                    ("action", "tick", app("assign", &[name("x"), name("ask")])),
                    ("action", "look", app("eq", &[name("x"), name("ask")])),
                    ("action", "idle", all(&[])),
                    ("action", "step", step.clone()),
                ],
            );
            assert_eq!(ir.scan("node").picks["tick"].get(CALLS), beside, "{step}");
        }
    }

    /// `action step = tick` calls what `tick` calls. A `val t` whose name
    /// matches the top-level `t` only binds a name: it does not run `t`.
    #[test]
    fn a_bare_name_runs_its_definition_but_a_binding_of_the_same_name_does_not() {
        let call = serde_json::json!({
            "kind": "app", "opcode": "N::step",
            "args": [{ "kind": "name", "name": "n" }, { "kind": "name", "name": "i" }],
        });
        let ir = |action: Value| SystemIr {
            defs: vec![
                Def {
                    module: "system".into(),
                    qualifier: "action".into(),
                    body: call.clone(),
                },
                Def {
                    module: "system".into(),
                    qualifier: "action".into(),
                    body: Value::Null,
                },
            ],
            own: BTreeMap::from([
                (("system".to_string(), "tick".to_string()), 0),
                (("system".to_string(), "t".to_string()), 0),
                (("system".to_string(), "other".to_string()), 1),
            ]),
            wildcard: BTreeMap::new(),
            aliases: BTreeMap::from([(
                ("system".to_string(), "N".to_string()),
                "node".to_string(),
            )]),
            vars: BTreeSet::new(),
            var_types: Vec::new(),
            actions: vec![("system".into(), "step".into(), action)],
            ..SystemIr::default()
        };
        let calls = |action: Value| ir(action).scan("node").actions["step"];
        assert!(calls(serde_json::json!({ "kind": "name", "name": "tick" })));
        assert!(!calls(serde_json::json!({
            "kind": "let",
            "opdef": {
                "kind": "def", "name": "t", "qualifier": "val",
                "expr": { "kind": "int", "value": 100 },
            },
            "expr": { "kind": "name", "name": "other" },
        })));
    }

    #[test]
    fn binds_literal_pure_val_constants_and_leaves_expressions_or_shadowed_unbound() {
        let ir = SystemIr {
            defs: vec![
                Def {
                    module: "system".into(),
                    qualifier: "pureval".into(),
                    body: serde_json::json!({ "kind": "bool", "value": true }),
                },
                Def {
                    module: "system".into(),
                    qualifier: "pureval".into(),
                    body: serde_json::json!({
                        "kind": "app",
                        "opcode": "iuminus",
                        "args": [{ "kind": "int", "value": 100 }]
                    }),
                },
                Def {
                    module: "system".into(),
                    qualifier: "pureval".into(),
                    body: serde_json::json!({
                        "kind": "app",
                        "opcode": "iadd",
                        "args": [
                            { "kind": "int", "value": 1 },
                            { "kind": "int", "value": 2 }
                        ]
                    }),
                },
                Def {
                    module: "system".into(),
                    qualifier: "puredef".into(),
                    body: serde_json::json!({ "kind": "int", "value": 5 }),
                },
                Def {
                    module: "node".into(),
                    qualifier: "val".into(),
                    body: serde_json::json!({
                        "kind": "app",
                        "opcode": "variant",
                        "args": [
                            { "kind": "str", "value": "Off" },
                            { "kind": "app", "opcode": "Tup", "args": [] }
                        ]
                    }),
                },
                Def {
                    module: "system".into(),
                    qualifier: "pureval".into(),
                    body: serde_json::json!({ "kind": "name", "name": "N::Off" }),
                },
            ],
            own: BTreeMap::from([
                (("system".into(), "FLAG".into()), 0),
                (("system".into(), "DETACHED".into()), 1),
                (("system".into(), "COMPUTED".into()), 2),
                (("system".into(), "HELPER".into()), 3),
                (("node".into(), "Off".into()), 4),
                (("system".into(), "DEFAULT_MODE".into()), 5),
            ]),
            wildcard: BTreeMap::new(),
            aliases: BTreeMap::from([(("system".into(), "N".into()), "node".into())]),
            vars: BTreeSet::new(),
            var_types: Vec::new(),
            actions: Vec::new(),
            ..SystemIr::default()
        };

        assert_eq!(ir.pure_val_literal("system", "FLAG"), Some(Val::Bool(true)));
        assert_eq!(
            ir.pure_val_literal("system", "DETACHED"),
            Some(Val::Int(-100))
        );
        assert_eq!(
            ir.pure_val_literal("system", "DEFAULT_MODE"),
            Some(Val::Enum("Off".into()))
        );
        // Computed expressions and `pure def` stay unbound (exit 3).
        assert_eq!(ir.pure_val_literal("system", "COMPUTED"), None);
        assert_eq!(ir.pure_val_literal("system", "HELPER"), None);

        // Local shadowing (`val` or parameter) must NOT resolve to the module constant.
        let mut calls = Calls::default();
        let rec = serde_json::json!({
            "kind": "app",
            "opcode": "Rec",
            "args": [
                { "kind": "str", "value": "a" },
                { "kind": "name", "name": "FLAG" },
                { "kind": "str", "value": "b" },
                { "kind": "name", "name": "DETACHED" }
            ]
        });
        record_call(
            &ir,
            "system",
            Some(&rec),
            &[("FLAG".to_string(), Bound::Local)],
            &mut calls,
        );
        assert_eq!(
            calls.args.get("a"),
            Some(&Arg::Name("FLAG".into(), Bound::Local))
        );
        assert_eq!(calls.args.get("b"), Some(&Arg::Lit(Val::Int(-100))));
    }

    /// Replay follows the state fields a trace lacks only when the system
    /// spec starts the node from `H::init` and changes it only to
    /// `H::step(n, ...).state`, where the logic steps.
    #[test]
    fn only_init_and_step_may_write_the_node_state() {
        use serde_json::json;
        let name = |name: &str| json!({ "kind": "name", "name": name });
        let app = |opcode: &str, args: Vec<Value>| json!({ "kind": "app", "opcode": opcode, "args": args });
        let assign = |value: Value| app("assign", vec![name("n"), value]);
        let state_of = |of: Value| {
            app(
                "field",
                vec![of, json!({ "kind": "str", "value": "state" })],
            )
        };
        let step = |of: Value| app("H::step", vec![of, name("i")]);
        let with = |of: Value| {
            app(
                "with",
                vec![
                    of,
                    json!({ "kind": "str", "value": "on" }),
                    json!({ "kind": "bool", "value": true }),
                ],
            )
        };
        let via_val = |of: Value, then: Value| {
            json!({
                "kind": "let",
                "opdef": { "kind": "def", "name": "r", "qualifier": "val", "expr": of },
                "expr": then,
            })
        };
        let check = |init: Value, tick: Value| {
            let ir = SystemIr {
                aliases: BTreeMap::from([(("system".into(), "H".into()), "node".into())]),
                var_types: vec![("system".into(), "n".into(), "H::State".into())],
                actions: vec![
                    ("system".into(), "init".into(), init),
                    ("system".into(), "tick".into(), tick),
                ],
                ..SystemIr::default()
            };
            ir.other_write("node", "n", &BTreeSet::from(["tick"]), |a| a == "tick")
        };
        let init = || assign(name("H::init"));
        let stepped = || via_val(step(name("n")), assign(state_of(name("r"))));

        assert_eq!(check(init(), stepped()), None);
        assert_eq!(check(init(), assign(state_of(step(name("n"))))), None);

        let why = check(assign(with(name("H::init"))), stepped()).unwrap();
        assert!(why.contains("action `init`"), "{why}");
        for tick in [
            via_val(step(name("n")), assign(with(state_of(name("r"))))),
            via_val(step(with(name("n"))), assign(state_of(name("r")))),
            assign(app(
                "ite",
                vec![name("c"), state_of(step(name("n"))), name("n")],
            )),
        ] {
            let why = check(init(), tick).unwrap();
            assert!(why.contains("something other than"), "{why}");
        }
        let why = check(init(), via_val(step(name("n")), assign(name("n")))).unwrap();
        assert!(why.contains("keeps"), "{why}");
        // An action with no recognized write to `n'` fails closed.
        let why = check(init(), json!({ "kind": "bool", "value": true })).unwrap();
        assert!(why.contains("does not set `n'`"), "{why}");
        let ir = SystemIr {
            main: "system".into(),
            wildcard: BTreeMap::from([("system".into(), vec!["common".into()])]),
            aliases: BTreeMap::from([
                (("system".into(), "H".into()), "node".into()),
                (("common".into(), "H".into()), "node".into()),
            ]),
            var_types: vec![("common".into(), "n".into(), "H::State".into())],
            actions: vec![
                ("system".into(), "init".into(), init()),
                ("system".into(), "tick".into(), stepped()),
                ("common".into(), "idle".into(), assign(name("n"))),
                (
                    "common".into(),
                    "noop".into(),
                    json!({ "kind": "bool", "value": true }),
                ),
            ],
            ..SystemIr::default()
        };
        assert_eq!(
            ir.other_write("node", "n", &BTreeSet::from(["tick", "idle"]), |a| a
                == "tick"),
            None
        );
        let why = ir
            .other_write("node", "n", &BTreeSet::from(["noop"]), |a| a == "tick")
            .unwrap();
        assert!(why.contains("does not keep `n'`"), "{why}");
    }

    #[test]
    fn lacks_rejects_a_non_record_parent_for_nested_fields() {
        let trace = |cfg: Value| Trace {
            source: None,
            violation: false,
            states: vec![
                serde_json::json!({
                    "n": {
                        "mode": {"tag": "Off", "value": {"#tup": []}},
                        "cfg": cfg,
                    }
                })
                .as_object()
                .unwrap()
                .clone(),
            ],
        };
        let leaves = vec![
            leaf("mode", LeafType::Enum(vec!["Off".into()])),
            leaf("cfg.a", LeafType::Int),
            leaf("cfg.b", LeafType::Int),
        ];
        // A nested record that lacks `b` reports `cfg.b` as missing.
        assert_eq!(
            lacks(
                &trace(serde_json::json!({"a": {"#bigint": "1"}})),
                "n",
                &leaves
            ),
            Some(vec!["cfg.b".to_string()])
        );
        // A scalar or variant where a nested record is expected is a type conflict.
        assert_eq!(
            lacks(&trace(serde_json::json!({"#bigint": "1"})), "n", &leaves),
            None
        );
        assert_eq!(
            lacks(
                &trace(serde_json::json!({"tag": "A", "value": {"#tup": []}})),
                "n",
                &leaves
            ),
            None
        );
        assert_eq!(lacks(&trace(serde_json::json!(true)), "n", &leaves), None);
    }

    fn power_states(node: &str) -> Vec<State> {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/power_faults.itf.json"
        );
        let text = std::fs::read_to_string(path).unwrap();
        let fixture: Value = serde_json::from_str(&text).unwrap();
        fixture["states"][node]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_object().unwrap().clone())
            .collect()
    }

    fn dummy(node: &str) -> Binding {
        Binding {
            state_var: "plant".to_string(),
            missing: Vec::new(),
            outputs: Vec::new(),
            unmatched: Vec::new(),
            unknown: Vec::new(),
            node: node.to_string(),
            feed: Feed::Steps {
                inputs: BTreeMap::new(),
            },
            action_steps: BTreeMap::from([("tick".into(), true), ("fault_off".into(), false)]),
        }
    }

    #[test]
    fn a_power_cut_skips_the_node_and_power_back_has_no_verdict() {
        for (node, other) in [("tank", "cistern"), ("cistern", "tank")] {
            let states = power_states(node);
            let (cut, later, back) = (&states[0], &states[1], &states[2]);
            assert!(
                dummy(node)
                    .inputs(1, "tick", cut, later, 0)
                    .unwrap()
                    .is_empty(),
                "{node}"
            );
            assert_eq!(
                dummy(other).inputs(1, "tick", cut, later, 0).unwrap().len(),
                1,
                "{node}"
            );
            let err = dummy(node)
                .inputs(1, "fault_off", later, back, 0)
                .unwrap_err();
            assert_eq!(crate::exit::code(&err), crate::exit::Code::NoVerdict);
        }
    }

    #[test]
    fn compute_rejects_action_that_does_not_store_step_result_even_with_literal_inputs() {
        use serde_json::json;
        let step_call = json!({
            "kind": "app",
            "opcode": "H::step",
            "args": [
                { "kind": "name", "name": "n" },
                { "kind": "app", "opcode": "Rec", "args": [
                    { "kind": "str", "value": "temp" },
                    { "kind": "int", "value": 42 },
                ] }
            ]
        });
        // `val r = H::step(n, { temp: 42 }); n' = n` (never stores `r.state`).
        let tick_body = json!({
            "kind": "let",
            "opdef": { "kind": "def", "qualifier": "val", "name": "r", "expr": step_call },
            "expr": {
                "kind": "app",
                "opcode": "assign",
                "args": [
                    { "kind": "name", "name": "n" },
                    { "kind": "name", "name": "n" },
                ]
            }
        });
        let ir = SystemIr::for_test(
            &[("H", "heater")],
            &["n"],
            vec![("action", "tick", tick_body)],
        );
        let calls = StepCalls::new(&ir, "heater");
        let trace = Trace {
            source: None,
            violation: true,
            states: vec![
                json!({ "mbt::actionTaken": "init", "n": { "mode": "Off" } })
                    .as_object()
                    .unwrap()
                    .clone(),
                json!({ "mbt::actionTaken": "tick", "n": { "mode": "Off" } })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
        };
        let mut inputs = vec![("temp".to_string(), Source::Const(Val::Int(42)))];
        let err = compute(&calls, "n", "tick", &Picks::new(), &trace, &mut inputs).unwrap_err();
        assert!(err.contains("sets `n'` to another value"), "{err}");
    }

    #[test]
    fn non_literal_pure_val_in_other_module_does_not_bind_to_system_variable() {
        use serde_json::json;
        let mut ir = SystemIr::for_test(&[], &["limit"], vec![]);
        ir.aliases
            .insert(("wrap".into(), "N".into()), "node".into());
        let computed_limit = json!({
            "kind": "app",
            "opcode": "iadd",
            "args": [{ "kind": "int", "value": 1 }, { "kind": "int", "value": 2 }]
        });
        ir.own
            .insert(("wrap".into(), "limit".into()), ir.defs.len());
        ir.defs.push(Def {
            module: "wrap".into(),
            qualifier: "pureval".into(),
            body: computed_limit,
        });
        let input = json!({
            "kind": "app",
            "opcode": "Rec",
            "args": [
                { "kind": "str", "value": "a" },
                { "kind": "name", "name": "limit" },
            ]
        });
        let mut calls = Calls::default();
        record_call(&ir, "wrap", Some(&input), &[], &mut calls);
        assert_eq!(calls.args.get("a"), Some(&Arg::Expr));
    }

    #[test]
    fn duplicate_action_names_across_modules_are_flagged_by_scan() {
        use serde_json::json;
        let mut ir = SystemIr::for_test(&[("N", "node")], &["n"], vec![]);
        let body = json!({ "kind": "bool", "value": true });
        ir.actions
            .push(("mod_a".into(), "tick".into(), body.clone()));
        ir.actions.push(("mod_b".into(), "tick".into(), body));
        let scan = ir.scan("node");
        assert!(scan.duplicate_actions.contains("tick"));
    }
}
