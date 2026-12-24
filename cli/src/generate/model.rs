//! Reads one node module from the Quint IR and checks it against the subset
//! that `slop gen` supports. Every rejection names the file, line and column.
//!
//! The IR comes from `quint parse --out --source-map`. Its ids match the
//! source map, and its typedefs keep the source order of fields and variants.
//! The inferred types of `quint typecheck --out` do not keep that order, so
//! this module types the expressions itself, from the annotations down.

use std::collections::HashMap;
use std::fmt;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

/// Where an IR node starts in the spec. `line` and `col` count from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loc {
    pub file: String,
    pub line: u64,
    pub col: u64,
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

/// The source map of `quint parse --source-map`, with paths relative to the project root.
pub struct SourceMap {
    /// File index -> repo-relative path with `/` separators.
    pub files: HashMap<String, String>,
    map: HashMap<String, (String, u64, u64, u64)>,
}

impl SourceMap {
    /// `relative` turns an absolute path from quint into a repo-relative one.
    pub fn from_json(json: &Value, relative: impl Fn(&str) -> Result<String>) -> Result<Self> {
        let index = json["sourceIndex"]
            .as_object()
            .context("the source map has no sourceIndex")?;
        let mut files = HashMap::new();
        for (key, path) in index {
            let path = path.as_str().context("a source path is not a string")?;
            files.insert(key.clone(), relative(path)?);
        }
        let mut map = HashMap::new();
        for (id, entry) in json["map"]
            .as_object()
            .context("the source map has no map")?
        {
            let file = entry[0].as_u64().map(|n| n.to_string()).unwrap_or_default();
            let start = &entry[1];
            map.insert(
                id.clone(),
                (
                    file,
                    start["line"].as_u64().unwrap_or(0),
                    start["col"].as_u64().unwrap_or(0),
                    start["index"].as_u64().unwrap_or(0),
                ),
            );
        }
        Ok(Self { files, map })
    }

    pub fn loc(&self, id: u64) -> Option<Loc> {
        let (file, line, col, _) = self.map.get(&id.to_string())?;
        Some(Loc {
            file: self.files.get(file)?.clone(),
            line: line + 1,
            col: col + 1,
        })
    }

