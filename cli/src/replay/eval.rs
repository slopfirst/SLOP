//! Computes the input that an action of the system spec passes to a node's
//! `step`, between two states of a trace.
//!
//! It runs the action over the Quint IR. System variables come from the state
//! before the step, `nondet` picks from `mbt::nondetPicks`, and the rest is
//! computed: literals, `val`, constants, helpers with their arguments, and the
//! expressions that a node module may use. Ints are exact in 64 bits, as Quint
//! ints are unbounded.
//!
//! It never guesses. Anything else is an error that says why, and so is every
//! value built on it. The input also has no value unless the action stores
//! the state of that very `step` call: a call in a branch not taken, or one of
//! two calls that differ, is not the step that the trace shows. To be sure
//! that it saw every call, it counts them: those it ran and those in a branch
//! that the step did not take must be all that the action can reach.

use serde_json::{Map, Value, json};

use super::binding::{Picks, State, StepCalls, is_record, nullary_variant_expr};
use super::harness::Val;
use super::itf;

/// A value in ITF JSON, or why replay does not know it. Two private marks
/// extend ITF: [`STEP`] and [`UNKNOWN`].
pub type Got = Result<Value, String>;

/// `{"#step": ".state"}`: what the judged `step` returns, or a field of it.
/// Replay must not know it: the logic under test gives it.
const STEP: &str = "#step";
/// `{"#unknown": "<why>"}`: a record field that replay does not know.
const UNKNOWN: &str = "#unknown";

/// Names bound at a point, innermost last.
type Env = Vec<(String, Got)>;

/// The step of a node that the action `name` makes from `prev` to `next`.
pub struct Action<'a> {
    /// The node, and the system spec.
    pub calls: &'a StepCalls<'a>,
    /// The system variable that holds the node state.
    pub state_var: &'a str,
    pub name: &'a str,
    /// How many `nondet` bindings of each name can be the pick in the trace,
    /// which keeps one per name.
    pub picks: &'a Picks,
    pub prev: &'a State,
    pub next: &'a State,
}

impl Action<'_> {
    /// The input record that the action passes to `step`.
    pub fn input(&self) -> Got {
        let named: Vec<_> = self
            .calls
            .ir
            .actions
            .iter()
            .filter(|(_, name, _)| name == self.name)
            .collect();
        let [(module, _, body)] = named.as_slice() else {
            return Err(format!(
                "{} modules define an action `{}`",
                named.len(),
                self.name
            ));
        };
        let mut env: Env = params(body)
            .map(|name| {
                let why = format!("the trace does not hold the action parameter `{name}`");
                (name, Err(why))
            })
            .collect();
        let mut run = Run {
            on: self,
            calls: Vec::new(),
            not_taken: 0,
            stored: None,
            blocked: None,
        };
        let _ = run.eval(module, lambda_body(body), &mut env, true);

        let var = self.state_var;
        match run.stored {
            Some(Ok(value)) if value[STEP] == ".state" => {}
            Some(Err(why)) => return Err(why),
            Some(Ok(_)) => return Err(format!("the action sets `{var}'` to another value here")),
            None => {
                return Err(run
                    .blocked
                    .unwrap_or_else(|| format!("replay finds no `{var}'` in the action")));
            }
        }
        if run.calls.len() + run.not_taken != self.calls.of(module, body) {
            return Err(
                "a part of the action that replay does not compute can call `step` too".into(),
            );
        }
        let Some((state, input)) = run.calls.first() else {
            return Err("the action does not call `step` here".to_string());
        };
        if run.calls.iter().any(|call| call != &run.calls[0]) {
            return Err("the action calls `step` more than once, with different values".into());
        }
        if state.as_ref().ok() != self.prev.get(var) {
            return Err(format!(
                "the action does not step `{var}` as the trace holds it"
            ));
        }
        input.clone()
    }
}

