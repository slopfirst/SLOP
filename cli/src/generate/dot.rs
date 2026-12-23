//! Writes Graphviz DOT diagrams: one per node, from the changes of `mode` in
//! `step`, and one of the system, with the nodes of `slop.toml` and the frame
//! routes of the system spec.
//!
//! A node diagram has one box per `mode` value and one edge per change of
//! `mode`. Each edge carries its guard. The guard comes from a partial
//! evaluation of `step` for each source mode: `s.mode` is that mode, every
//! `match` and `if` on a known mode folds, and the `if` and `match` that are
//! left on the way to the new `mode` give the guard. Boolean `val`s expand,
//! so the label shows the rule itself. Other names stay as they are.
//!
//! Diagrams are not an `Emitter`: they are not files of a target's project,
//! and git does not track them.
//!
//! Box ids are stable: `<node>-state-<index of the mode value>`, the number
//! that `state_id` returns and STATE messages carry.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::rc::Rc;

use anyhow::{Context, Result, bail};

use super::model::{Arith, Cmp, Expr, Kind, Module, Ty};
use crate::config::{Lang, Manifest, Target};
use serde_json::Value as JsonValue;

/// The diagram of one node.
pub fn node(module: &Module, node: &str, banner: &str) -> Result<String> {
    let machine = Machine::read(module)?;
    let mode_enum = &module.enums[machine.mode_enum];
    let mut out = String::new();
    let _ = writeln!(out, "{banner}");
    let _ = writeln!(out, "digraph {} {{", quote(node));
    let _ = writeln!(
        out,
        "  graph [id={}, label={}, labelloc=t, rankdir=LR];",
        quote(node),
        quote(node)
    );
    let _ = writeln!(out, "  node [shape=box, style=rounded];");
    let _ = writeln!(out, "  edge [fontsize=10];");
    let _ = writeln!(
        out,
        "  init [id={}, shape=point, label=\"\"];",
        quote(&format!("{node}-init"))
    );
    for (index, variant) in mode_enum.variants.iter().enumerate() {
        let _ = writeln!(
            out,
            "  s{index} [id={}, label={}];",
            quote(&format!("{node}-state-{index}")),
            quote(variant)
        );
    }
    let _ = writeln!(
        out,
        "  init -> s{} [id={}];",
        machine.init,
        quote(&format!("{node}-init-edge"))
    );
    for ((from, to), guard) in &machine.edges {
        let _ = writeln!(
            out,
            "  s{from} -> s{to} [id={}, label=\"{}\"];",
            quote(&format!("{node}-edge-{from}-{to}")),
            label(guard)
        );
    }
    if !machine.constants.is_empty() {
        let mut text = String::new();
        for line in &machine.constants {
            text.push_str(&escape(line));
            text.push_str("\\l");
        }
        let _ = writeln!(
            out,
            "  constants [id={}, shape=note, style=\"\", label=\"{text}\"];",
            quote(&format!("{node}-constants"))
        );
    }
    out.push_str("}\n");
    Ok(out)
}

/// Message types of version 0, from the ESP-NOW network table in AGENTS.md.
/// A route still comes from the spec: these are only the names and ids of the
/// message types that the version 0 network defines. A new system changes
/// only the frame records in its system spec, not a table in the generator.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Msg {
    id: Option<u8>,
    name: String,
}

impl Msg {
    fn v0(id: u8, name: &str) -> Self {
        Self {
            id: Some(id),
            name: name.to_string(),
        }
    }

    fn hello() -> Self {
        Self::v0(4, "HELLO")
    }

    fn state() -> Self {
        Self::v0(5, "STATE")
    }

    fn label(&self) -> String {
        match self.id {
            Some(id) => format!("{id} {}", self.name),
            None => self.name.clone(),
        }
    }
}

/// One frame route from the system spec: sender, message type and final
/// receiver. The bench is the final receiver when it consumes the frame.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Route {
    from: String,
    msg: Msg,
    to: String,
}

struct Def<'a> {
    module: String,
    name: String,
    params: Vec<String>,
    body: &'a JsonValue,
}

/// Reads the frame routes from the IR of the system spec.
///
/// A frame is a record with `src`, `dst` and `typ` fields. Its endpoints and
/// message may be constants, or parameters of a pure definition. We follow
/// calls with constant arguments, so `level_frames(Tank, ...)` gives a route
/// from `tank` even though `src` is a parameter inside `level_frames`.
/// A route to a name that is not a node of `slop.toml` is ignored.
fn routes(ir: &JsonValue, manifest: &Manifest) -> BTreeSet<Route> {
    let mut found = BTreeSet::new();
    let Some(modules) = ir["modules"].as_array() else {
        return found;
    };
    let Some(main) = modules.last() else {
        return found;
    };

    let mut defs: Vec<Def<'_>> = Vec::new();
    let mut by_name: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut variants: BTreeSet<String> = BTreeSet::new();
    for module in modules {
        let module_name = module["name"].as_str().unwrap_or_default();
        for decl in module["declarations"].as_array().into_iter().flatten() {
            if decl["kind"] == "typedef" && decl["type"]["kind"] == "sum" {
                for field in decl["type"]["fields"]["fields"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if let Some(name) = field["fieldName"].as_str() {
                        variants.insert(name.to_string());
                    }
                }
            }
            if decl["kind"] != "def" {
                continue;
            }
            let name = decl["name"].as_str().unwrap_or_default();
            let expr = &decl["expr"];
            if expr["kind"] == "app" && expr["opcode"] == "variant" {
                variants.insert(name.to_string());
                continue;
            }
            let (params, body) = if expr["kind"] == "lambda" {
                let params = expr["params"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|param| param["name"].as_str())
                    .map(str::to_string)
                    .collect();
                (params, &expr["expr"])
            } else {
                (Vec::new(), expr)
            };
            let index = defs.len();
            defs.push(Def {
                module: module_name.to_string(),
                name: name.to_string(),
                params,
                body,
            });
            by_name.entry(name.to_string()).or_default().push(index);
        }
    }

    // Qualified imports give calls such as `A::mk` a module alias. Index
    // those names so a same-named local definition cannot capture the call.
    for module in modules {
        let module_name = module["name"].as_str().unwrap_or_default();
        for decl in module["declarations"].as_array().into_iter().flatten() {
            if decl["kind"] != "import" {
                continue;
            }
            let (Some(alias), Some(target)) =
                (decl["qualifiedName"].as_str(), decl["protoName"].as_str())
            else {
                continue;
            };
            for (index, def) in defs.iter().enumerate() {
                if def.module == target {
                    by_name
                        .entry(format!("{module_name}::{alias}::{}", def.name))
                        .or_default()
                        .push(index);
                }
            }
        }
    }

    let main_name = main["name"].as_str().unwrap_or_default();
    for decl in main["declarations"].as_array().into_iter().flatten() {
        if let Some(expr) = decl.get("expr") {
            // Parameterized helpers only make sense with their arguments.
            // They are reached from calls, with a bound environment.
            if expr["kind"] == "lambda" {
                continue;
            }
            walk_routes(
                &defs,
                &by_name,
                &variants,
                manifest,
                main_name,
                expr,
                &BTreeMap::new(),
                &mut Vec::new(),
                &mut found,
            );
        }
    }
    found
}