    /// Sort key that puts IR nodes in source order.
    fn position(&self, id: u64) -> (String, u64) {
        self.map
            .get(&id.to_string())
            .map(|(file, _, _, index)| (self.files.get(file).cloned().unwrap_or_default(), *index))
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ty {
    Int,
    Bool,
    Enum(usize),
    Record(usize),
}

/// A sum type without payload.
#[derive(Debug)]
pub struct Enum {
    pub name: String,
    pub variants: Vec<String>,
}

/// A record type. `name` is the Quint type name, or `None` for a record that
/// only appears in an annotation or a literal.
#[derive(Debug)]
pub struct Record {
    pub name: Option<String>,
    pub fields: Vec<(String, Ty)>,
}

impl Record {
    pub fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|(f, _)| f == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub ty: Ty,
    pub kind: Kind,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Int(i32),
    Bool(bool),
    /// Enum index, variant index.
    Variant(usize, usize),
    /// A parameter or a `val` binding.
    Local(String),
    /// A module-level `val`, by index into `Module::defs`.
    Global(usize),
    Call(usize, Vec<Expr>),
    Neg(Box<Expr>),
    Arith(Arith, Box<Expr>, Box<Expr>),
    Cmp(Cmp, Box<Expr>, Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Scrutinee and arms. `None` is the `_` arm. The last arm is the default.
    Match(Box<Expr>, Vec<(Option<usize>, Expr)>),
    /// Field values in the order of the record type.
    Record(Vec<Expr>),
    Field(Box<Expr>, usize),
    /// Base record and the fields that change, by field index.
    With(Box<Expr>, Vec<(usize, Expr)>),
    /// `val name = value` then `body`. Only in statement position.
    Let(String, Box<Expr>, Box<Expr>),
}

#[derive(Debug)]
pub struct Def {
    pub name: String,
    /// Where the definition starts in the spec, for a comment in the output.
    pub loc: Option<Loc>,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub body: Expr,
}

/// A node or plant module in the subset, ready for an emitter.
#[derive(Debug)]
pub struct Module {
    pub name: String,
    /// Repo-relative path of the file that defines the module.
    pub file: String,
    /// Enums in source order.
    pub enums: Vec<Enum>,
    /// Records, every record after the records it contains.
    pub records: Vec<Record>,
    /// Definitions that `init` and `step` use, every one after the ones it uses.
    pub defs: Vec<Def>,
    pub state: usize,
    pub input: usize,
    pub output: usize,
    /// The record `{ state: State, out: Output }` that `step` returns.
    pub result: usize,
    pub init: usize,
    pub step: usize,
}

/// C11 keywords, GNU keywords, and macro names from `<stdbool.h>`,
/// `<stdint.h>` and `<stddef.h>`. A field with one of these names would not
/// compile, and a Rust emitter has its own list.
#[rustfmt::skip]
const RESERVED: &[&str] = &[
    "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else", "enum",
    "extern", "float", "for", "goto", "if", "inline", "int", "long", "register", "restrict",
    "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef", "union",
    "unsigned", "void", "volatile", "while", "bool", "true", "false", "asm", "typeof", "NULL",
    "INT32_MAX", "INT32_MIN", "INT64_MAX", "INT64_MIN", "UINT8_MAX",
];

/// True for a C keyword or a standard macro that a record field must not use.
/// The `<stdint.h>` limit macros have many widths, so match the family instead
/// of listing only the names the demo uses.
fn is_reserved_c_name(name: &str) -> bool {
    if RESERVED.contains(&name) {
        return true;
    }
    let limit = name
        .strip_suffix("_MAX")
        .or_else(|| name.strip_suffix("_MIN"));
    let Some(limit) = limit else {
        return false;
    };
    let family = limit
        .strip_prefix("UINT")
        .or_else(|| limit.strip_prefix("INT"));
    family.is_some_and(|kind| {
        !kind.is_empty()
            && kind
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    })
}

/// Reads module `name` from the IR of `quint parse`.
/// `node` asks for what every node module needs on top of a plant module:
/// `now_ms: int` in `Input` and a `mode` field of a sum type in `State`.
pub fn load(ir: &Value, map: &SourceMap, name: &str, node: bool) -> Result<Module> {
    let modules = ir["modules"].as_array().context("the IR has no modules")?;
    let module = modules.iter().find(|m| m["name"] == name).ok_or_else(|| {
        let names: Vec<_> = modules.iter().filter_map(|m| m["name"].as_str()).collect();
        anyhow!(
            "the spec has no module `{name}`. Its modules: {}",
            names.join(", ")
        )
    })?;
    let id = module["id"].as_u64().unwrap_or(0);
    let module_loc = map
        .loc(id)
        .with_context(|| format!("module `{name}` has no source location"))?;
    let mut reader = Reader::new(map, name, module_loc.file.clone());
    reader.read(module, &module_loc, node)
}

struct Reader<'a> {
    map: &'a SourceMap,
    module: String,
    file: String,
    typedefs: HashMap<String, &'a Value>,
    defs_json: HashMap<String, &'a Value>,
    /// Typedef name -> resolved type. `None` while it resolves, to catch cycles.
    resolved: HashMap<String, Option<Ty>>,
    enums: Vec<Enum>,
    records: Vec<Record>,
    record_keys: HashMap<Vec<(String, Ty)>, usize>,
    variants: HashMap<String, (usize, usize)>,
    defs: Vec<Def>,
    def_index: HashMap<String, Option<usize>>,
}

impl<'a> Reader<'a> {
    fn new(map: &'a SourceMap, module: &str, file: String) -> Self {
        Self {
            map,
            module: module.to_string(),
            file,
            typedefs: HashMap::new(),
            defs_json: HashMap::new(),
            resolved: HashMap::new(),
            enums: Vec::new(),
            records: Vec::new(),
            record_keys: HashMap::new(),
            variants: HashMap::new(),
            defs: Vec::new(),
            def_index: HashMap::new(),
        }
    }

    fn loc(&self, node: &Value) -> String {
        node["id"]
            .as_u64()
            .and_then(|id| self.map.loc(id))
            .map_or_else(|| self.file.clone(), |loc| loc.to_string())
    }

    fn fail<T>(&self, node: &Value, message: impl fmt::Display) -> Result<T> {
        bail!("{}: {message}", self.loc(node))
    }

    fn read(&mut self, module: &'a Value, loc: &Loc, node: bool) -> Result<Module> {
        let decls = module["declarations"]
            .as_array()
            .context("the module has no declarations")?;
        let mut typedefs: Vec<&Value> = Vec::new();
        for decl in decls {
            let name = decl["name"].as_str().unwrap_or_default();
            match decl["kind"].as_str() {
                Some("typedef") => {
                    if decl.get("type").is_none() {
                        return self.fail(
                            decl,
                            format!(
                                "type `{name}` has no definition. Uninterpreted types are outside the subset"
                            ),
                        );
                    }
                    typedefs.push(decl);
                    self.typedefs.insert(name.to_string(), decl);
                }
                Some("def") => {
                    if is_variant_constructor(decl) {
                        continue;
                    }
                    match decl["qualifier"].as_str() {
                        Some("pureval" | "puredef" | "val" | "def") => {}
                        other => {
                            return self.fail(
                                decl,
                                format!(
                                    "`{} {name}` is outside the subset. A node module holds only `type`, `val` and `def`",
                                    other.unwrap_or("?")
                                ),
                            );
                        }
                    }
                    self.defs_json.insert(name.to_string(), decl);
                }
                Some(kind) => {
                    return self.fail(
                        decl,
                        format!(
                            "a `{kind}` declaration is outside the subset. A node module holds only `type`, `val` and `def`"
                        ),
                    );
                }
                None => return self.fail(decl, "a declaration without a kind"),
            }
        }

        // Enums and named records in source order, so the output follows the spec.
        typedefs.sort_by_key(|d| self.map.position(d["id"].as_u64().unwrap_or(0)));
        for decl in &typedefs {
            let name = decl["name"].as_str().unwrap_or_default();
            self.typedef(name, decl)?;
        }

        let need_record = |reader: &Self, name: &str| -> Result<usize> {
            match reader.resolved.get(name) {
                Some(Some(Ty::Record(r))) => Ok(*r),
                Some(_) => bail!(
                    "{loc}: `{name}` in module `{}` must be a record type",
                    reader.module
                ),
                None => bail!(
                    "{loc}: module `{}` must define `type {name}`",
                    reader.module
                ),
            }
        };
        let state = need_record(self, "State")?;
        let input = need_record(self, "Input")?;
        let output = need_record(self, "Output")?;
        if node {
            match self.records[input]
                .fields
                .iter()
                .find(|(f, _)| f == "now_ms")
            {
                Some((_, Ty::Int)) => {}
                _ => bail!(
                    "{loc}: `Input` of module `{}` must have a field `now_ms: int`. Time is an input",
                    self.module
                ),
            }
            match self.records[state].fields.iter().find(|(f, _)| f == "mode") {
                Some((_, Ty::Enum(_))) => {}
                _ => bail!(
                    "{loc}: `State` of module `{}` must have a field `mode` of a sum type. The diagram and `state_id` use it",
                    self.module
                ),
            }
        }

        for (name, signature) in [
            ("init", "pure val init: State"),
            (
                "step",
                "pure def step(s: State, i: Input): { state: State, out: Output }",
            ),
        ] {
            if !self.defs_json.contains_key(name) {
                bail!("{loc}: module `{}` must define `{signature}`", self.module);
            }
        }
        let init = self.def("init")?;
        let step = self.def("step")?;
        let result = self.result_record(state, output);
        let init_def = &self.defs[init];
        if !init_def.params.is_empty() || init_def.ret != Ty::Record(state) {
            bail!(
                "{loc}: `init` of module `{}` must be `pure val init: State`",
                self.module
            );
        }
        let step_def = &self.defs[step];
        let params: Vec<Ty> = step_def.params.iter().map(|(_, t)| *t).collect();
        if params != [Ty::Record(state), Ty::Record(input)]
            || Some(step_def.ret) != result.map(Ty::Record)
        {
            bail!(
                "{loc}: `step` of module `{}` must be `pure def step(s: State, i: Input): {{ state: State, out: Output }}`",
                self.module
            );
        }
        let result = result.context("unreachable: step returns the result record")?;

        Ok(Module {
            name: self.module.clone(),
            file: self.file.clone(),
            enums: std::mem::take(&mut self.enums),
            records: std::mem::take(&mut self.records),
            defs: std::mem::take(&mut self.defs),
            state,
            input,
            output,
            result,
            init,
            step,
        })
    }

    fn result_record(&self, state: usize, output: usize) -> Option<usize> {
        let mut key = vec![
            ("out".to_string(), Ty::Record(output)),
            ("state".to_string(), Ty::Record(state)),
        ];
        key.sort();
        self.record_keys.get(&key).copied()
    }

    fn typedef(&mut self, name: &str, decl: &'a Value) -> Result<Ty> {
        match self.resolved.get(name) {
            Some(Some(ty)) => return Ok(*ty),
            Some(None) => return self.fail(decl, format!("type `{name}` refers to itself")),
            None => {}
        }
        self.resolved.insert(name.to_string(), None);
        let body = &decl["type"];
        let ty = if body["kind"] == "sum" {
            let mut variants = Vec::new();
            for field in row_fields(body) {
                let label = field["fieldName"].as_str().unwrap_or_default().to_string();
                let payload = &field["fieldType"];
                let empty = payload["kind"] == "tup" && row_fields(payload).is_empty();
                if !empty {
                    return self.fail(
                        decl,
                        format!(
                            "variant `{label}` of `{name}` has a payload. Sum types must not carry data"
                        ),
                    );
                }
                variants.push(label);
            }
            let index = self.enums.len();
            for (i, label) in variants.iter().enumerate() {
                self.variants.insert(label.clone(), (index, i));
            }
            self.enums.push(Enum {
                name: name.to_string(),
                variants,
            });
            Ty::Enum(index)
        } else {
            self.ty(body, Some(name))?
        };
        self.resolved.insert(name.to_string(), Some(ty));
        Ok(ty)
    }

    /// Resolves a type. `name` names a record that a typedef defines.
    fn ty(&mut self, node: &'a Value, name: Option<&str>) -> Result<Ty> {
        match node["kind"].as_str().unwrap_or_default() {
            "int" => Ok(Ty::Int),
            "bool" => Ok(Ty::Bool),
            "const" => {
                let target = node["name"].as_str().unwrap_or_default();
                match self.typedefs.get(target).copied() {
                    Some(decl) => self.typedef(target, decl),
                    None => self.fail(node, format!("type `{target}` is outside the subset")),
                }
            }
            "rec" => {
                if node["fields"]["other"]["kind"] != "empty" {
                    return self.fail(
                        node,
                        "a record type with a row variable is outside the subset",
                    );
                }
                let mut fields = Vec::new();
                for field in row_fields(node) {
                    let field_name = field["fieldName"].as_str().unwrap_or_default();
                    if is_reserved_c_name(field_name) {
                        return self.fail(
                            node,
                            format!("field `{field_name}` has a name that C reserves. Rename it"),
                        );
                    }
                    let ty = self.ty(&field["fieldType"], None)?;
                    fields.push((field_name.to_string(), ty));
                }
                if fields.is_empty() {
                    return self.fail(node, "an empty record is outside the subset");
                }
                Ok(Ty::Record(self.record(fields, name)))
            }
            "sum" => self.fail(
                node,
                "declare a sum type with `type Name = A | B`. An inline sum type is outside the subset",
            ),
            "str" => self.fail(
                node,
                "`str` is outside the subset. Use `int`, `bool`, sum types and records",
            ),
            "set" | "list" | "fun" | "tup" | "oper" | "var" => self.fail(
                node,
                format!(
                    "type kind `{}` is outside the subset. Use `int`, `bool`, sum types and records",
                    node["kind"].as_str().unwrap_or_default()
                ),
            ),
            other => self.fail(node, format!("type kind `{other}` is outside the subset")),
        }
    }

    /// Finds the record with these fields, or adds it. Records match by their
    /// fields, so the same record shape is one C type.
    fn record(&mut self, fields: Vec<(String, Ty)>, name: Option<&str>) -> usize {
        let mut key = fields.clone();
        key.sort();
        if let Some(index) = self.record_keys.get(&key) {
            let record = &mut self.records[*index];
            if record.name.is_none() {
                record.name = name.map(str::to_string);
            }
            return *index;
        }
        let index = self.records.len();
        self.records.push(Record {
            name: name.map(str::to_string),
            fields,
        });
        self.record_keys.insert(key, index);
        index
    }

    /// Reads a module-level definition and the ones it uses.
    fn def(&mut self, name: &str) -> Result<usize> {
        match self.def_index.get(name) {
            Some(Some(index)) => return Ok(*index),
            Some(None) => bail!("`{name}` refers to itself"),
            None => {}
        }
        let decl = *self
            .defs_json
            .get(name)
            .ok_or_else(|| anyhow!("module `{}` defines no `{name}`", self.module))?;
        self.def_index.insert(name.to_string(), None);

        let annotation = decl.get("typeAnnotation");
        let body = &decl["expr"];
        let (params, body) = if body["kind"] == "lambda" {
            let mut params = Vec::new();
            for param in body["params"].as_array().into_iter().flatten() {
                let pname = param["name"].as_str().unwrap_or_default();
                let Some(t) = param.get("typeAnnotation") else {
                    return self.fail(
                        param,
                        format!("annotate the type of parameter `{pname}` of `{name}`"),
                    );
                };
                params.push((pname.to_string(), self.ty(t, None)?));
            }
            (params, &body["expr"])
        } else {
            (Vec::new(), body)
        };
        let declared = match annotation {
            Some(t) if t["kind"] == "oper" => Some(self.ty(&t["res"], None)?),
            Some(t) => Some(self.ty(t, None)?),
            None => None,
        };
        let mut env: Vec<(String, Ty)> = params.clone();
        let expr = self.expr(body, &mut env)?;
        if let Some(declared) = declared
            && declared != expr.ty
        {
            return self.fail(
                body,
                format!("`{name}` does not have the type that its annotation gives"),
            );
        }
        self.statement_lets(&expr, true, body)?;
        let index = self.defs.len();
        self.defs.push(Def {
            name: name.to_string(),
            loc: decl["id"].as_u64().and_then(|id| self.map.loc(id)),
            params,
            ret: expr.ty,
            body: expr,
        });
        self.def_index.insert(name.to_string(), Some(index));
        Ok(index)
    }

    /// A `val` binding may only stand where a statement can: the body of a
    /// definition, the value or body of another `val`, or a branch of an
    /// `if` or `match` that stands there itself.
    fn statement_lets(&self, expr: &Expr, statement: bool, at: &Value) -> Result<()> {
        let sub = |e: &Expr, s: bool| self.statement_lets(e, s, at);
        match &expr.kind {
            Kind::Let(_, value, body) => {
                if !statement {
                    return self.fail(
                        at,
                        "a `val` binding inside an expression is outside the subset. Bind it before the expression",
                    );
                }
                sub(value, true)?;
                sub(body, true)
            }
            Kind::If(c, t, e) => {
                sub(c, false)?;
                sub(t, statement)?;
                sub(e, statement)
            }
            Kind::Match(scrutinee, arms) => {
                sub(scrutinee, false)?;
                arms.iter().try_for_each(|(_, e)| sub(e, statement))
            }
            Kind::Int(_) | Kind::Bool(_) | Kind::Variant(..) | Kind::Local(_) | Kind::Global(_) => {
                Ok(())
            }
            Kind::Call(_, args) | Kind::And(args) | Kind::Or(args) | Kind::Record(args) => {
                args.iter().try_for_each(|e| sub(e, false))
            }
            Kind::Neg(e) | Kind::Not(e) | Kind::Field(e, _) => sub(e, false),
            Kind::Arith(_, a, b) | Kind::Cmp(_, a, b) => {
                sub(a, false)?;
                sub(b, false)
            }
            Kind::With(base, updates) => {
                sub(base, false)?;
                updates.iter().try_for_each(|(_, e)| sub(e, false))
            }
        }
    }

    fn expr(&mut self, node: &'a Value, env: &mut Vec<(String, Ty)>) -> Result<Expr> {
        match node["kind"].as_str().unwrap_or_default() {
            "int" => {
                let value = int_value(&node["value"]);
                match value.and_then(|v| i32::try_from(v).ok()) {
                    Some(v) => Ok(Expr {
                        ty: Ty::Int,
                        kind: Kind::Int(v),
                    }),
                    None => self.fail(
                        node,
                        "this integer does not fit in 32 bits. Generated code uses int32_t",
                    ),
                }
            }
            "bool" => Ok(Expr {
                ty: Ty::Bool,
                kind: Kind::Bool(node["value"].as_bool().unwrap_or(false)),
            }),
            "name" => self.name(node, env),
            "app" => self.app(node, env),
            "let" => {
                let opdef = &node["opdef"];
                let name = opdef["name"].as_str().unwrap_or_default().to_string();
                if opdef["expr"]["kind"] == "lambda" {
                    return self.fail(
                        node,
                        format!(
                            "local operator `{name}` is outside the subset. Define it at module level"
                        ),
                    );
                }
                if !matches!(opdef["qualifier"].as_str(), Some("val" | "pureval")) {
                    return self.fail(node, format!("`{name}` must be a `val` binding"));
                }
                let value = self.expr(&opdef["expr"], env)?;
                if let Some(t) = opdef.get("typeAnnotation") {
                    let declared = self.ty(t, None)?;
                    if declared != value.ty {
                        return self.fail(
                            node,
                            format!("`{name}` does not have the type that its annotation gives"),
                        );
                    }
                }
                env.push((name.clone(), value.ty));
                let body = self.expr(&node["expr"], env);
                env.pop();
                let body = body?;
                Ok(Expr {
                    ty: body.ty,
                    kind: Kind::Let(name, Box::new(value), Box::new(body)),
                })
            }
            "str" => self.fail(node, "strings are outside the subset"),
            "lambda" => self.fail(node, "an anonymous operator is outside the subset"),
            other => self.fail(
                node,
                format!("expression kind `{other}` is outside the subset"),
            ),
        }
    }

    fn name(&mut self, node: &'a Value, env: &[(String, Ty)]) -> Result<Expr> {
        let name = node["name"].as_str().unwrap_or_default();
        if let Some((_, ty)) = env.iter().rev().find(|(n, _)| n == name) {
            return Ok(Expr {
                ty: *ty,
                kind: Kind::Local(name.to_string()),
            });
        }
        if let Some(&(e, v)) = self.variants.get(name) {
            return Ok(Expr {
                ty: Ty::Enum(e),
                kind: Kind::Variant(e, v),
            });
        }
        if self.defs_json.contains_key(name) {
            let index = self
                .def(name)
                .map_err(|e| anyhow!("{}: {e:#}", self.loc(node)))?;
            let def = &self.defs[index];
            if !def.params.is_empty() {
                return self.fail(
                    node,
                    format!("operator `{name}` used as a value is outside the subset"),
                );
            }
            return Ok(Expr {
                ty: def.ret,
                kind: Kind::Global(index),
            });
        }
        self.fail(
            node,
            format!(
                "`{name}` is outside the subset. A node module may use only its own definitions"
            ),
        )
    }

    fn app(&mut self, node: &'a Value, env: &mut Vec<(String, Ty)>) -> Result<Expr> {
        let opcode = node["opcode"].as_str().unwrap_or_default();
        let args: Vec<&'a Value> = node["args"]
            .as_array()
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let arity = |n: usize| -> Result<()> {
            if args.len() == n {
                Ok(())
            } else {
                bail!("{}: `{opcode}` expects {n} arguments", self.loc(node))
            }
        };
        match opcode {
            "iadd" | "isub" | "imul" => {
                arity(2)?;
                let a = self.typed(args[0], env, Ty::Int, opcode)?;
                let b = self.typed(args[1], env, Ty::Int, opcode)?;
                let op = match opcode {
                    "iadd" => Arith::Add,
                    "isub" => Arith::Sub,
                    _ => Arith::Mul,
                };
                Ok(Expr {
                    ty: Ty::Int,
                    kind: Kind::Arith(op, Box::new(a), Box::new(b)),
                })
            }
            "iuminus" => {
                arity(1)?;
                let a = self.typed(args[0], env, Ty::Int, opcode)?;
                if let Kind::Int(v) = a.kind
                    && let Some(neg) = v.checked_neg()
                {
                    return Ok(Expr {
                        ty: Ty::Int,
                        kind: Kind::Int(neg),
                    });
                }
                Ok(Expr {
                    ty: Ty::Int,
                    kind: Kind::Neg(Box::new(a)),
                })
            }
            "ilt" | "ilte" | "igt" | "igte" => {
                arity(2)?;
                let a = self.typed(args[0], env, Ty::Int, opcode)?;
                let b = self.typed(args[1], env, Ty::Int, opcode)?;
                let op = match opcode {
                    "ilt" => Cmp::Lt,
                    "ilte" => Cmp::Le,
                    "igt" => Cmp::Gt,
                    _ => Cmp::Ge,
                };
                Ok(Expr {
                    ty: Ty::Bool,
                    kind: Kind::Cmp(op, Box::new(a), Box::new(b)),
                })
            }
            "eq" | "neq" => {
                arity(2)?;
                let a = self.expr(args[0], env)?;
                let b = self.expr(args[1], env)?;
                if a.ty != b.ty {
                    return self.fail(node, "the two sides of `==` have different types");
                }
                if let Ty::Record(_) = a.ty {
                    return self.fail(
                        node,
                        "`==` on records is outside the subset. Compare the fields",
                    );
                }
                let op = if opcode == "eq" { Cmp::Eq } else { Cmp::Ne };
                Ok(Expr {
                    ty: Ty::Bool,
                    kind: Kind::Cmp(op, Box::new(a), Box::new(b)),
                })
            }
            "and" | "or" => {
                let mut items = Vec::new();
                for arg in &args {
                    let item = self.typed(arg, env, Ty::Bool, opcode)?;
                    // `a and b and c` arrives nested. Keep it flat.
                    match item.kind {
                        Kind::And(inner) if opcode == "and" => items.extend(inner),
                        Kind::Or(inner) if opcode == "or" => items.extend(inner),
                        kind => items.push(Expr { ty: Ty::Bool, kind }),
                    }
                }
                let kind = if opcode == "and" {
                    Kind::And(items)
                } else {
                    Kind::Or(items)
                };
                Ok(Expr { ty: Ty::Bool, kind })
            }
            "not" => {
                arity(1)?;
                let a = self.typed(args[0], env, Ty::Bool, opcode)?;
                Ok(Expr {
                    ty: Ty::Bool,
                    kind: Kind::Not(Box::new(a)),
                })
            }
            "ite" => {
                arity(3)?;
                let c = self.typed(args[0], env, Ty::Bool, "if")?;
                let t = self.expr(args[1], env)?;
                let e = self.expr(args[2], env)?;
                if t.ty != e.ty {
                    return self.fail(node, "the branches of this `if` have different types");
                }
                Ok(Expr {
                    ty: t.ty,
                    kind: Kind::If(Box::new(c), Box::new(t), Box::new(e)),
                })
            }
            "matchVariant" => self.match_variant(node, &args, env),
            "Rec" => {
                if !args.len().is_multiple_of(2) || args.is_empty() {
                    return self.fail(node, "a malformed record literal");
                }
                let mut fields = Vec::new();
                let mut values = Vec::new();
                for pair in args.chunks(2) {
                    let field = pair[0]["value"].as_str().unwrap_or_default().to_string();
                    let value = self.expr(pair[1], env)?;
                    fields.push((field, value.ty));
                    values.push((
                        pair[0]["value"].as_str().unwrap_or_default().to_string(),
                        value,
                    ));
                }
                for (field, _) in &fields {
                    if is_reserved_c_name(field.as_str()) {
                        return self.fail(
                            node,
                            format!("field `{field}` has a name that C reserves. Rename it"),
                        );
                    }
                }
                let record = self.record(fields, None);
                let order: Vec<String> = self.records[record]
                    .fields
                    .iter()
                    .map(|(f, _)| f.clone())
                    .collect();
                let mut ordered = Vec::new();
                for field in order {
                    let at = values
                        .iter()
                        .position(|(f, _)| *f == field)
                        .context("unreachable: record fields")?;
                    ordered.push(values.remove(at).1);
                }
                Ok(Expr {
                    ty: Ty::Record(record),
                    kind: Kind::Record(ordered),
                })
            }
            "field" => {
                arity(2)?;
                let base = self.expr(args[0], env)?;
                let field = args[1]["value"].as_str().unwrap_or_default();
                let Ty::Record(r) = base.ty else {
                    return self.fail(node, format!("`.{field}` on a value that is not a record"));
                };
                let Some(index) = self.records[r].field(field) else {
                    return self.fail(node, format!("the record has no field `{field}`"));
                };
                let ty = self.records[r].fields[index].1;
                Ok(Expr {
                    ty,
                    kind: Kind::Field(Box::new(base), index),
                })
            }
            "with" => {
                arity(3)?;
                let base = self.expr(args[0], env)?;
                let field = args[1]["value"].as_str().unwrap_or_default();
                let value = self.expr(args[2], env)?;
                let Ty::Record(r) = base.ty else {
                    return self.fail(
                        node,
                        format!("`{field}` update on a value that is not a record"),
                    );
                };
                let Some(index) = self.records[r].field(field) else {
                    return self.fail(node, format!("the record has no field `{field}`"));
                };
                if self.records[r].fields[index].1 != value.ty {
                    return self.fail(
                        node,
                        format!("the new value of `{field}` has the wrong type"),
                    );
                }
                let ty = base.ty;
                // `{ ...s, a: 1, b: 2 }` is with(with(s, a, 1), b, 2). Flatten it into one update.
                let (base, mut updates) = match base.kind {
                    Kind::With(inner, updates) => (inner, updates),
                    kind => (Box::new(Expr { ty, kind }), Vec::new()),
                };
                updates.retain(|(i, _)| *i != index);
                updates.push((index, value));
                // An update of every field reads nothing of the base. As a record
                // literal it leaves no unused parameter in the generated code.
                if updates.len() == self.records[r].fields.len() {
                    updates.sort_by_key(|(i, _)| *i);
                    let values = updates.into_iter().map(|(_, value)| value).collect();
                    return Ok(Expr {
                        ty,
                        kind: Kind::Record(values),
                    });
                }
                Ok(Expr {
                    ty,
                    kind: Kind::With(base, updates),
                })
            }
            "idiv" | "imod" | "ipow" => self.fail(
                node,
                format!(
                    "`{}` is outside the subset. In C, division by zero and overflow are undefined behavior, and a Quint error is not",
                    match opcode {
                        "idiv" => "/",
                        "imod" => "%",
                        _ => "^",
                    }
                ),
            ),
            _ => {
                if self.defs_json.contains_key(opcode) {
                    let index = self
                        .def(opcode)
                        .map_err(|e| anyhow!("{}: {e:#}", self.loc(node)))?;
                    let params: Vec<Ty> = self.defs[index].params.iter().map(|(_, t)| *t).collect();
                    if params.len() != args.len() {
                        return self.fail(
                            node,
                            format!("`{opcode}` expects {} arguments", params.len()),
                        );
                    }
                    let mut values = Vec::new();
                    for (arg, ty) in args.iter().zip(params) {
                        values.push(self.typed(arg, env, ty, opcode)?);
                    }
                    let ret = self.defs[index].ret;
                    return Ok(Expr {
                        ty: ret,
                        kind: Kind::Call(index, values),
                    });
                }
                self.fail(node, format!("operator `{opcode}` is outside the subset"))
            }
        }
    }

    fn typed(
        &mut self,
        node: &'a Value,
        env: &mut Vec<(String, Ty)>,
        ty: Ty,
        what: &str,
    ) -> Result<Expr> {
        let expr = self.expr(node, env)?;
        if expr.ty != ty {
            return self.fail(node, format!("an argument of `{what}` has the wrong type"));
        }
        Ok(expr)
    }

    fn match_variant(
        &mut self,
        node: &'a Value,
        args: &[&'a Value],
        env: &mut Vec<(String, Ty)>,
    ) -> Result<Expr> {
        let scrutinee = self.expr(args[0], env)?;
        let Ty::Enum(e) = scrutinee.ty else {
            return self.fail(node, "`match` on a value that is not a sum type");
        };
        let mut arms: Vec<(Option<usize>, Expr)> = Vec::new();
        for pair in args[1..].chunks(2) {
            let [label, lambda] = pair else {
                return self.fail(node, "a malformed `match`");
            };
            let label = label["value"].as_str().unwrap_or_default();
            let variant = if label == "_" {
                None
            } else {
                match self.enums[e].variants.iter().position(|v| v == label) {
                    Some(v) => Some(v),
                    None => {
                        return self.fail(
                            lambda,
                            format!("`{label}` is not a variant of `{}`", self.enums[e].name),
                        );
                    }
                }
            };
            let body = self.expr(&lambda["expr"], env)?;
            if let Some(v) = variant
                && arms.iter().any(|(seen, _)| *seen == Some(v))
            {
                return self.fail(
                    lambda,
                    format!("`{label}` appears in more than one arm. A `match` needs one arm each"),
                );
            }
            if let Some((_, first)) = arms.first()
                && first.ty != body.ty
            {
                return self.fail(lambda, "the arms of this `match` have different types");
            }
            arms.push((variant, body));
        }
        let covered = arms.iter().any(|(v, _)| v.is_none())
            || (0..self.enums[e].variants.len()).all(|v| arms.iter().any(|(a, _)| *a == Some(v)));
        if !covered || arms.is_empty() {
            return self.fail(node, "this `match` does not cover every variant");
        }
        // The `_` arm, if any, becomes the default. Arms after it never run.
        if let Some(wild) = arms.iter().position(|(v, _)| v.is_none()) {
            arms.truncate(wild + 1);
        }
        let ty = arms[0].1.ty;
        Ok(Expr {
            ty,
            kind: Kind::Match(Box::new(scrutinee), arms),
        })
    }
}

/// The automatic `val Boot: Mode = variant("Boot", Tup())` of a sum type.
fn is_variant_constructor(decl: &Value) -> bool {
    decl["expr"]["kind"] == "app" && decl["expr"]["opcode"] == "variant"
}

fn row_fields(node: &Value) -> Vec<&Value> {
    node["fields"]["fields"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

/// Quint writes big integers as strings or as `{ "$bigint": "..." }`.
fn int_value(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .or_else(|| value["$bigint"].as_str().and_then(|s| s.parse().ok()))
}