/// One run of an [`Action`].
struct Run<'a> {
    on: &'a Action<'a>,
    /// The state and the input of each call of the judged `step`.
    calls: Vec<(Got, Got)>,
    /// How many calls the branches hold that the step did not take.
    not_taken: usize,
    /// What the action assigns to the state variable.
    stored: Option<Got>,
    /// Why a part of the action was not run.
    blocked: Option<String>,
}

impl Run<'_> {
    /// The value of `expr`, written in `module`. `action`: the expression is
    /// a part of the action itself, so its assignments happen.
    fn eval(&mut self, module: &str, expr: &Value, env: &mut Env, action: bool) -> Got {
        match expr["kind"].as_str().unwrap_or_default() {
            "bool" => Ok(expr["value"].clone()),
            "int" => match expr["value"].as_i64() {
                Some(n) => Ok(int(n)),
                None => Err(format!("{} does not fit in 64 bits", expr["value"])),
            },
            "name" => self.name(
                module,
                expr["name"].as_str().unwrap_or_default(),
                env,
                action,
            ),
            "let" => {
                let opdef = &expr["opdef"];
                let name = opdef["name"].as_str().unwrap_or_default();
                let value = if opdef["qualifier"] == "nondet" {
                    self.pick(name)
                } else {
                    self.eval(module, &opdef["expr"], env, false)
                };
                env.push((name.to_string(), value));
                let body = self.eval(module, &expr["expr"], env, action);
                env.pop();
                body
            }
            "app" => self.app(module, expr, env, action),
            "lambda" => Err("replay does not compute an operator passed as a value".into()),
            kind => Err(format!("replay does not compute a `{kind}`")),
        }
    }

    fn pick(&self, name: &str) -> Got {
        if self.on.picks.get(name) != Some(&1) {
            return Err(format!(
                "one step can bind `nondet {name}` more than once, and the trace keeps one pick \
                 per name"
            ));
        }
        itf::nondet_pick(self.on.next, name)
            .cloned()
            .map_err(|e| format!("no pick `{name}`: {e:#}"))
    }

    fn name(&mut self, module: &str, name: &str, env: &Env, action: bool) -> Got {
        if let Some((_, value)) = env.iter().rev().find(|(local, _)| local == name) {
            return value.clone();
        }
        match self.on.calls.ir.var_modules(module, name) {
            Some(1) => itf::var(self.on.prev, name)
                .cloned()
                .map_err(|e| format!("{e:#}")),
            Some(_) => Err(format!("several modules have a variable `{name}`")),
            None => self.call(module, name, Vec::new(), action),
        }
    }

    /// The body of a top-level definition. It sees only its own parameters.
    fn call(&mut self, module: &str, name: &str, args: Vec<Got>, action: bool) -> Got {
        let ir = self.on.calls.ir;
        let Some(index) = ir.resolve(module, name) else {
            return Err(format!("replay does not compute `{name}`"));
        };
        let def = &ir.defs[index];
        let computed = match def.qualifier.as_str() {
            "pureval" | "puredef" | "val" | "def" => true,
            "action" => action,
            _ => false,
        };
        if !computed {
            return Err(format!("`{name}` is not a value or a helper"));
        }
        let params: Vec<String> = params(&def.body).collect();
        if params.len() != args.len() {
            return Err(format!(
                "replay does not compute `{name}` passed as a value"
            ));
        }
        let mut env: Env = params.into_iter().zip(args).collect();
        self.eval(&def.module, lambda_body(&def.body), &mut env, action)
    }

    fn app(&mut self, module: &str, expr: &Value, env: &mut Env, action: bool) -> Got {
        let opcode = expr["opcode"].as_str().unwrap_or_default();
        let args = expr["args"].as_array().map_or(&[][..], Vec::as_slice);
        if env.iter().any(|(local, _)| local == opcode) {
            return Err(format!("replay does not compute the local `{opcode}`"));
        }
        let StepCalls { ir, node, .. } = self.on.calls;
        if ir.is_node_step(module, opcode, node)
            && let [state, input] = args
        {
            let state = self.eval(module, state, env, false);
            let input = self.eval(module, input, env, false);
            self.calls.push((state, input));
            return Ok(json!({ STEP: "" }));
        }
        if ir.resolve(module, opcode).is_some() {
            let args = args
                .iter()
                .map(|arg| self.eval(module, arg, env, false))
                .collect();
            return self.call(module, opcode, args, action);
        }
        match (opcode, args) {
            ("actionAll", _) if action => {
                // Every part held, as the trace took the action.
                for arg in args {
                    let _ = self.eval(module, arg, env, true);
                }
                Ok(json!(true))
            }
            ("actionAny", _) if action => self.block("replay cannot tell the branch of an `any`"),
            ("assign", [target, value]) if action => {
                let value = self.eval(module, value, env, false);
                if target["name"] == self.on.state_var {
                    self.stored = Some(value);
                }
                Ok(json!(true))
            }
            ("ite", [cond, then, other]) => {
                let (taken, not) = match self.bool(module, cond, env) {
                    Ok(true) => (then, other),
                    Ok(false) => (other, then),
                    Err(why) => return self.block(&why),
                };
                self.skip(module, not);
                self.eval(module, taken, env, action)
            }
            ("matchVariant", [of, arms @ ..]) => {
                let of = self.eval(module, of, env, false);
                let tag = match of.and_then(|of| tag(&of)) {
                    Ok(tag) => tag,
                    Err(why) => return self.block(&why),
                };
                let arms = arms.as_chunks::<2>().0;
                let taken = arms
                    .iter()
                    .position(|arm| arm[0]["value"] == "_" || arm[0]["value"] == tag.as_str())
                    .ok_or_else(|| format!("a `match` has no arm for `{tag}`"))?;
                for (i, arm) in arms.iter().enumerate() {
                    if i != taken {
                        self.skip(module, &arm[1]);
                    }
                }
                let arm = &arms[taken];
                let bound = env.len();
                for name in params(&arm[1]) {
                    env.push((name, Err("replay does not compute a payload".into())));
                }
                let value = self.eval(module, lambda_body(&arm[1]), env, action);
                env.truncate(bound);
                value
            }
            ("and" | "or", _) => {
                let decides = opcode == "or";
                for arg in args {
                    if self.bool(module, arg, env)? == decides {
                        return Ok(json!(decides));
                    }
                }
                Ok(json!(!decides))
            }
            ("not", [a]) => Ok(json!(!self.bool(module, a, env)?)),
            ("implies", [a, b]) => Ok(json!(
                !self.bool(module, a, env)? || self.bool(module, b, env)?
            )),
            ("iff", [a, b]) => Ok(json!(
                self.bool(module, a, env)? == self.bool(module, b, env)?
            )),
            ("eq" | "neq", [a, b]) => {
                let a = scalar(&self.eval(module, a, env, false)?)?;
                let b = scalar(&self.eval(module, b, env, false)?)?;
                Ok(json!((a == b) == (opcode == "eq")))
            }
            ("ilt" | "ilte" | "igt" | "igte", [a, b]) => {
                let (a, b) = (self.int(module, a, env)?, self.int(module, b, env)?);
                Ok(json!(match opcode {
                    "ilt" => a < b,
                    "ilte" => a <= b,
                    "igt" => a > b,
                    _ => a >= b,
                }))
            }
            ("iadd" | "isub" | "imul", [a, b]) => {
                let (a, b) = (self.int(module, a, env)?, self.int(module, b, env)?);
                match opcode {
                    "iadd" => a.checked_add(b),
                    "isub" => a.checked_sub(b),
                    _ => a.checked_mul(b),
                }
                .map(int)
                .ok_or_else(|| format!("`{opcode}` of {a} and {b} does not fit in 64 bits"))
            }
            ("iuminus", [a]) => {
                let a = self.int(module, a, env)?;
                a.checked_neg()
                    .map(int)
                    .ok_or_else(|| format!("-({a}) does not fit in 64 bits"))
            }
            ("Rec", _) => {
                let mut fields = Map::new();
                for pair in args.as_chunks::<2>().0 {
                    let name = pair[0]["value"].as_str().unwrap_or_default();
                    let value = self.eval(module, &pair[1], env, false);
                    fields.insert(name.to_string(), or_unknown(value));
                }
                Ok(Value::Object(fields))
            }
            ("field", [of, name]) => {
                let of = self.eval(module, of, env, false)?;
                field(&of, name["value"].as_str().unwrap_or_default())
            }
            ("with", [of, name, value]) => {
                let mut of = self.eval(module, of, env, false)?;
                let name = name["value"].as_str().unwrap_or_default();
                if !is_record(&of) || of.get(name).is_none() {
                    return Err(format!("no record with a field `{name}` to update"));
                }
                of[name] = or_unknown(self.eval(module, value, env, false));
                Ok(of)
            }
            ("variant", _) => match nullary_variant_expr(expr) {
                Some(Val::Enum(tag)) => Ok(json!({ "tag": tag, "value": { "#tup": [] } })),
                _ => Err("replay does not compute a variant with a payload".into()),
            },
            _ => Err(format!("replay does not compute `{opcode}`")),
        }
    }

    /// Notes the calls in `expr`, a branch that the step did not take.
    fn skip(&mut self, module: &str, expr: &Value) {
        self.not_taken = self
            .not_taken
            .saturating_add(self.on.calls.of(module, expr));
    }

    /// Notes why a part of the action does not run, for the case that the
    /// node state is set there.
    fn block(&mut self, why: &str) -> Got {
        self.blocked.get_or_insert_with(|| why.to_string());
        Err(why.to_string())
    }

    fn bool(&mut self, module: &str, expr: &Value, env: &mut Env) -> Result<bool, String> {
        let value = self.eval(module, expr, env, false)?;
        value.as_bool().ok_or_else(|| not_a("bool", &value))
    }

    fn int(&mut self, module: &str, expr: &Value, env: &mut Env) -> Result<i64, String> {
        let value = self.eval(module, expr, env, false)?;
        itf::int(&value).map_err(|_| not_a("64-bit int", &value))
    }
}