/// Walks one expression, following a user definition when its arguments give
/// constant values to the parameters of that definition.
#[allow(clippy::too_many_arguments)]
fn walk_routes(
    defs: &[Def<'_>],
    by_name: &BTreeMap<String, Vec<usize>>,
    variants: &BTreeSet<String>,
    manifest: &Manifest,
    module: &str,
    expr: &JsonValue,
    env: &BTreeMap<String, Option<String>>,
    stack: &mut Vec<usize>,
    found: &mut BTreeSet<Route>,
) {
    match expr {
        JsonValue::Array(items) => {
            for item in items {
                walk_routes(
                    defs, by_name, variants, manifest, module, item, env, stack, found,
                );
            }
        }
        JsonValue::Object(object) => {
            if object.get("kind").and_then(JsonValue::as_str) == Some("lambda") {
                // A lambda parameter is only a name until the lambda is
                // called with a value. Bind it as unknown so it cannot look
                // like a variant of the same name.
                let mut scoped = env.clone();
                for param in object["params"].as_array().into_iter().flatten() {
                    if let Some(name) = param["name"].as_str() {
                        scoped.insert(name.to_string(), None);
                    }
                }
                if let Some(body) = object.get("expr") {
                    walk_routes(
                        defs, by_name, variants, manifest, module, body, &scoped, stack, found,
                    );
                }
                return;
            }
            if let Some(opcode) = object.get("opcode").and_then(JsonValue::as_str) {
                let args = object
                    .get("args")
                    .and_then(JsonValue::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if opcode == "Rec" {
                    if let Some(route) =
                        route_from_rec(defs, by_name, variants, module, args, env, manifest)
                    {
                        found.insert(route);
                    }
                } else if let Some(index) = resolve_def(defs, by_name, module, opcode) {
                    let def = &defs[index];
                    if !stack.contains(&index) {
                        let mut call_env = BTreeMap::new();
                        for (param, arg) in def.params.iter().zip(args) {
                            call_env.insert(
                                param.clone(),
                                atom(defs, by_name, variants, module, arg, env),
                            );
                        }
                        stack.push(index);
                        walk_routes(
                            defs,
                            by_name,
                            variants,
                            manifest,
                            &def.module,
                            def.body,
                            &call_env,
                            stack,
                            found,
                        );
                        stack.pop();
                    }
                }
            }
            // A `val` binding scopes over the rest of its `let`. Track the
            // constant names it binds, so `val sensor = SENSOR` feeds routes.
            if object.get("kind").and_then(JsonValue::as_str) == Some("let")
                && let Some(name) = object["opdef"]["name"].as_str()
                && let Some(value) = object["opdef"].get("expr")
                && let Some(body) = object.get("expr")
            {
                walk_routes(
                    defs, by_name, variants, manifest, module, value, env, stack, found,
                );
                let mut scoped = env.clone();
                scoped.insert(
                    name.to_string(),
                    atom(defs, by_name, variants, module, value, env),
                );
                walk_routes(
                    defs, by_name, variants, manifest, module, body, &scoped, stack, found,
                );
                return;
            }
            // A pure val that holds a frame is referenced by name, not called.
            if object.get("kind").and_then(JsonValue::as_str) == Some("name")
                && let Some(name) = object.get("name").and_then(JsonValue::as_str)
                && let Some(index) = resolve_def(defs, by_name, module, name)
            {
                let def = &defs[index];
                if def.params.is_empty() && !stack.contains(&index) {
                    stack.push(index);
                    walk_routes(
                        defs,
                        by_name,
                        variants,
                        manifest,
                        &def.module,
                        def.body,
                        &BTreeMap::new(),
                        stack,
                        found,
                    );
                    stack.pop();
                }
            }
            for value in object.values() {
                walk_routes(
                    defs, by_name, variants, manifest, module, value, env, stack, found,
                );
            }
        }
        _ => {}
    }
}

fn resolve_def(
    defs: &[Def<'_>],
    by_name: &BTreeMap<String, Vec<usize>>,
    module: &str,
    opcode: &str,
) -> Option<usize> {
    if opcode.contains("::") {
        let qualified = format!("{module}::{opcode}");
        return by_name.get(&qualified)?.first().copied();
    }
    let candidates = by_name.get(opcode)?;
    candidates
        .iter()
        .find(|index| defs[**index].module == module)
        .or_else(|| candidates.first())
        .copied()
}

fn route_from_rec(
    defs: &[Def<'_>],
    by_name: &BTreeMap<String, Vec<usize>>,
    variants: &BTreeSet<String>,
    module: &str,
    args: &[JsonValue],
    env: &BTreeMap<String, Option<String>>,
    manifest: &Manifest,
) -> Option<Route> {
    let mut fields: BTreeMap<&str, &JsonValue> = BTreeMap::new();
    for pair in args.as_chunks::<2>().0 {
        let name = pair[0].as_str().or_else(|| pair[0]["value"].as_str());
        if let Some(name) = name {
            fields.insert(name, &pair[1]);
        }
    }
    let from = endpoint(
        atom(
            defs,
            by_name,
            variants,
            module,
            fields.get("src").copied()?,
            env,
        )?,
        manifest,
    )?;
    let to = endpoint(
        atom(
            defs,
            by_name,
            variants,
            module,
            fields.get("dst").copied()?,
            env,
        )?,
        manifest,
    )?;
    let msg = message(atom(
        defs,
        by_name,
        variants,
        module,
        fields.get("typ").copied()?,
        env,
    )?);
    Some(Route { from, msg, to })
}

/// The value of a constant name, or the constant bound to a parameter.
fn atom(
    defs: &[Def<'_>],
    by_name: &BTreeMap<String, Vec<usize>>,
    variants: &BTreeSet<String>,
    module: &str,
    expr: &JsonValue,
    env: &BTreeMap<String, Option<String>>,
) -> Option<String> {
    atom_at_depth(defs, by_name, variants, module, expr, env, 0)
}

fn atom_at_depth(
    defs: &[Def<'_>],
    by_name: &BTreeMap<String, Vec<usize>>,
    variants: &BTreeSet<String>,
    module: &str,
    expr: &JsonValue,
    env: &BTreeMap<String, Option<String>>,
    depth: usize,
) -> Option<String> {
    if expr["kind"] != "name" {
        return None;
    }
    let name = expr["name"].as_str()?;
    if let Some(value) = env.get(name) {
        return value.clone();
    }
    if depth < 8
        && let Some(index) = resolve_def(defs, by_name, module, name)
    {
        let def = &defs[index];
        if def.params.is_empty() {
            if def.body["kind"] == "name" {
                return atom_at_depth(
                    defs,
                    by_name,
                    variants,
                    &def.module,
                    def.body,
                    env,
                    depth + 1,
                );
            }
            // A constant with an expression body is not a variant name. Do
            // not draw a route named after the constant.
            return None;
        }
        return None;
    }
    let short = name.rsplit("::").next().unwrap_or(name);
    variants.contains(short).then(|| short.to_string())
}

/// A `Node` variant such as `Tank` or `Controller`, as a name in slop.toml.
fn endpoint(name: String, manifest: &Manifest) -> Option<String> {
    let key = identifier(&name);
    if key == "bench" {
        return Some("bench".to_string());
    }
    manifest
        .nodes
        .iter()
        .find(|node| identifier(&node.name) == key)
        .map(|node| node.name.clone())
}

fn message(name: String) -> Msg {
    match identifier(&name).as_str() {
        "level" => Msg::v0(1, "LEVEL"),
        "pumpcmd" => Msg::v0(2, "PUMP_CMD"),
        "pumpstate" => Msg::v0(3, "PUMP_STATE"),
        "hello" => Msg::hello(),
        "state" => Msg::state(),
        "sim" => Msg::v0(6, "SIM"),
        _ => Msg {
            id: None,
            name: shouting_snake(&name),
        },
    }
}

/// `TankLevel` and `tank_level` compare as `tanklevel`.
fn identifier(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `HeatRequest` -> `HEAT_REQUEST`.
fn shouting_snake(name: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            let previous_lower =
                i > 0 && (chars[i - 1].is_lowercase() || chars[i - 1].is_ascii_digit());
            let next_lower = chars.get(i + 1).is_some_and(|next| next.is_lowercase());
            let previous_upper = i > 0 && chars[i - 1].is_uppercase();
            if i > 0 && (previous_lower || (previous_upper && next_lower)) {
                out.push('_');
            }
        }
        out.extend(c.to_uppercase());
    }
    out
}

/// The system diagram: the bench with the plant, every node of `slop.toml`,
/// and the message routes that the system spec defines. Every frame goes
/// through the bench, so every edge has the bench at one end.
pub fn system(manifest: &Manifest, module: &str, ir: &JsonValue, banner: &str) -> String {
    let routes = routes(ir, manifest);
    let mut out = String::new();
    let _ = writeln!(out, "{banner}");
    let _ = writeln!(out, "digraph \"system\" {{");
    let _ = writeln!(
        out,
        "  graph [id=\"system\", label={}, labelloc=t, rankdir=LR];",
        quote(module)
    );
    let _ = writeln!(out, "  node [shape=box];");
    let _ = writeln!(out, "  edge [fontsize=10];");
    if let Some(bench) = &manifest.bench {
        let _ = writeln!(out, "  subgraph cluster_bench {{");
        let _ = writeln!(
            out,
            "    graph [id=\"bench\", label={}];",
            quote(&format!("bench, id {}{}", bench.id, chip(bench.target)))
        );
        let _ = writeln!(
            out,
            "    hub [id=\"node-bench\", label=\"ESP-NOW hub\\nfaults\"];"
        );
        let _ = writeln!(
            out,
            "    plant [id=\"plant\", label=\"{}\"];",
            lines(&[
                "plant model".to_string(),
                format!("module {}", bench.module)
            ])
        );
        let _ = writeln!(
            out,
            "    hub -> plant [id=\"bench-relays\", label=\"relays\"];"
        );
        let _ = writeln!(
            out,
            "    plant -> hub [id=\"plant-state\", label=\"true state\"];"
        );
        let _ = writeln!(out, "  }}");
    }
    for node in &manifest.nodes {
        let name = node.name.as_str();
        let lang = match node.lang {
            Lang::C => "c",
            Lang::Rust => "rust",
        };
        let _ = writeln!(
            out,
            "  n{} [id={}, label=\"{}\"];",
            node.id,
            quote(&format!("node-{name}")),
            lines(&[
                name.to_string(),
                format!("id {}{}, {lang}", node.id, chip(node.target))
            ])
        );
        if manifest.bench.is_some() {
            let mut up = BTreeSet::from([Msg::hello(), Msg::state()]);
            let mut down = BTreeSet::from([Msg::hello()]);
            for route in &routes {
                if route.from == name {
                    up.insert(route.msg.clone());
                }
                if route.to == name {
                    down.insert(route.msg.clone());
                }
            }
            let _ = writeln!(
                out,
                "  n{} -> hub [id={}, label=\"{}\"];",
                node.id,
                quote(&format!("msg-{name}-bench")),
                messages(&up)
            );
            let _ = writeln!(
                out,
                "  hub -> n{} [id={}, label=\"{}\"];",
                node.id,
                quote(&format!("msg-bench-{name}")),
                messages(&down)
            );
        }
    }
    if manifest.bench.is_none() {
        let id_of = |name: &str| manifest.nodes.iter().find(|n| n.name == name).map(|n| n.id);
        let mut direct: BTreeMap<(&str, &str), BTreeSet<Msg>> = BTreeMap::new();
        for route in &routes {
            direct
                .entry((route.from.as_str(), route.to.as_str()))
                .or_default()
                .insert(route.msg.clone());
        }
        for ((from, to), msgs) in direct {
            if let (Some(a), Some(b)) = (id_of(from), id_of(to)) {
                let _ = writeln!(
                    out,
                    "  n{a} -> n{b} [id={}, label=\"{}\"];",
                    quote(&format!("msg-{from}-{to}")),
                    messages(&msgs)
                );
            }
        }
    }
    out.push_str("}\n");
    out
}

/// The chip in a board label. A board without a `target` shows none.
fn chip(target: Option<Target>) -> String {
    target.map(|t| format!(", {t}")).unwrap_or_default()
}

fn messages(set: &BTreeSet<Msg>) -> String {
    let names: Vec<String> = set.iter().map(Msg::label).collect();
    lines(&names)
}

/// Escaped lines, centered, for a quoted DOT label.
fn lines(lines: &[String]) -> String {
    lines
        .iter()
        .map(|l| escape(l))
        .collect::<Vec<_>>()
        .join("\\n")
}

fn quote(text: &str) -> String {
    format!("\"{}\"", escape(text))
}

/// Escapes text for a quoted DOT string. Graphviz reads `\` as the start of
/// an escape like `\n` or `\l`, and `"` ends the string.
fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// A guard. `Atom` is printed text, like `r.tank < TANK_ON`, with the module
/// constants it names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Guard {
    Const(bool),
    Atom(String, BTreeSet<usize>),
    And(Vec<Guard>),
    Or(Vec<Guard>),
}

impl Guard {
    /// Adds the module constants that the guard names to `out`.
    fn uses(&self, out: &mut BTreeSet<usize>) {
        match self {
            Guard::Const(_) => {}
            Guard::Atom(_, uses) => out.extend(uses),
            Guard::And(xs) | Guard::Or(xs) => xs.iter().for_each(|x| x.uses(out)),
        }
    }
}

fn and(parts: Vec<Guard>) -> Guard {
    join(parts, true)
}

fn or(parts: Vec<Guard>) -> Guard {
    join(parts, false)
}

/// `and` when `all`, else `or`. Flattens, drops neutral constants and
/// repeated terms, and folds an absorbing constant.
fn join(parts: Vec<Guard>, all: bool) -> Guard {
    let mut out: Vec<Guard> = Vec::new();
    for part in parts {
        let nested = match part {
            Guard::Const(b) if b == all => continue,
            Guard::Const(b) => return Guard::Const(b),
            Guard::And(xs) if all => xs,
            Guard::Or(xs) if !all => xs,
            other => vec![other],
        };
        for x in nested {
            if !out.contains(&x) {
                out.push(x);
            }
        }
    }
    match out.len() {
        0 => Guard::Const(all),
        1 => out.pop().unwrap_or(Guard::Const(all)),
        _ if all => Guard::And(out),
        _ => Guard::Or(out),
    }
}

/// One guard on one line.
fn inline(guard: &Guard) -> String {
    match guard {
        Guard::Const(b) => b.to_string(),
        Guard::Atom(text, _) => text.clone(),
        Guard::And(xs) => xs.iter().map(term).collect::<Vec<_>>().join(" and "),
        Guard::Or(xs) => xs.iter().map(term).collect::<Vec<_>>().join(" or "),
    }
}

/// A guard inside an `and` or `or`: a nested `and` or `or` gets parentheses.
fn term(guard: &Guard) -> String {
    match guard {
        Guard::And(_) | Guard::Or(_) => format!("({})", inline(guard)),
        _ => inline(guard),
    }
}

/// An edge label: one term of the top `and` or `or` per line, left aligned.
fn label(guard: &Guard) -> String {
    let (terms, word) = match guard {
        Guard::And(xs) => (xs.as_slice(), "and "),
        Guard::Or(xs) => (xs.as_slice(), "or "),
        Guard::Const(true) => return "always\\l".to_string(),
        other => (std::slice::from_ref(other), ""),
    };
    let mut out = String::new();
    for (i, guard) in terms.iter().enumerate() {
        if i > 0 {
            out.push_str(word);
        }
        out.push_str(&escape(&term(guard)));
        out.push_str("\\l");
    }
    out
}

/// How strongly a printed expression binds, weakest first. An operand that
/// binds weaker than its operator gets parentheses.
const P_BRANCH: u8 = 0; // `if`, `match`
const P_OR: u8 = 1;
const P_AND: u8 = 2;
const P_CMP: u8 = 3;
const P_SUM: u8 = 4;
const P_PRODUCT: u8 = 5;
const P_NEG: u8 = 6;
const P_ATOM: u8 = 7;

/// A scope: names bound by `val`, by `step` and by the parameters of a call.
#[derive(Clone, Default)]
struct Env<'a>(Option<Rc<Bind<'a>>>);

struct Bind<'a> {
    name: &'a str,
    value: Value<'a>,
    next: Env<'a>,
}

#[derive(Clone)]
enum Value<'a> {
    /// An expression and the scope it reads.
    Expr(&'a Expr, Env<'a>),
    /// The state parameter of `step`. Its `mode` is the source mode.
    State(&'a str),
    /// Any other parameter of `step`. It stays a name.
    Free(&'a str),
}

impl<'a> Env<'a> {
    fn bind(&self, name: &'a str, value: Value<'a>) -> Self {
        Env(Some(Rc::new(Bind {
            name,
            value,
            next: self.clone(),
        })))
    }

    fn get(&self, name: &str) -> Option<Value<'a>> {
        let mut scope = &self.0;
        while let Some(bind) = scope {
            if bind.name == name {
                return Some(bind.value.clone());
            }
            scope = &bind.next.0;
        }
        None
    }
}

/// What an expression comes to on one path.
#[derive(Clone)]
enum Leaf<'a> {
    Variant(usize),
    /// A record, a number or a boolean: not split further.
    Value(&'a Expr, Env<'a>),
    /// The state parameter of `step`.
    State(&'a str),
    /// A name or a field of a name that the diagram does not resolve.
    Opaque(String),
}

/// The conditions on the way to a leaf, and the leaf.
type Path<'a> = (Vec<Guard>, Leaf<'a>);

/// The mode machine of one node.
struct Machine {
    mode_enum: usize,
    init: usize,
    /// Guard of each change of mode, by (from, to) mode index.
    edges: BTreeMap<(usize, usize), Guard>,
    /// `NAME = value` of every module constant that an edge names.
    constants: Vec<String>,
}

impl Machine {
    fn read(module: &Module) -> Result<Self> {
        let state = &module.records[module.state];
        let Some(mode_field) = state.field("mode") else {
            bail!("module `{}` has no `mode` in `State`", module.name);
        };
        let Ty::Enum(mode_enum) = state.fields[mode_field].1 else {
            bail!("`mode` of module `{}` is not a sum type", module.name);
        };
        let init = read_init(module, mode_field)?;
        let edges = read_edges(module, mode_enum, mode_field)?;
        let constants = read_constants(module, &edges)?;
        Ok(Self {
            mode_enum,
            init,
            edges,
            constants,
        })
    }
}

/// The mode that `init` sets.
fn read_init(module: &Module, mode_field: usize) -> Result<usize> {
    let reader = Reader {
        module,
        source: None,
    };
    let paths = reader.resolve(&module.defs[module.init].body, &Env::default())?;
    match reader
        .select(paths, Ty::Record(module.state), mode_field)?
        .as_slice()
    {
        [(conds, Leaf::Variant(v))] if conds.is_empty() => Ok(*v),
        _ => bail!(
            "cannot draw module `{}`: `init` must set `mode` to one value",
            module.name
        ),
    }
}

/// The guard of each change of mode in `step`, read once per source mode.
fn read_edges(
    module: &Module,
    mode_enum: usize,
    mode_field: usize,
) -> Result<BTreeMap<(usize, usize), Guard>> {
    let Some(state_field) = module.records[module.result].field("state") else {
        bail!("`step` of module `{}` returns no `state`", module.name);
    };
    let step = &module.defs[module.step];
    let [(s, _), (i, _)] = step.params.as_slice() else {
        bail!("`step` of module `{}` must take (s, i)", module.name);
    };
    let env = Env::default()
        .bind(s, Value::State(s))
        .bind(i, Value::Free(i));
    let variants = &module.enums[mode_enum].variants;
    let mut changes: BTreeMap<(usize, usize), Vec<Guard>> = BTreeMap::new();
    for (from, from_name) in variants.iter().enumerate() {
        let reader = Reader {
            module,
            source: Some(from),
        };
        let paths = reader.resolve(&step.body, &env)?;
        let paths = reader.select(paths, Ty::Record(module.result), state_field)?;
        for (conds, leaf) in reader.select(paths, Ty::Record(module.state), mode_field)? {
            let Leaf::Variant(to) = leaf else {
                bail!(
                    "cannot draw module `{}`: from mode {}, `step` sets `mode` to a value that is not a constant",
                    module.name,
                    from_name
                );
            };
            if to != from {
                changes.entry((from, to)).or_default().push(and(conds));
            }
        }
    }
    Ok(changes
        .into_iter()
        .map(|(key, guards)| (key, or(guards)))
        .filter(|(_, guard)| *guard != Guard::Const(false))
        .collect())
}

/// `NAME = value` of each module constant that an edge names, and of each
/// constant those name, in the order of the spec.
fn read_constants(module: &Module, edges: &BTreeMap<(usize, usize), Guard>) -> Result<Vec<String>> {
    let reader = Reader {
        module,
        source: None,
    };
    let mut todo = BTreeSet::new();
    edges.values().for_each(|guard| guard.uses(&mut todo));
    let mut done: BTreeMap<usize, String> = BTreeMap::new();
    while let Some(index) = todo.pop_first() {
        let def = &module.defs[index];
        let mut uses = BTreeSet::new();
        let (value, _) = reader.text(&def.body, &Env::default(), &mut uses)?;
        done.insert(index, format!("{} = {value}", def.name));
        todo.extend(uses.into_iter().filter(|u| !done.contains_key(u)));
    }
    Ok(done.into_values().collect())
}

struct Reader<'a> {
    module: &'a Module,
    /// The mode that `s.mode` stands for while reading `step`. None while
    /// reading `init` or a constant.
    source: Option<usize>,
}