/// The field `name` of the record `of`, if replay knows it.
pub fn field(of: &Value, name: &str) -> Got {
    if let Some(path) = of[STEP].as_str() {
        return Ok(json!({ STEP: format!("{path}.{name}") }));
    }
    if !is_record(of) {
        return Err(not_a("record", of));
    }
    let value = of
        .get(name)
        .ok_or_else(|| format!("the record has no field `{name}`"))?;
    match value[UNKNOWN].as_str() {
        Some(why) => Err(why.to_string()),
        None => Ok(value.clone()),
    }
}

fn or_unknown(value: Got) -> Value {
    value.unwrap_or_else(|why| json!({ UNKNOWN: why }))
}

fn int(n: i64) -> Value {
    json!({ "#bigint": n.to_string() })
}

fn tag(value: &Value) -> Result<String, String> {
    itf::tag(value)
        .map(str::to_string)
        .map_err(|_| not_a("sum-type value", value))
}

/// A bool, an int or a variant without payload, in the one form that `==`
/// compares.
fn scalar(value: &Value) -> Got {
    if value.is_boolean() {
        Ok(value.clone())
    } else if let Ok(n) = itf::int(value) {
        Ok(int(n))
    } else if value["value"] == json!({ "#tup": [] }) {
        tag(value).map(Value::String)
    } else {
        Err(not_a("bool, int or variant without payload", value))
    }
}