impl<'a> Reader<'a> {
    /// Splits an expression into the paths through its `if`s and `match`es.
    fn resolve(&self, expr: &'a Expr, env: &Env<'a>) -> Result<Vec<Path<'a>>> {
        let paths = match &expr.kind {
            Kind::Variant(_, v) => vec![(vec![], Leaf::Variant(*v))],
            Kind::Local(name) => match env.get(name) {
                Some(Value::Expr(value, scope)) => self.resolve(value, &scope)?,
                Some(Value::State(s)) => vec![(vec![], Leaf::State(s))],
                Some(Value::Free(n)) => vec![(vec![], Leaf::Opaque(n.to_string()))],
                None => vec![(vec![], Leaf::Opaque(name.clone()))],
            },
            Kind::Global(index) => self.resolve(&self.module.defs[*index].body, &Env::default())?,
            Kind::Call(index, args) => {
                let def = &self.module.defs[*index];
                let mut scope = Env::default();
                for ((param, _), arg) in def.params.iter().zip(args) {
                    scope = scope.bind(param, Value::Expr(arg, env.clone()));
                }
                self.resolve(&def.body, &scope)?
            }
            Kind::Let(name, value, body) => {
                self.resolve(body, &env.bind(name, Value::Expr(value, env.clone())))?
            }
            Kind::If(cond, yes, no) => match self.guard(cond, env, false)? {
                Guard::Const(true) => self.resolve(yes, env)?,
                Guard::Const(false) => self.resolve(no, env)?,
                holds => {
                    let fails = self.guard(cond, env, true)?;
                    let mut paths = prefix(holds, self.resolve(yes, env)?);
                    paths.extend(prefix(fails, self.resolve(no, env)?));
                    paths
                }
            },
            Kind::Match(scrutinee, arms) => {
                let mut paths = Vec::new();
                let options = self.resolve(scrutinee, env)?;
                if options.iter().all(|(_, l)| matches!(l, Leaf::Variant(_))) {
                    for (conds, leaf) in options {
                        let Leaf::Variant(v) = leaf else { continue };
                        let arm = self.pick(arms, v)?;
                        paths.extend(prefix(and(conds), self.resolve(arm, env)?));
                    }
                } else {
                    let Ty::Enum(e) = scrutinee.ty else {
                        bail!(
                            "a `match` in module `{}` is not on a sum type",
                            self.module.name
                        );
                    };
                    let mut uses = BTreeSet::new();
                    let text = self.text(scrutinee, env, &mut uses)?.0;
                    let names = &self.module.enums[e].variants;
                    let mut earlier = Vec::new();
                    for (variant, arm) in arms {
                        let guard = match variant {
                            Some(v) => {
                                earlier.push(Guard::Atom(
                                    format!("{text} != {}", names[*v]),
                                    uses.clone(),
                                ));
                                Guard::Atom(format!("{text} == {}", names[*v]), uses.clone())
                            }
                            None => and(earlier.clone()),
                        };
                        paths.extend(prefix(guard, self.resolve(arm, env)?));
                    }
                }
                paths
            }
            Kind::Field(record, field) => {
                let paths = self.resolve(record, env)?;
                self.select(paths, record.ty, *field)?
            }
            _ => vec![(vec![], Leaf::Value(expr, env.clone()))],
        };
        Ok(collapse(paths))
    }

    /// Field `field` of each record leaf of type `ty`.
    fn select(&self, paths: Vec<Path<'a>>, ty: Ty, field: usize) -> Result<Vec<Path<'a>>> {
        let Ty::Record(record) = ty else {
            bail!(
                "a field access in module `{}` is not on a record",
                self.module.name
            );
        };
        let name = &self.module.records[record].fields[field].0;
        let mut out = Vec::new();
        for (conds, leaf) in paths {
            let inner = match leaf {
                Leaf::Value(expr, env) => match &expr.kind {
                    Kind::Record(values) => self.resolve(&values[field], &env)?,
                    Kind::With(base, updates) => match updates.iter().find(|(f, _)| *f == field) {
                        Some((_, value)) => self.resolve(value, &env)?,
                        None => {
                            let paths = self.resolve(base, &env)?;
                            self.select(paths, base.ty, field)?
                        }
                    },
                    _ => {
                        let text = self.text(expr, &env, &mut BTreeSet::new())?.0;
                        vec![(vec![], Leaf::Opaque(format!("{text}.{name}")))]
                    }
                },
                Leaf::State(s) => match self.source {
                    Some(source) if record == self.module.state && name == "mode" => {
                        vec![(vec![], Leaf::Variant(source))]
                    }
                    _ => vec![(vec![], Leaf::Opaque(format!("{s}.{name}")))],
                },
                Leaf::Opaque(text) => vec![(vec![], Leaf::Opaque(format!("{text}.{name}")))],
                Leaf::Variant(_) => bail!(
                    "a field access in module `{}` is on a sum type",
                    self.module.name
                ),
            };
            out.extend(prefix(and(conds), inner));
        }
        Ok(collapse(out))
    }

    /// The mode value an expression always has, if it has one.
    fn constant(&self, expr: &'a Expr, env: &Env<'a>) -> Result<Option<usize>> {
        Ok(match self.resolve(expr, env)?.as_slice() {
            [(conds, Leaf::Variant(v))] if conds.is_empty() => Some(*v),
            _ => None,
        })
    }

    /// The arm of a `match` for variant `v`: its own arm, else the default
    /// arm `_`, like the `default` of the C `switch`.
    fn pick<'e>(&self, arms: &'e [(Option<usize>, Expr)], v: usize) -> Result<&'e Expr> {
        arms.iter()
            .find(|(variant, _)| *variant == Some(v))
            .or_else(|| arms.iter().find(|(variant, _)| variant.is_none()))
            .map(|(_, arm)| arm)
            .with_context(|| {
                format!(
                    "a `match` in module `{}` has no arm for a value",
                    self.module.name
                )
            })
    }

    /// A boolean expression as a guard, negated if `negate`. Boolean `val`s
    /// expand. `not` moves inward, so a negated comparison flips.
    fn guard(&self, expr: &'a Expr, env: &Env<'a>, negate: bool) -> Result<Guard> {
        let atom = |text: String, uses| {
            if negate {
                Guard::Atom(format!("not({text})"), uses)
            } else {
                Guard::Atom(text, uses)
            }
        };
        let printed = |expr: &'a Expr| -> Result<Guard> {
            let mut uses = BTreeSet::new();
            let text = self.text(expr, env, &mut uses)?.0;
            Ok(atom(text, uses))
        };
        Ok(match &expr.kind {
            Kind::Bool(b) => Guard::Const(*b != negate),
            Kind::Not(inner) => self.guard(inner, env, !negate)?,
            Kind::And(parts) | Kind::Or(parts) => {
                let guards = parts
                    .iter()
                    .map(|p| self.guard(p, env, negate))
                    .collect::<Result<Vec<_>>>()?;
                if matches!(expr.kind, Kind::And(_)) != negate {
                    and(guards)
                } else {
                    or(guards)
                }
            }
            Kind::Local(name) => match env.get(name) {
                Some(Value::Expr(value, scope)) => self.guard(value, &scope, negate)?,
                _ => atom(name.clone(), BTreeSet::new()),
            },
            Kind::Let(name, value, body) => self.guard(
                body,
                &env.bind(name, Value::Expr(value, env.clone())),
                negate,
            )?,
            Kind::Cmp(op, left, right) => {
                if matches!(left.ty, Ty::Enum(_))
                    && matches!(op, Cmp::Eq | Cmp::Ne)
                    && let (Some(a), Some(b)) =
                        (self.constant(left, env)?, self.constant(right, env)?)
                {
                    return Ok(Guard::Const(((a == b) == (*op == Cmp::Eq)) != negate));
                }
                let op = if negate { flip(*op) } else { *op };
                let mut uses = BTreeSet::new();
                let left = self.wrap(left, env, P_SUM, &mut uses)?;
                let right = self.wrap(right, env, P_SUM, &mut uses)?;
                Guard::Atom(format!("{left} {} {right}", cmp_symbol(op)), uses)
            }
            Kind::If(cond, yes, no) => match self.guard(cond, env, false)? {
                Guard::Const(true) => self.guard(yes, env, negate)?,
                Guard::Const(false) => self.guard(no, env, negate)?,
                holds => or(vec![
                    and(vec![holds, self.guard(yes, env, negate)?]),
                    and(vec![
                        self.guard(cond, env, true)?,
                        self.guard(no, env, negate)?,
                    ]),
                ]),
            },
            Kind::Match(scrutinee, arms) => match self.constant(scrutinee, env)? {
                Some(v) => self.guard(self.pick(arms, v)?, env, negate)?,
                None => printed(expr)?,
            },
            _ => printed(expr)?,
        })
    }

    /// Text and binding strength (see `P_ATOM`) of an expression. Adds the
    /// module constants that the text names to `uses`.
    fn text(
        &self,
        expr: &'a Expr,
        env: &Env<'a>,
        uses: &mut BTreeSet<usize>,
    ) -> Result<(String, u8)> {
        let module = self.module;
        Ok(match &expr.kind {
            Kind::Int(n) => (n.to_string(), if *n < 0 { P_NEG } else { P_ATOM }),
            Kind::Bool(b) => (b.to_string(), P_ATOM),
            Kind::Variant(e, v) => (module.enums[*e].variants[*v].clone(), P_ATOM),
            Kind::Local(name) => (name.clone(), P_ATOM),
            Kind::Global(index) => {
                uses.insert(*index);
                (module.defs[*index].name.clone(), P_ATOM)
            }
            Kind::Call(index, args) => {
                let args = args
                    .iter()
                    .map(|a| Ok(self.text(a, env, uses)?.0))
                    .collect::<Result<Vec<_>>>()?;
                (
                    format!("{}({})", module.defs[*index].name, args.join(", ")),
                    P_ATOM,
                )
            }
            Kind::Neg(inner) => (format!("-{}", self.wrap(inner, env, P_ATOM, uses)?), P_NEG),
            Kind::Arith(op, left, right) => {
                let (symbol, prec) = match op {
                    Arith::Add => ("+", P_SUM),
                    Arith::Sub => ("-", P_SUM),
                    Arith::Mul => ("*", P_PRODUCT),
                };
                let left = self.wrap(left, env, prec, uses)?;
                let right = self.wrap(right, env, prec + 1, uses)?;
                (format!("{left} {symbol} {right}"), prec)
            }
            Kind::Cmp(op, left, right) => {
                let left = self.wrap(left, env, P_SUM, uses)?;
                let right = self.wrap(right, env, P_SUM, uses)?;
                (format!("{left} {} {right}", cmp_symbol(*op)), P_CMP)
            }
            Kind::And(_) | Kind::Or(_) | Kind::Not(_) => {
                let guard = self.guard(expr, env, false)?;
                guard.uses(uses);
                let prec = match guard {
                    Guard::And(_) => P_AND,
                    Guard::Or(_) => P_OR,
                    _ => P_CMP,
                };
                (inline(&guard), prec)
            }
            Kind::If(cond, yes, no) => (
                format!(
                    "if ({}) {} else {}",
                    self.text(cond, env, uses)?.0,
                    self.text(yes, env, uses)?.0,
                    self.text(no, env, uses)?.0
                ),
                P_BRANCH,
            ),
            Kind::Match(scrutinee, arms) => {
                if let Some(v) = self.constant(scrutinee, env)? {
                    return self.text(self.pick(arms, v)?, env, uses);
                }
                let Ty::Enum(e) = scrutinee.ty else {
                    bail!("a `match` in module `{}` is not on a sum type", module.name);
                };
                let mut parts = Vec::new();
                for (variant, arm) in arms {
                    let name = variant.map_or("_", |v| module.enums[e].variants[v].as_str());
                    parts.push(format!("| {name} => {}", self.text(arm, env, uses)?.0));
                }
                let scrutinee = self.wrap(scrutinee, env, P_ATOM, uses)?;
                (
                    format!("match {scrutinee} {{ {} }}", parts.join(" ")),
                    P_BRANCH,
                )
            }
            Kind::Record(values) => {
                let fields = self.fields(expr.ty);
                let mut parts = Vec::new();
                for (value, name) in values.iter().zip(fields) {
                    parts.push(format!("{name}: {}", self.text(value, env, uses)?.0));
                }
                (format!("{{ {} }}", parts.join(", ")), P_ATOM)
            }
            Kind::Field(record, field) => {
                let name = self.fields(record.ty)[*field];
                (
                    format!("{}.{name}", self.wrap(record, env, P_ATOM, uses)?),
                    P_ATOM,
                )
            }
            Kind::With(base, updates) => {
                let fields = self.fields(expr.ty);
                let mut parts = vec![format!("...{}", self.text(base, env, uses)?.0)];
                for (field, value) in updates {
                    parts.push(format!(
                        "{}: {}",
                        fields[*field],
                        self.text(value, env, uses)?.0
                    ));
                }
                (format!("{{ {} }}", parts.join(", ")), P_ATOM)
            }
            Kind::Let(name, value, body) => {
                return self.text(body, &env.bind(name, Value::Expr(value, env.clone())), uses);
            }
        })
    }

    /// Text, in parentheses if it binds weaker than `prec`.
    fn wrap(
        &self,
        expr: &'a Expr,
        env: &Env<'a>,
        prec: u8,
        uses: &mut BTreeSet<usize>,
    ) -> Result<String> {
        let (text, own) = self.text(expr, env, uses)?;
        Ok(if own < prec {
            format!("({text})")
        } else {
            text
        })
    }

    fn fields(&self, ty: Ty) -> Vec<&'a str> {
        match ty {
            Ty::Record(r) => self.module.records[r]
                .fields
                .iter()
                .map(|(name, _)| name.as_str())
                .collect(),
            _ => Vec::new(),
        }
    }
}