fn not_a(want: &str, value: &Value) -> String {
    if value[STEP].is_string() {
        "it depends on what the `step` under test returns".to_string()
    } else {
        format!("replay found a value that is not a {want}")
    }
}

/// The parameter names of a definition, none for a plain expression.
fn params(expr: &Value) -> impl Iterator<Item = String> + '_ {
    expr["params"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|param| param["name"].as_str().unwrap_or_default().to_string())
}

fn lambda_body(expr: &Value) -> &Value {
    if expr["kind"] == "lambda" {
        &expr["expr"]
    } else {
        expr
    }
}

#[cfg(test)]
mod tests {
    use super::super::binding::SystemIr;
    use super::*;

    fn lit(n: i64) -> Value {
        json!({ "kind": "int", "value": n })
    }

    fn yes() -> Value {
        json!({ "kind": "bool", "value": true })
    }

    fn text(value: &str) -> Value {
        json!({ "kind": "str", "value": value })
    }

    fn name(name: &str) -> Value {
        json!({ "kind": "name", "name": name })
    }

    fn app<const N: usize>(opcode: &str, args: [Value; N]) -> Value {
        json!({ "kind": "app", "opcode": opcode, "args": args.to_vec() })
    }

    fn lambda(params: &[&str], body: Value) -> Value {
        let params: Vec<Value> = params.iter().map(|p| json!({ "name": p })).collect();
        json!({ "kind": "lambda", "params": params, "expr": body })
    }