fn prefix<'a>(guard: Guard, paths: Vec<Path<'a>>) -> Vec<Path<'a>> {
    paths
        .into_iter()
        .filter_map(|(conds, leaf)| {
            let mut all = vec![guard.clone()];
            all.extend(conds);
            match and(all) {
                Guard::Const(false) => None,
                Guard::Const(true) => Some((vec![], leaf)),
                Guard::And(terms) => Some((terms, leaf)),
                term => Some((vec![term], leaf)),
            }
        })
        .collect()
}

/// Paths that all end in the same mode value are one path without
/// conditions: together they cover every case.
fn collapse(paths: Vec<Path<'_>>) -> Vec<Path<'_>> {
    let first = match paths.first() {
        Some((_, Leaf::Variant(v))) => *v,
        _ => return paths,
    };
    if paths.len() > 1
        && paths
            .iter()
            .all(|(_, leaf)| matches!(leaf, Leaf::Variant(v) if *v == first))
    {
        return vec![(vec![], Leaf::Variant(first))];
    }
    paths
}

fn flip(op: Cmp) -> Cmp {
    match op {
        Cmp::Lt => Cmp::Ge,
        Cmp::Le => Cmp::Gt,
        Cmp::Gt => Cmp::Le,
        Cmp::Ge => Cmp::Lt,
        Cmp::Eq => Cmp::Ne,
        Cmp::Ne => Cmp::Eq,
    }
}

fn cmp_symbol(op: Cmp) -> &'static str {
    match op {
        Cmp::Lt => "<",
        Cmp::Le => "<=",
        Cmp::Gt => ">",
        Cmp::Ge => ">=",
        Cmp::Eq => "==",
        Cmp::Ne => "!=",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(text: &str) -> Guard {
        Guard::Atom(text.to_string(), BTreeSet::new())
    }

    #[test]
    fn escape_keeps_quotes_and_backslashes_inside_the_string() {
        assert_eq!(escape(r#"a "b" \l"#), r#"a \"b\" \\l"#);
    }

    #[test]
    fn join_flattens_folds_and_drops_repeats() {
        let a = atom("a");
        let b = atom("b");
        assert_eq!(
            and(vec![
                a.clone(),
                Guard::Const(true),
                and(vec![b.clone(), a.clone()])
            ]),
            Guard::And(vec![a.clone(), b.clone()])
        );
        assert_eq!(
            and(vec![a.clone(), Guard::Const(false)]),
            Guard::Const(false)
        );
        assert_eq!(or(vec![a.clone(), Guard::Const(true)]), Guard::Const(true));
        assert_eq!(or(vec![]), Guard::Const(false));
    }

    #[test]
    fn label_puts_one_term_per_line_and_brackets_nested_terms() {
        let a = atom("x < 1");
        let b = atom("y");
        let c = atom("z");
        assert_eq!(
            label(&and(vec![a.clone(), or(vec![b, c])])),
            "x < 1\\land (y or z)\\l"
        );
        assert_eq!(label(&Guard::Const(true)), "always\\l");
        assert_eq!(label(&a), "x < 1\\l");
    }
}