    fn bind(qualifier: &str, name: &str, value: Value, body: Value) -> Value {
        json!({
            "kind": "let",
            "opdef": { "kind": "def", "qualifier": qualifier, "name": name, "expr": value },
            "expr": body,
        })
    }

    fn off() -> Value {
        app("variant", [text("Off"), app("Tup", [])])
    }

    fn rec(value: Value) -> Value {
        app("Rec", [text("a"), value])
    }

    fn get(of: Value, field: &str) -> Value {
        app("field", [of, text(field)])
    }

    fn step(input: Value) -> Value {
        app("N::step", [name("n"), input])
    }

    /// `n' = <call>.state`.
    fn store(call: Value) -> Value {
        app("assign", [name("n"), get(call, "state")])
    }

    /// The input of the node `n` on the action `tick`, whose body is `body`.
    /// Before the step `x` is 5, `on` is true, `cfg` is `{ lim: 3 }` and `mode`
    /// is `Off`. After it `x` is 9. The step picked 2 for `p` and none for `q`.
    fn run(body: Value) -> Got {
        let unit = json!({ "#tup": [] });
        let node = json!({ "mode": { "tag": "Off", "value": unit } });
        let state = |x: i64| {
            json!({
                "x": int(x), "on": true, "cfg": { "lim": int(3) }, "n": node,
                "mode": { "tag": "Off", "value": unit },
                "mbt::nondetPicks": {
                    "p": { "tag": "Some", "value": int(2) },
                    "q": { "tag": "None", "value": unit },
                },
            })
            .as_object()
            .unwrap()
            .clone()
        };
        let ir = SystemIr::for_test(
            &[("N", "node")],
            &["x", "on", "cfg", "n", "mode"],
            vec![
                (
                    "puredef",
                    "twice",
                    lambda(&["x"], app("iadd", [name("x"), name("x")])),
                ),
                ("puredef", "first", lambda(&["a", "b"], name("a"))),
                ("pureval", "LIMIT", app("imul", [lit(6), lit(7)])),
                ("val", "Off", off()),
                ("puredef", "elsewhere", lambda(&["k"], step(rec(name("k"))))),
                ("action", "act", lambda(&["v"], store(step(rec(name("v")))))),
                ("action", "tick", body),
            ],
        );
        Action {
            calls: &StepCalls::new(&ir, "node"),
            state_var: "n",
            name: "tick",
            picks: &ir.scan("node").picks["tick"],
            prev: &state(5),
            next: &state(9),
        }
        .input()
    }

    /// The input `a` when the action passes `value` for it.
    fn input(value: Value) -> Got {
        field(&run(store(step(rec(value))))?, "a")
    }

    fn assert_why(got: Got, why: &str) {
        let err = got.unwrap_err();
        assert!(err.contains(why), "no `{why}` in `{err}`");
    }

    #[test]
    fn computes_the_expressions_of_a_node_module() {
        let x = || name("x");
        let cfg = || name("cfg");
        for (expr, want) in [
            // A variable has its value before the step.
            (x(), int(5)),
            (app("iadd", [x(), lit(2)]), int(7)),
            (app("isub", [x(), lit(7)]), int(-2)),
            (app("imul", [x(), app("iuminus", [lit(3)])]), int(-15)),
            // 2^31 is no int32, but a value on the way may be larger.
            (
                app(
                    "isub",
                    [app("imul", [x(), lit(1 << 31)]), lit(10_737_418_239)],
                ),
                int(1),
            ),
            (app("ilt", [x(), lit(5)]), json!(false)),
            (app("ilte", [x(), lit(5)]), json!(true)),
            (app("igt", [x(), lit(5)]), json!(false)),
            (app("igte", [x(), lit(5)]), json!(true)),
            (app("eq", [x(), lit(5)]), json!(true)),
            (app("neq", [name("mode"), name("Off")]), json!(false)),
            (app("not", [name("on")]), json!(false)),
            (app("and", [name("on"), yes()]), json!(true)),
            (app("or", [app("not", [yes()]), name("on")]), json!(true)),
            (
                app("implies", [name("on"), app("not", [yes()])]),
                json!(false),
            ),
            (app("iff", [name("on"), yes()]), json!(true)),
            (app("ite", [name("on"), lit(1), lit(2)]), int(1)),
            (
                app(
                    "matchVariant",
                    [
                        name("mode"),
                        text("On"),
                        lambda(&["_"], lit(1)),
                        text("_"),
                        lambda(&["_"], lit(2)),
                    ],
                ),
                int(2),
            ),
            (get(cfg(), "lim"), int(3)),
            (get(app("with", [cfg(), text("lim"), x()]), "lim"), int(5)),
            (name("p"), int(2)),
            (name("LIMIT"), int(42)),
            // The parameter `x` of the helper hides the variable `x`.
            (app("twice", [lit(4)]), int(8)),
            (bind("val", "x", lit(1), name("x")), int(1)),
        ] {
            let body = bind(
                "nondet",
                "p",
                app("oneOf", [app("Set", [lit(2)])]),
                store(step(rec(expr.clone()))),
            );
            let got = run(body).and_then(|input| field(&input, "a"));
            assert_eq!(got, Ok(want), "{expr}");
        }
    }

    #[test]
    fn says_why_it_does_not_know_a_value() {
        let set = || app("Set", [name("x")]);
        for (expr, why) in [
            (app("size", [set()]), "`size`"),
            (app("next", [name("x")]), "`next`"),
            (app("List", [name("x")]), "`List`"),
            (app("idiv", [name("x"), lit(2)]), "`idiv`"),
            (app("iadd", [lit(i64::MAX), name("x")]), "64 bits"),
            (app("imul", [lit(i64::MAX), name("x")]), "64 bits"),
            (app("iuminus", [lit(i64::MIN)]), "64 bits"),
            (name("missing"), "`missing`"),
            (name("twice"), "passed as a value"),
            (app("eq", [name("cfg"), name("cfg")]), "not a bool, int"),
            (get(name("cfg"), "other"), "no field `other`"),
            // What is built on an unknown value is unknown.
            (
                app(
                    "ite",
                    [app("igt", [app("size", [set()]), lit(0)]), lit(1), lit(1)],
                ),
                "`size`",
            ),
            (
                bind(
                    "val",
                    "s",
                    app("size", [set()]),
                    app("iadd", [name("s"), lit(1)]),
                ),
                "`size`",
            ),
            // A name that is hidden has the hidden value nowhere.
            (app("twice", [app("size", [set()])]), "`size`"),
            (bind("nondet", "q", app("oneOf", [set()]), name("q")), "`q`"),
        ] {
            assert_why(input(expr), why);
        }
        // An unknown value that nothing reads does no harm.
        assert_eq!(
            input(app("first", [lit(1), app("size", [set()])])),
            Ok(int(1))
        );
    }

    #[test]
    fn one_unknown_field_leaves_the_others_known() {
        let input = run(store(step(app(
            "Rec",
            [text("a"), app("size", [name("x")]), text("b"), name("x")],
        ))))
        .unwrap();
        assert_why(field(&input, "a"), "`size`");
        assert_eq!(field(&input, "b"), Ok(int(5)));
    }

    #[test]
    fn a_name_that_the_action_picks_twice_is_unknown() {
        let pick = |body: Value| bind("nondet", "p", app("oneOf", [app("Set", [lit(2)])]), body);
        let inner = app("assign", [name("x"), name("p")]);
        let call = store(step(rec(name("p"))));
        let input = run(pick(app("actionAll", [call, pick(inner)]))).unwrap();
        assert_why(field(&input, "a"), "`nondet p` more than once");
    }

    #[test]
    fn follows_a_shared_action_with_its_arguments() {
        let act = |value: Value| run(app("act", [value])).and_then(|input| field(&input, "a"));
        assert_eq!(act(app("iadd", [name("x"), lit(1)])), Ok(int(6)));
        // The trace names `act` itself: nothing holds its parameter.
        let body = lambda(&["x"], store(step(rec(name("x")))));
        let input = run(body).unwrap();
        assert_why(field(&input, "a"), "action parameter `x`");
    }

    #[test]
    fn takes_the_call_whose_state_the_action_stores() {
        let call = |n: i64| step(rec(lit(n)));
        let unknown = || app("igt", [app("size", [name("x")]), lit(0)]);
        // The branch that the step took.
        let either = |cond: Value| app("ite", [cond, store(call(1)), store(call(2))]);
        assert_eq!(run(either(name("on"))), Ok(json!({ "a": int(1) })));
        assert_why(run(either(unknown())), "`size`");
        assert_why(
            run(app("actionAny", [store(call(1)), store(call(2))])),
            "`any`",
        );
        // The same call twice is one step, two that differ are not.
        let out = |call: Value| app("assign", [name("x"), get(get(call, "out"), "y")]);
        let both = |a: i64, b: i64| run(app("actionAll", [store(call(a)), out(call(b))]));
        assert_eq!(both(1, 1), Ok(json!({ "a": int(1) })));
        assert_why(both(1, 2), "more than once");
        // The node does not step, or not from the state in the trace.
        let keep = app(
            "ite",
            [app("not", [name("on")]), get(call(1), "state"), name("n")],
        );
        assert_why(run(app("assign", [name("n"), keep])), "another value");
        assert_why(run(app("assign", [name("x"), lit(1)])), "no `n'`");
        let twice = app("N::step", [get(call(1), "state"), rec(lit(1))]);
        assert_why(run(store(twice)), "more than once");
        let other = app(
            "N::step",
            [app("with", [name("n"), text("mode"), lit(1)]), rec(lit(1))],
        );
        assert_why(run(store(other)), "as the trace holds it");
        // A call that replay does not compute may be another one. One in a
        // branch that the step did not take is none.
        let hidden = "can call `step` too";
        let y = |n: i64| get(get(call(n), "out"), "y");
        let beside = |value: Value| {
            let set = app("assign", [name("x"), value]);
            run(app("actionAll", [set, store(call(1))]))
        };
        let ask = lambda(&["k"], step(rec(name("k"))));
        for value in [
            app("ite", [unknown(), y(2), lit(0)]),
            app("size", [app("Set", [y(2)])]),
            app("iadd", [app("size", [name("x")]), y(2)]),
            app("map", [app("Set", [lit(2)]), lambda(&["k"], y(2))]),
            bind("def", "ask", ask, get(app("ask", [lit(2)]), "out")),
            bind("nondet", "q", app("oneOf", [app("Set", [y(2)])]), lit(0)),
            app("W::elsewhere", [lit(2)]),
        ] {
            assert_why(beside(value), hidden);
        }
        let not_taken = app("ite", [name("on"), lit(0), y(2)]);
        assert_eq!(beside(not_taken), Ok(json!({ "a": int(1) })));
        // An input that the judged step makes is not known.
        let own = bind(
            "val",
            "r",
            call(1),
            app("eq", [get(name("r"), "out"), lit(1)]),
        );
        assert_why(run(store(step(rec(own)))), "more than once");
    }
}
