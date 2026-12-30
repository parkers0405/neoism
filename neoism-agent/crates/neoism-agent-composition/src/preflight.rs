//! Small, conservative receiver preflight over the already-owned AST. Not a JS
//! type system: host data, object properties and user-function results stay unknown.
use crate::{
    lower::{diagnostic, BindingKey, BindingTarget, Expr, Pattern, PatternMode, Stmt, E, S},
    members::{self, Receiver},
    Diagnostic, Limits,
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty<'a> {
    PendingForBinding,
    Unknown,
    String,
    Array,
    Object,
    Number,
    BigInt,
    Bool,
    Null,
    Undefined,
    Function,
    RegExp,
    Date,
    TextEncoder,
    TextDecoder,
    Uint8Array,
    WideArray,
    ArrayBuffer,
    NodeBuffer,
    Url,
    SearchParams,
    Headers,
    Map,
    WeakMap,
    WeakSet,
    Set,
    CollectionIterator,
    Tools,
    Builtin(&'static str),
    Method(Receiver, &'a str),
}
#[derive(Clone)]
struct Env<'a> {
    scopes: Vec<BTreeMap<&'a str, (Ty<'a>, bool)>>,
    unstable: bool,
}
impl<'a> Env<'a> {
    fn get(&self, name: &str) -> Ty<'a> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).map(|v| v.0))
            .unwrap_or(Ty::Unknown)
    }
    fn forget_mutable(&mut self) {
        self.unstable = true;
        for scope in &mut self.scopes {
            for (ty, constant) in scope.values_mut() {
                if !*constant {
                    *ty = Ty::Unknown;
                }
            }
        }
    }
    fn set(&mut self, name: &str, ty: Ty<'a>) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some((previous, constant)) = scope.get_mut(name) {
                if !*constant {
                    *previous = if self.unstable { Ty::Unknown } else { ty };
                }
                break;
            }
        }
    }
}
pub(crate) fn check(
    code: &str,
    body: &[Stmt],
    limits: &Limits,
) -> Result<usize, Diagnostic> {
    let mut check = Check {
        code,
        limits,
        steps: 0,
        bytes: 0,
    };
    check.reserve(64, 0)?;
    let mut env = Env {
        scopes: vec![BTreeMap::new()],
        unstable: false,
    };
    check.list(body, &mut env, 0)?;
    Ok(check.bytes)
}
struct Check<'c> {
    code: &'c str,
    limits: &'c Limits,
    steps: u64,
    bytes: usize,
}
impl Check<'_> {
    fn step(&mut self, at: usize, depth: usize) -> Result<(), Diagnostic> {
        self.steps = self.steps.saturating_add(1);
        let too_deep = depth >= self.limits.max_depth.min(64);
        if self.limits.max_steps.is_some_and(|max| self.steps > max) || too_deep {
            return Err(diagnostic(
                self.code,
                at,
                "limit",
                if too_deep { "Preflight nesting too deep" } else { "Preflight exceeds host step policy" },
            ));
        }
        Ok(())
    }
    fn reserve(&mut self, bytes: usize, at: usize) -> Result<(), Diagnostic> {
        self.bytes = self.bytes.saturating_add(bytes);
        if self
            .bytes
            .saturating_add(self.code.len().saturating_mul(64))
            > self.limits.allocation_limit()
        {
            return Err(diagnostic(
                self.code,
                at,
                "limit",
                "Static preflight allocation limit exceeded",
            ));
        }
        Ok(())
    }
    fn clone_env<'a>(&mut self, env: &Env<'a>, at: usize) -> Result<Env<'a>, Diagnostic> {
        self.reserve(
            env.scopes.len().saturating_mul(64).saturating_add(
                env.scopes
                    .iter()
                    .map(|scope| scope.len().saturating_mul(128))
                    .sum(),
            ),
            at,
        )?;
        Ok(env.clone())
    }
    fn scope<'a>(&mut self, env: &mut Env<'a>, at: usize) -> Result<(), Diagnostic> {
        self.reserve(64, at)?;
        env.scopes.push(BTreeMap::new());
        Ok(())
    }
    fn bind<'a>(
        &mut self,
        env: &mut Env<'a>,
        name: &'a str,
        ty: Ty<'a>,
        constant: bool,
        at: usize,
    ) -> Result<(), Diagnostic> {
        self.reserve(128, at)?;
        env.scopes.last_mut().unwrap().insert(
            name,
            (
                if !constant && env.unstable {
                    Ty::Unknown
                } else {
                    ty
                },
                constant,
            ),
        );
        Ok(())
    }
    fn list<'a>(
        &mut self,
        body: &'a [Stmt],
        env: &mut Env<'a>,
        depth: usize,
    ) -> Result<(), Diagnostic> {
        for stmt in body {
            self.stmt(stmt, env, depth + 1)?;
        }
        Ok(())
    }
    fn pattern<'a>(
        &mut self,
        pattern: &'a Pattern,
        env: &mut Env<'a>,
        constant: bool,
        at: usize,
        depth: usize,
    ) -> Result<(), Diagnostic> {
        self.walk_pattern(pattern, env, PatternMode::Declare(constant), at, depth)
    }
    fn walk_pattern<'a>(
        &mut self,
        pattern: &'a Pattern,
        env: &mut Env<'a>,
        mode: PatternMode,
        at: usize,
        depth: usize,
    ) -> Result<(), Diagnostic> {
        self.step(at, depth)?;
        if let Some((target, init)) = pattern.member_target() {
            self.expr(target, env, depth + usize::from(init.is_some()))?;
            if let Some(init) = init {
                self.expr(init, env, depth + 1)?;
                env.forget_mutable();
            }
            return Ok(());
        }
        match pattern {
            Pattern::Name(name) => match mode {
                PatternMode::Declare(constant) => self.bind(env, name, Ty::Unknown, constant, at)?,
                PatternMode::Assign if env.get(name) == Ty::PendingForBinding => return Err(diagnostic(self.code, at, "unsupported", "Cannot assign a pending for binding")),
                PatternMode::Assign => env.set(name, Ty::Unknown),
            },
            Pattern::Object(properties) | Pattern::ObjectRest(properties, _) => {
                for (_, child) in properties {
                    self.walk_pattern(child, env, mode, at, depth + 1)?;
                }
            }
            Pattern::ComputedObject(properties, _) => {
                for (key, child) in properties {
                    if let BindingKey::Computed(expr) = key {
                        self.expr(expr, env, depth + 1)?;
                    }
                    self.walk_pattern(child, env, mode, at, depth + 1)?;
                }
            }
            Pattern::Array(items) | Pattern::ArrayRest(items, _) => {
                for item in items {
                    if let Some(child) = item {
                        self.walk_pattern(child, env, mode, at, depth + 1)?;
                    } else {
                        self.step(at, depth + 1)?;
                    }
                }
            }
            Pattern::Default(child, expr) => {
                self.expr(expr, env, depth + 1)?;
                // The initializer may supply a value, so don't propagate facts
                // from just the path that evaluates the default.
                env.forget_mutable();
                self.walk_pattern(child, env, mode, at, depth + 1)?;
            }
            Pattern::Member(_) => unreachable!("handled above"),
        }
        if let Some(rest) = pattern.rest() {
            self.walk_pattern(rest, env, mode, at, depth + 1)?;
        }
        Ok(())
    }
    fn stmt<'a>(
        &mut self,
        stmt: &'a Stmt,
        env: &mut Env<'a>,
        depth: usize,
    ) -> Result<(), Diagnostic> {
        self.step(stmt.at, depth)?;
        match &stmt.kind {
            S::Empty | S::Break | S::Continue | S::BreakTo(_) | S::ContinueTo(_) => {}
            S::Label(body) => {
                self.stmt(body, env, depth + 1)?;
                // A break can skip assignments inside the body.
                env.forget_mutable();
            }
            S::Expr(expr) | S::Throw(expr) | S::YieldStar(expr) => {
                self.expr(expr, env, depth + 1)?;
            }
            S::Return(expr) | S::Yield(expr) => {
                if let Some(expr) = expr {
                    self.expr(expr, env, depth + 1)?;
                }
            }
            S::YieldBind(name, constant, expr) => {
                if let Some(expr) = expr {
                    self.expr(expr, env, depth + 1)?;
                }
                env.forget_mutable();
                self.bind(env, name, Ty::Unknown, *constant, stmt.at)?;
            }
            S::YieldStarBind(name, constant, expr) => {
                self.expr(expr, env, depth + 1)?;
                env.forget_mutable();
                self.bind(env, name, Ty::Unknown, *constant, stmt.at)?;
            }
            S::Bind(_) | S::Destructure(..) => {
                for (target, constant, expr) in stmt.kind.declarations() {
                    if let (BindingTarget::Name(name), Some(function @ Expr { kind: E::Function(_), .. })) = (&target, expr) {
                        // A closure reads this binding when called, after initialization.
                        self.bind(env, name, Ty::Function, constant, stmt.at)?;
                        self.expr(function, env, depth + 1)?;
                        continue;
                    }
                    let ty = if let Some(expr) = expr {
                        self.expr(expr, env, depth + 1)?
                    } else {
                        Ty::Undefined
                    };
                    match target {
                        BindingTarget::Name(name) => self.bind(env, name, ty, constant, stmt.at)?,
                        BindingTarget::Pattern(pattern) => self.pattern(pattern, env, constant, stmt.at, depth + 1)?,
                    }
                }
            }
            S::Block(body) => {
                self.scope(env, stmt.at)?;
                self.list(body, env, depth + 1)?;
                env.scopes.pop();
            }
            S::If(test, yes, no) => {
                self.expr(test, env, depth + 1)?;
                let mut branch = self.clone_env(env, stmt.at)?;
                branch.forget_mutable();
                self.stmt(yes, &mut branch, depth + 1)?;
                if let Some(no) = no {
                    let mut branch = self.clone_env(env, stmt.at)?;
                    branch.forget_mutable();
                    self.stmt(no, &mut branch, depth + 1)?;
                }
                env.forget_mutable();
            }
            S::While(test, body) => {
                env.forget_mutable();
                self.expr(test, env, depth + 1)?;
                self.stmt(body, env, depth + 1)?;
                env.forget_mutable();
            }
            S::DoWhile(test, body) => {
                env.forget_mutable();
                self.stmt(body, env, depth + 1)?;
                self.expr(test, env, depth + 1)?;
                env.forget_mutable();
            }
            S::Switch(discriminant, cases) => {
                self.expr(discriminant, env, depth + 1)?;
                self.scope(env, stmt.at)?;
                env.forget_mutable();
                // Labels run before any case body. Analyze even those skipped at runtime.
                for case in cases {
                    self.step(case.at, depth + 1)?;
                    if let Some(test) = &case.test {
                        self.expr(test, env, depth + 2)?;
                    }
                }
                for case in cases {
                    self.scope(env, case.at)?;
                    self.list(&case.body, env, depth + 1)?;
                    // Entry at a later label may skip earlier declarations, even consts.
                    let locals = env.scopes.pop().unwrap();
                    for (name, (_, constant)) in locals {
                        env.scopes.last_mut().unwrap().insert(name, (Ty::Unknown, constant));
                    }
                }
                env.scopes.pop();
            }
            S::GeneratorForInit(steps, shape) => {
                let S::Bind(names) = &shape.kind else { return Err(diagnostic(self.code, stmt.at, "unsupported", "Invalid generator for initializer")); };
                for (name, _, _) in names {
                    // Keep the sentinel through forget_mutable until the actual declaration.
                    self.bind(env, name, Ty::PendingForBinding, true, stmt.at)?;
                }
                self.list(steps, env, depth + 1)?;
            }
            S::For(init, test, update, body) => {
                self.scope(env, stmt.at)?;
                if let Some(init) = init {
                    self.stmt(init, env, depth + 1)?;
                }
                env.forget_mutable();
                if let Some(test) = test {
                    self.expr(test, env, depth + 1)?;
                }
                self.stmt(body, env, depth + 1)?;
                if let Some(update) = update {
                    self.expr(update, env, depth + 1)?;
                }
                env.scopes.pop();
                env.forget_mutable();
            }
            S::GeneratorForAwait(name, constant, source, body) | S::GeneratorForOf(name, constant, source, body) => {
                self.expr(source, env, depth + 1)?;
                env.forget_mutable();
                self.scope(env, stmt.at)?;
                self.bind(env, name, Ty::Unknown, *constant, stmt.at)?;
                self.stmt(body, env, depth + 1)?;
                env.scopes.pop();
                env.forget_mutable();
            }
            S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..) | S::ForIn(..) | S::GeneratorForPattern(..) => {
                let (target, mode, right, body) = stmt.kind.item_loop().unwrap();
                self.expr(right, env, depth + 1)?;
                env.forget_mutable();
                if matches!(mode, PatternMode::Declare(_)) {
                    self.scope(env, stmt.at)?;
                }
                match (target, mode) {
                    (BindingTarget::Name(name), PatternMode::Declare(constant)) => self.bind(env, name, Ty::Unknown, constant, stmt.at)?,
                    (BindingTarget::Pattern(pattern), _) => self.walk_pattern(pattern, env, mode, stmt.at, depth + 1)?,
                    _ => unreachable!(),
                }
                self.stmt(body, env, depth + 1)?;
                if matches!(mode, PatternMode::Declare(_)) {
                    env.scopes.pop();
                }
                if matches!(stmt.kind, S::ForIn(..)) {
                    env.forget_mutable();
                }
            }
            S::Try(body, ..) | S::TryFinally(body, ..) | S::TryPattern(body, ..) => {
                let mut branch = self.clone_env(env, stmt.at)?;
                self.scope(&mut branch, stmt.at)?;
                self.list(body, &mut branch, depth + 1)?;

                if let Some((target, catch)) = stmt.kind.catch_handler() {
                    let mut branch = self.clone_env(env, stmt.at)?;
                    branch.forget_mutable();
                    self.scope(&mut branch, stmt.at)?;
                    match target {
                        Some(BindingTarget::Name(name)) => self.bind(&mut branch, name, Ty::Object, true, stmt.at)?,
                        Some(BindingTarget::Pattern(pattern)) => self.pattern(pattern, &mut branch, true, stmt.at, depth + 1)?,
                        None => {}
                    }
                    self.list(catch, &mut branch, depth + 1)?;
                }
                env.forget_mutable();
                if let Some(cleanup) = stmt.kind.finally_body() {
                    self.scope(env, stmt.at)?;
                    self.list(cleanup, env, depth + 1)?;
                    env.scopes.pop();
                    env.forget_mutable();
                }
            }
        }
        Ok(())
    }
    fn expr<'a>(
        &mut self,
        expr: &'a Expr,
        env: &mut Env<'a>,
        depth: usize,
    ) -> Result<Ty<'a>, Diagnostic> {
        Ok(match self.expr_chain_step(expr, env, depth)? {
            None => Ty::Undefined,
            Some((ty, false)) => ty,
            Some((_, true)) => Ty::Unknown,
        })
    }

    fn chain_base<'a>(
        &mut self, expr: &'a Expr, base: &'a Expr, env: &mut Env<'a>, depth: usize,
    ) -> Result<Option<(Ty<'a>, bool)>, Diagnostic> {
        let Some((ty, mut may_skip)) = self.expr_chain_step(base, env, depth + 1)? else {
            return Ok(None);
        };
        if expr.kind.is_optional_step() {
            if matches!(ty, Ty::Null | Ty::Undefined) {
                return Ok(None);
            }
            if ty == Ty::Unknown {
                may_skip = true;
                // A key or argument might not run. Discard mutable facts once
                // instead of splitting/cloning the environment at each step.
                if !env.unstable {
                    env.forget_mutable();
                }
            }
        }
        Ok(Some((ty, may_skip)))
    }

    // None is definitely skipped. Otherwise carry the type of the live path
    // and whether short circuit is also possible, up to the chain boundary.
    fn expr_chain_step<'a>(
        &mut self, expr: &'a Expr, env: &mut Env<'a>, depth: usize,
    ) -> Result<Option<(Ty<'a>, bool)>, Diagnostic> {
        self.step(expr.at, depth)?;
        let mut may_skip = false;
        let ty = match &expr.kind {
            E::Elision => Ty::Undefined,
            E::TemplateSite(_) => Ty::Array,
            E::TypeofName(name) | E::Name(name) if env.get(name) == Ty::PendingForBinding => return Err(diagnostic(self.code, expr.at, "unsupported", "Cannot reference a pending for binding")),
            E::TypeofName(_) => Ty::String,
            E::ClassInstance(_) => Ty::Object,
            E::Literal(value) => match value {
                serde_json::Value::String(_) => Ty::String,
                serde_json::Value::Number(_) => Ty::Number,
                serde_json::Value::Bool(_) => Ty::Bool,
                serde_json::Value::Null => Ty::Null,
                _ => Ty::Unknown,
            },
            E::BigInt(_) => Ty::BigInt,
            E::RegExp(..) => Ty::RegExp,
            E::Name(name) => match name.as_str() {
                n if members::error_constructor(n) && !env.scopes.iter().any(|scope| scope.contains_key(n)) => Ty::Builtin("Error"),
                "require" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("require"),
                "#dynamicImport" => Ty::Builtin("#dynamicImport"),
                "#import:TextEncoder" => Ty::Builtin("TextEncoder"),
                "#import:TextDecoder" => Ty::Builtin("TextDecoder"),
                "#import:URL" => Ty::Builtin("URL"),
                "#import:URLSearchParams" => Ty::Builtin("URLSearchParams"),
                "#import:atob" | "#import:btoa" => Ty::Builtin("base64Codec"),
                "tools" => Ty::Tools,
                "undefined" => Ty::Undefined,
                "String" => Ty::Builtin("String"),
                "Boolean" => Ty::Builtin("Boolean"),
                "Function" => Ty::Builtin("Function"),
                "Number" => Ty::Builtin("Number"),
                "BigInt" => Ty::Builtin("BigInt"),
                "RegExp" => Ty::Builtin("RegExp"),
                "Date" => Ty::Builtin("Date"),
                "TextEncoder" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("TextEncoder"),
                "TextDecoder" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("TextDecoder"),
                "Uint8Array" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("Uint8Array"),
                "ArrayBuffer" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("ArrayBuffer"),
                n if members::Wide::named(n).is_some() && !env.scopes.iter().any(|s| s.contains_key(n)) => Ty::Builtin(members::Wide::named(n).unwrap().name()),
                "Buffer" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("Buffer"),
                "URL" => Ty::Builtin("URL"),
                "URLSearchParams" => Ty::Builtin("URLSearchParams"),
                "Headers" => Ty::Builtin("Headers"),
                "Map" => Ty::Builtin("Map"),
                "WeakMap" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("WeakMap"),
                "WeakSet" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("WeakSet"),
                "Set" => Ty::Builtin("Set"),
                "JSON" => Ty::Builtin("JSON"),
                "Object" => Ty::Builtin("Object"),
                "Array" => Ty::Builtin("Array"),
                "Math" => Ty::Builtin("Math"),
                "console" => Ty::Builtin("console"),
                "Promise" => Ty::Builtin("Promise"),
                "search" => Ty::Builtin("search"),
                "encodeURI" | "decodeURI" | "encodeURIComponent" | "decodeURIComponent" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("uriCodec"),
                "structuredClone" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("structuredClone"),
                "atob" | "btoa" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("base64Codec"),
                "parseInt" | "parseFloat" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("numberParser"),
                "isNaN" | "isFinite" if !env.scopes.iter().any(|scope| scope.contains_key(name.as_str())) => Ty::Builtin("numberPredicate"),
                _ => env.get(name),
            },
            E::Array(values) | E::KeyedGetterObject(values) => {
                for value in values {
                    self.expr(value, env, depth + 1)?;
                }
                if matches!(expr.kind, E::Array(_)) { Ty::Array } else { Ty::Object }
            }
            E::Template { substitutions, .. } => {
                for substitution in substitutions {
                    self.expr(substitution, env, depth + 1)?;
                }
                Ty::String
            }
            E::Object(values) | E::GetterObject(values) => {
                for (_, value) in values {
                    self.expr(value, env, depth + 1)?;
                }
                Ty::Object
            }
            E::SpreadArray(_) | E::SpreadObject(_) | E::ComputedObject(_) => {
                for operand in (0..).map_while(|index| expr.kind.draft_child(index)) {
                    self.expr(operand, env, depth + 1)?;
                }
                if matches!(expr.kind, E::SpreadArray(_)) { Ty::Array } else { Ty::Object }
            }
            E::Function(function) => {
                let mut closure = self.clone_env(env, expr.at)?;
                closure.forget_mutable();
                self.scope(&mut closure, expr.at)?;
                if function.arguments {
                    self.bind(&mut closure, "arguments", Ty::Object, false, expr.at)?;
                    self.scope(&mut closure, expr.at)?;
                }
                if let Some(parameters) = &function.parameter_patterns {
                    for pattern in &parameters.items {
                        self.pattern(pattern, &mut closure, false, expr.at, depth + 1)?;
                    }
                    if let Some(name) = &parameters.rest {
                        self.step(expr.at, depth + 1)?;
                        self.bind(&mut closure, name, Ty::Unknown, false, expr.at)?;
                    }
                } else {
                    for name in &function.params {
                        self.bind(&mut closure, name, Ty::Unknown, false, expr.at)?;
                    }
                }
                self.list(&function.body, &mut closure, depth + 1)?;
                Ty::Function
            }
            E::Chain(step) => self.expr(step, env, depth + 1)?,
            E::Member(base, key) | E::ChainMember(base, key, _) => {
                let Some((receiver, skip)) = self.chain_base(expr, base, env, depth)? else {
                    return Ok(None);
                };
                may_skip = skip;
                self.expr(key, env, depth + 1)?;
                if receiver == Ty::Tools {
                    Ty::Tools
                } else if let E::Literal(serde_json::Value::String(key)) = &key.kind {
                    let class = match receiver {
                        Ty::String => Some(Receiver::String),
                        Ty::Number => Some(Receiver::Number),
                        Ty::Bool => Some(Receiver::Boolean),
                        Ty::BigInt => Some(Receiver::BigInt),
                        Ty::Array => Some(Receiver::Array),
                        Ty::RegExp => Some(Receiver::RegExp),
                        Ty::Date => Some(Receiver::Date),
                        Ty::TextEncoder => Some(Receiver::TextEncoder),
                        Ty::TextDecoder => Some(Receiver::TextDecoder),
                        Ty::Uint8Array => Some(Receiver::Uint8Array),
                        Ty::WideArray => Some(Receiver::WideArray),
                        Ty::ArrayBuffer => Some(Receiver::ArrayBuffer),
                        Ty::NodeBuffer => Some(Receiver::NodeBuffer),
                        Ty::Url => Some(Receiver::Url),
                        Ty::SearchParams => Some(Receiver::SearchParams),
                        Ty::Headers => Some(Receiver::Headers),
                        Ty::Map => Some(Receiver::Map),
                        Ty::WeakMap => Some(Receiver::WeakMap),
                        Ty::WeakSet => Some(Receiver::WeakSet),
                        Ty::Set => Some(Receiver::Set),
                        Ty::CollectionIterator => Some(Receiver::CollectionIterator),
                        Ty::Builtin(base) => Some(Receiver::Builtin(base)),
                        _ => None,
                    };
                    if let Some(class) = class {
                        if !members::allowed(class, key) {
                            return Err(diagnostic(
                                self.code,
                                expr.at,
                                "unsupported",
                                format!("Statically unsupported member: {key}"),
                            ));
                        }
                        if matches!(class, Receiver::Builtin(base) if members::has_global_metadata(base)) && matches!(key.as_str(), "name" | "length") {
                            if key == "name" { Ty::String } else { Ty::Number }
                        } else if matches!(class, Receiver::WeakMap | Receiver::WeakSet) && !members::collection_method(class, key) {
                            Ty::Undefined
                        } else if (key == "length" && matches!(class, Receiver::Array | Receiver::String))
                            || (matches!(class, Receiver::WideArray | Receiver::Uint8Array | Receiver::NodeBuffer) && matches!(key.as_str(), "length" | "byteLength" | "byteOffset" | "BYTES_PER_ELEMENT"))
                            || (class == Receiver::ArrayBuffer && key == "byteLength")
                            || (key == "size" && matches!(class, Receiver::Map | Receiver::Set | Receiver::SearchParams))
                            || (class == Receiver::RegExp && key == "lastIndex")
                            || matches!(class, Receiver::Builtin(base) if members::numeric_constant(base, key).is_some())
                        {
                            Ty::Number
                        } else if (matches!(class, Receiver::TextEncoder | Receiver::TextDecoder) && key == "encoding")
                            || (class == Receiver::RegExp && matches!(key.as_str(), "source" | "flags"))
                            || (class == Receiver::Url && members::url_property(key)) {
                            Ty::String
                        } else if class == Receiver::Url && key == "searchParams" {
                            Ty::SearchParams
                        } else if matches!(class, Receiver::WideArray | Receiver::Uint8Array | Receiver::NodeBuffer) && key == "buffer" {
                            Ty::ArrayBuffer
                        } else if (class == Receiver::TextDecoder && matches!(key.as_str(), "fatal" | "ignoreBOM"))
                            || (class == Receiver::RegExp && members::regexp_flag(key).is_some()) {
                            Ty::Bool
                        } else if key.parse::<usize>().is_ok() || (matches!(class, Receiver::WideArray | Receiver::Uint8Array) && members::byte_index(key)) {
                            Ty::Unknown
                        } else {
                            Ty::Method(class, key)
                        }
                    } else if matches!(
                        receiver,
                         Ty::Null | Ty::Undefined
                    ) {
                        return Err(diagnostic(
                            self.code,
                            expr.at,
                            "unsupported",
                            format!("Statically unsupported primitive member: {key}"),
                        ));
                    } else {
                        Ty::Unknown
                    }
                } else {
                    Ty::Unknown
                }
            }
            E::Construct(callee, _) | E::SpreadConstruct(callee, _) => {
                let ty = self.expr(callee, env, depth + 1)?;
                let result = match ty {
                    Ty::Builtin(n) if members::error_constructor(n) => Ty::Unknown,
                    Ty::Builtin("Array") => Ty::Array,
                    Ty::Builtin("Object" | "Function") => Ty::Unknown,
                    Ty::Builtin("Map") => Ty::Map,
                    Ty::Builtin("WeakMap") => Ty::WeakMap,
                    Ty::Builtin("WeakSet") => Ty::WeakSet,
                    Ty::Builtin("Set") => Ty::Set,
                    Ty::Builtin("RegExp") => Ty::RegExp,
                    Ty::Builtin("Date") if expr.kind.call_argument(0).is_some() => Ty::Date,
                    Ty::Builtin("TextEncoder") => Ty::TextEncoder,
                    Ty::Builtin("TextDecoder") => Ty::TextDecoder,
                    Ty::Builtin("Uint8Array") => Ty::Uint8Array,
                    Ty::Builtin(n) if members::Wide::named(n).is_some() => Ty::WideArray,
                    Ty::Builtin("ArrayBuffer") => Ty::ArrayBuffer,
                    Ty::Builtin("Buffer") => Ty::NodeBuffer,
                    Ty::Builtin("URL") => Ty::Url,
                    Ty::Builtin("URLSearchParams") => Ty::SearchParams,
                    Ty::Builtin("Headers") => Ty::Headers,
                    Ty::Builtin("Date") => return Err(diagnostic(self.code, expr.at, "unsupported", "Date construction requires explicit arguments")),
                    Ty::Builtin("Promise") => Ty::Unknown,
                    Ty::Function => Ty::Unknown, // Runtime accepts only a registered script class.
                    Ty::Unknown if matches!(&callee.kind, E::Name(name) if env.scopes.iter().any(|scope| scope.contains_key(name.as_str()))) => Ty::Unknown,
                    Ty::Unknown if !matches!(callee.kind, E::Name(_)) => Ty::Unknown, // Runtime checks the evaluated value, never a property path.
                    _ => return Err(diagnostic(self.code, expr.at, "unsupported", "Only supported native constructors and their local aliases can be constructed with 'new'")),
                };
                for (_, arg) in (0..).map_while(|i| expr.kind.call_argument(i)) {
                    self.expr(arg, env, depth + 1)?;
                }
                if result == Ty::Unknown {
                    // A Promise executor can synchronously mutate captured locals.
                    env.forget_mutable();
                }
                result
            }
            E::Call(callee, _) | E::ChainCall(callee, _, _) | E::SpreadCall(callee, _, _) => {
                let Some((callee, skip)) = self.chain_base(expr, callee, env, depth)? else {
                    return Ok(None);
                };
                may_skip = skip;
                let mut first = Ty::Undefined;
                for (index, (spread, arg)) in (0..).map_while(|i| expr.kind.call_argument(i)).enumerate() {
                    let ty = self.expr(arg, env, depth + 1)?;
                    if index == 0 {
                        // The first spread might be empty, or its first entry can have any type.
                        first = if spread { Ty::Unknown } else { ty };
                    }
                }
                match callee {
                    Ty::Builtin("Error") => Ty::Unknown,
                    Ty::Method(Receiver::Builtin("Error"), "isError") => Ty::Bool,
                    Ty::Builtin("Array") => Ty::Array,
                    Ty::Builtin("Object" | "Function") => Ty::Unknown,
                    Ty::Builtin("String") => Ty::String,
                    Ty::Builtin("uriCodec" | "base64Codec") => Ty::String,
                    Ty::Builtin("structuredClone") => Ty::Unknown,
                    Ty::Builtin("Number") => Ty::Number,
                    Ty::Builtin("numberParser") => Ty::Number,
                    Ty::Builtin("numberPredicate") => Ty::Bool,
                    Ty::Builtin("require") => Ty::Object,
                    Ty::Builtin("#dynamicImport") => Ty::Unknown,
                    Ty::Builtin("Boolean") => Ty::Bool,
                    Ty::Builtin("BigInt") => Ty::BigInt,
                    Ty::Method(Receiver::Number, "toFixed" | "toExponential" | "toPrecision" | "toString") => Ty::String,
                    Ty::Method(Receiver::Number, "valueOf") => Ty::Number,
                    Ty::Method(Receiver::Boolean, "valueOf") => Ty::Bool,
                    Ty::Method(Receiver::Boolean, "toString") => Ty::String,
                    Ty::Method(Receiver::BigInt, "toString") | Ty::Method(Receiver::BigInt | Receiver::Number, "toLocaleString") => Ty::String,
                    Ty::Method(Receiver::BigInt, "valueOf") => Ty::BigInt,
                    Ty::Builtin("RegExp") => Ty::RegExp,
                    Ty::Builtin("TextEncoder" | "TextDecoder" | "Uint8Array" | "ArrayBuffer") => Ty::Unknown, // Catchable requires-new fault.
                    Ty::Method(Receiver::Builtin("ArrayBuffer"), "isView") => Ty::Bool,
                    Ty::Method(Receiver::ArrayBuffer, "slice") => Ty::ArrayBuffer,
                    Ty::Method(Receiver::Builtin("Buffer"), "byteLength") => Ty::Number,
                    Ty::Method(Receiver::Builtin("Buffer"), "from" | "alloc" | "allocUnsafe" | "allocUnsafeSlow" | "of")
                    | Ty::Builtin("Buffer") | Ty::Method(Receiver::Builtin("Buffer"), "copyBytesFrom" | "concat")
                    | Ty::Method(Receiver::NodeBuffer, "fill" | "swap16" | "swap32" | "swap64" | "slice" | "subarray") => Ty::NodeBuffer,
                    Ty::Method(Receiver::NodeBuffer, "toString" | "toHex" | "toBase64" | "join") => Ty::String,
                    Ty::Method(Receiver::NodeBuffer, "toJSON") => Ty::Object,
                    Ty::Method(Receiver::NodeBuffer, "equals") => Ty::Bool,
                    Ty::Method(Receiver::NodeBuffer, "includes") => Ty::Bool,
                    Ty::Method(Receiver::NodeBuffer, "keys" | "values" | "entries") => Ty::CollectionIterator,
                    Ty::Method(Receiver::NodeBuffer, "at") => Ty::Unknown,
                    Ty::Method(Receiver::NodeBuffer, name) if name.starts_with("readBig") => Ty::BigInt,
                    Ty::Method(Receiver::NodeBuffer, name) if members::buffer_extra(name) => Ty::Number,
                    Ty::Method(Receiver::Builtin("Buffer"), "compare") => Ty::Number,
                    Ty::Method(Receiver::Builtin("Buffer"), "fromHex" | "fromBase64") => Ty::Uint8Array,
                    Ty::Method(Receiver::NodeBuffer, "toSorted" | "with" | "toReversed") => Ty::Uint8Array,
                    Ty::Method(Receiver::Builtin("Buffer"), "isBuffer" | "isEncoding") => Ty::Bool,
                    Ty::Method(Receiver::TextEncoder, "encode") | Ty::Method(Receiver::Uint8Array, "slice" | "subarray" | "toReversed" | "toSorted" | "with")
                    | Ty::Method(Receiver::Builtin("Uint8Array"), "from" | "of" | "fromHex" | "fromBase64") => Ty::Uint8Array,
                    Ty::Method(Receiver::Uint8Array, "fill" | "reverse" | "copyWithin" | "sort" | "map" | "filter") => Ty::Uint8Array,
                    Ty::Method(Receiver::Uint8Array, "some" | "every" | "includes") => Ty::Bool,
                    Ty::Method(Receiver::Uint8Array, "findIndex" | "findLastIndex") => Ty::Number,
                    Ty::Method(Receiver::Uint8Array, "find" | "findLast" | "reduce" | "reduceRight") => Ty::Unknown,
                    Ty::Method(Receiver::Uint8Array, "set" | "forEach") => Ty::Undefined,
                    Ty::Method(Receiver::Uint8Array, "setFromHex" | "setFromBase64") => Ty::Object,
                    Ty::Builtin(n) if members::Wide::named(n).is_some() => Ty::Unknown,
                    Ty::Method(Receiver::Builtin(n), "of" | "from") if members::Wide::named(n).is_some() => Ty::WideArray,
                    Ty::Method(Receiver::WideArray, "slice" | "subarray" | "reverse" | "fill") => Ty::WideArray,
                    Ty::Method(Receiver::WideArray, "set") => Ty::Undefined,
                    Ty::Method(Receiver::WideArray, "at") => Ty::Unknown,
                    Ty::Method(Receiver::WideArray, "indexOf" | "lastIndexOf") => Ty::Number,
                    Ty::Method(Receiver::WideArray, "includes") => Ty::Bool,
                    Ty::Method(Receiver::WideArray, "join" | "toString") => Ty::String,
                    Ty::Method(Receiver::WideArray, "keys" | "values" | "entries") => Ty::CollectionIterator,
                    Ty::Method(Receiver::TextEncoder, "encodeInto") => Ty::Object,
                    Ty::Method(Receiver::Uint8Array, "indexOf" | "lastIndexOf") => Ty::Number,
                    Ty::Method(Receiver::TextDecoder, "decode") | Ty::Method(Receiver::Uint8Array, "join" | "toString" | "toHex" | "toBase64") => Ty::String,
                    Ty::Method(Receiver::Uint8Array, "at") => Ty::Unknown,
                    Ty::Builtin("Date") => return Err(diagnostic(self.code, expr.at, "unsupported", "Date() would read the host clock; use new Date(value)")),
                    Ty::Method(Receiver::Builtin("Date"), "parse" | "UTC") => Ty::Number,
                    Ty::Method(Receiver::Date, name) if crate::members::date_setter(name).is_some() => Ty::Number,
                    Ty::Method(Receiver::Date, "getTime" | "valueOf" | "getUTCFullYear" | "getUTCMonth" | "getUTCDate"
                        | "getUTCDay" | "getUTCHours" | "getUTCMinutes" | "getUTCSeconds" | "getUTCMilliseconds"
                        | "getFullYear" | "getMonth" | "getDate" | "getDay" | "getHours" | "getMinutes" | "getSeconds"
                        | "getMilliseconds" | "getTimezoneOffset") => Ty::Number,
                    Ty::Method(Receiver::Date, "toISOString" | "toString" | "toUTCString" | "toGMTString" | "toDateString" | "toTimeString" | "toLocaleDateString" | "toLocaleTimeString" | "toLocaleString") => Ty::String,
                    Ty::Method(Receiver::Date, "toJSON") => Ty::Unknown,
                    Ty::Method(Receiver::Builtin("URL"), "canParse") => Ty::Bool,
                    Ty::Method(Receiver::Builtin("URL"), "parse") => Ty::Unknown, // URL or null.
                    Ty::Method(Receiver::Url, "toString" | "toJSON") => Ty::String,
                    Ty::Method(Receiver::SearchParams, "toString") => Ty::String,
                    Ty::Method(Receiver::Headers, "getSetCookie") => Ty::Array,
                    Ty::Method(Receiver::Headers, "has") => Ty::Bool,
                    Ty::Method(Receiver::Headers, "get") | Ty::Builtin("Headers") => Ty::Unknown,
                    Ty::Method(Receiver::Headers, "append" | "set" | "delete") => Ty::Undefined,
                    Ty::Method(Receiver::SearchParams, "has") => Ty::Bool,
                    Ty::Method(Receiver::SearchParams, "getAll") => Ty::Array,
                    Ty::Method(Receiver::SearchParams, "get") => Ty::Unknown, // String or null.
                    Ty::Method(Receiver::SearchParams, "append" | "set" | "sort" | "delete") => Ty::Undefined,
                    Ty::Builtin("Map" | "Set" | "WeakMap" | "WeakSet" | "Promise" | "URL" | "URLSearchParams") => Ty::Unknown, // Catchable requires-new fault.
                    Ty::Method(Receiver::RegExp, "test") => Ty::Bool,
                    Ty::Method(Receiver::RegExp, "toString") => Ty::String,
                    Ty::Method(Receiver::Builtin("RegExp"), "escape") => Ty::String,
                    Ty::Method(Receiver::RegExp, _) => Ty::Unknown,
                    Ty::Method(Receiver::Map, "set") => Ty::Map,
                    Ty::Method(Receiver::WeakMap, "set") => Ty::WeakMap,
                    Ty::Method(Receiver::WeakSet, "add") => Ty::WeakSet,
                    Ty::Method(Receiver::Set, "add") => Ty::Set,
                    Ty::Method(Receiver::Set, "union" | "intersection" | "difference" | "symmetricDifference") => Ty::Set,
                    Ty::Method(Receiver::Set, "isSubsetOf" | "isSupersetOf" | "isDisjointFrom") => Ty::Bool,
                    Ty::Method(Receiver::Map | Receiver::Set | Receiver::WeakMap | Receiver::WeakSet, "has" | "delete") => Ty::Bool,
                    Ty::Method(Receiver::Map | Receiver::Set, "clear") => Ty::Undefined,
                    Ty::Method(Receiver::Map | Receiver::Set | Receiver::SearchParams | Receiver::Headers, "forEach") => {
                        env.forget_mutable();
                        Ty::Undefined
                    }
                    Ty::Method(Receiver::Array | Receiver::Map | Receiver::Set | Receiver::SearchParams | Receiver::Headers | Receiver::Uint8Array, "keys" | "values" | "entries") => Ty::CollectionIterator,
                    Ty::Method(Receiver::CollectionIterator, "next") => {
                        env.forget_mutable();
                        Ty::Object
                    }
                    Ty::Method(Receiver::CollectionIterator, name) if members::iterator_helper(name) => {
                        env.forget_mutable();
                        match name { "toArray" => Ty::Array, "every" | "some" => Ty::Bool, "forEach" => Ty::Undefined, _ => Ty::Unknown }
                    }
                    Ty::Method(Receiver::Map | Receiver::WeakMap, "get" | "getOrInsert" | "getOrInsertComputed") => {
                        // Retrieved data may expose an existing alias.
                        env.forget_mutable();
                        Ty::Unknown
                    }
                    Ty::Builtin("search") => Ty::Object,
                    Ty::Method(Receiver::String, name) => match name {
                        "at" | "codePointAt" | "match" => Ty::Unknown,
                        "matchAll" => Ty::CollectionIterator,
                        "indexOf" | "lastIndexOf" | "charCodeAt" | "search" | "localeCompare" => Ty::Number,
                        "split" => Ty::Array,
                        "includes" | "startsWith" | "endsWith" | "isWellFormed" => Ty::Bool,
                        _ => Ty::String,
                    },
                    Ty::Method(Receiver::Array, name) => {
                        if matches!(
                            name,
                            "map"
                                | "filter"
                                | "flatMap"
                                | "reduce"
                                | "reduceRight"
                                | "forEach"
                                | "find"
                                | "findIndex"
                                | "findLast"
                                | "findLastIndex"
                                | "some"
                                | "every"
                                | "toSorted"
                                | "sort"
                        ) {
                            env.forget_mutable();
                        }
                        match name {
                             "push" | "unshift" | "indexOf" | "lastIndexOf" | "findIndex" | "findLastIndex" => Ty::Number,
                            "forEach" => Ty::Undefined,
                            "join" | "toString" | "toLocaleString" => Ty::String,
                            "includes" | "some" | "every" => Ty::Bool,
                            "map" | "filter" | "flatMap" | "slice" | "concat"
                               | "flat" | "toSorted" | "sort" | "toReversed" | "toSpliced" | "splice" | "with" | "reverse" | "fill" | "copyWithin" => Ty::Array,
                            _ => Ty::Unknown,
                        }
                    }
                    Ty::Method(Receiver::Builtin(base), name) => match base {
                        "Math" => Ty::Number,
                        "Object" if name == "assign" => Ty::Object,
                        "Array" if name == "isArray" => Ty::Bool,
                        "Array" if name == "fromAsync" => {
                            env.forget_mutable();
                            Ty::Unknown
                        }
                        "Array" if name == "from" => {
                            env.forget_mutable();
                            Ty::Array
                        }
                        "Array" => Ty::Array,
                        "BigInt" => Ty::BigInt,
                        "String" => Ty::String,
                        "Promise" if name == "withResolvers" => Ty::Object,
                        "Promise" if name == "try" => {
                            env.forget_mutable();
                            Ty::Unknown
                        }
                        "Number" if matches!(name, "parseInt" | "parseFloat") => Ty::Number,
                        "Number" => Ty::Bool,
                        "Object" if matches!(name, "is" | "hasOwn" | "isFrozen" | "isSealed" | "isExtensible") => Ty::Bool,
                        "Object" if matches!(name, "freeze" | "seal" | "preventExtensions") => first,
                        "Object" if matches!(name, "defineProperty" | "defineProperties") => { env.forget_mutable(); first },
                        "Object" if name == "getOwnPropertyDescriptor" => Ty::Unknown,
                        "Object" if name == "create" => { env.forget_mutable(); Ty::Object },
                        "Object" if name == "getPrototypeOf" => Ty::Unknown,
                        "Object" if name == "getOwnPropertyDescriptors" => Ty::Object,
                        "Object" if matches!(name, "entries" | "values") => { env.forget_mutable(); Ty::Array },
                        "Map" if name == "groupBy" => {
                            env.forget_mutable();
                            Ty::Map
                        }
                        "Object" if name == "groupBy" => {
                            env.forget_mutable();
                            Ty::Object
                        }
                        "Object" => {
                            if name == "fromEntries" {
                                Ty::Object
                            } else {
                                Ty::Array
                            }
                        }
                        "JSON" if name=="stringify" => match first {Ty::Unknown=>Ty::Unknown,Ty::Undefined=>Ty::Undefined,_=>Ty::String},
                        "JSON" if name == "parse" => {
                            env.forget_mutable();
                            Ty::Unknown
                        }
                        "JSON" => Ty::Unknown,
                        _ => Ty::Unknown,
                    },
                    Ty::Tools => Ty::Unknown,
                    Ty::Unknown | Ty::Function => {
                        env.forget_mutable();
                        Ty::Unknown
                    }
                    _ => {
                        return Err(diagnostic(
                            self.code,
                            expr.at,
                            "unsupported",
                            "Statically non-callable value",
                        ))
                    }
                }
            }
            E::Await(value) => self.expr(value, env, depth + 1)?,
            E::Unary(op, value) => {
                let operand = self.expr(value, env, depth + 1)?;
                match op.as_str() {
                    "typeof" => Ty::String,
                    "#class-target" => Ty::Function,
                    op if op.starts_with("#park-class:") => Ty::Function,
                    op if op.starts_with("#park-constructor:") => Ty::Unknown,
                    op if op.starts_with("#park-call:") => match operand { Ty::Function | Ty::Builtin(_) | Ty::Unknown => operand, _ => Ty::Unknown },
                    "#spread-keys" => Ty::Array,
                    "!" | "#spread-array" => Ty::Bool,
                    "void" => Ty::Undefined,
                    "-" | "~" if matches!(operand, Ty::BigInt | Ty::Unknown) => operand,
                    _ => Ty::Number,
                }
            }
            E::Delete(base, key) => {
                let receiver = self.expr(base, env, depth + 1)?;
                self.expr(key, env, depth + 1)?;
                // Known array keys must satisfy the same canonical-index rule as delete_member.
                let invalid_index = receiver == Ty::Array && matches!(&key.kind,
                    E::Literal(serde_json::Value::String(s)) if members::canonical_index(s).is_none());
                if invalid_index || !matches!(receiver, Ty::Array | Ty::Object | Ty::Unknown) {
                    return Err(diagnostic(
                        self.code,
                        expr.at,
                        "unsupported",
                        "Delete requires a plain object or array index",
                    ));
                }
                Ty::Bool
            }
            E::Binary(op, left, right) => {
                let left = self.expr(left, env, depth + 1)?;
                if matches!(op.as_str(), "&&" | "||" | "??") {
                    env.forget_mutable();
                }
                let right = self.expr(right, env, depth + 1)?;
                match op.as_str() {
                    "==" | "!=" if !matches!(left, Ty::BigInt | Ty::Unknown)
                        && !matches!(right, Ty::BigInt | Ty::Unknown) => {
                        return Err(diagnostic(self.code, expr.at, "unsupported",
                            "Loose equality requires a BigInt operand; otherwise use === or !=="));
                    }
                    "+" if left == Ty::String || right == Ty::String => Ty::String,
                    op if op.starts_with("#super-method:") => Ty::Unknown,
                    op if op.starts_with("#lookup:") || op=="#bind-method" => Ty::Unknown,
                    "+" | "-" | "*" | "/" | "%" | "**" | "&" | "|" | "^" | "<<" | ">>" => {
                        if left == Ty::Unknown || right == Ty::Unknown { Ty::Unknown }
                        else if left == Ty::BigInt && right == Ty::BigInt { Ty::BigInt }
                        else { Ty::Number }
                    }
                    ">>>" => Ty::Number,
                    "&&" | "||" | "??" => {
                        if left == right {
                            left
                        } else {
                            Ty::Unknown
                        }
                    }
                    _ => Ty::Bool,
                }
            }
            E::Sequence(items) => {
                let mut ty = Ty::Undefined;
                for item in items {
                    ty = self.expr(item, env, depth + 1)?;
                }
                ty
            }
            E::Conditional(test, yes, no) => {
                self.expr(test, env, depth + 1)?;
                env.forget_mutable();
                let mut branch = self.clone_env(env, expr.at)?;
                let yes = self.expr(yes, &mut branch, depth + 1)?;
                let mut branch = self.clone_env(env, expr.at)?;
                let no = self.expr(no, &mut branch, depth + 1)?;
                if yes == no {
                    yes
                } else {
                    Ty::Unknown
                }
            }
            E::Assign(target, op, value) => {
                let previous = self.expr(target, env, depth + 1)?;
                let logical = matches!(op.as_str(), "&&=" | "||=" | "??=");
                if logical {
                    env.forget_mutable();
                }
                let value = self.expr(value, env, depth + 1)?;
                let ty = if logical {
                    env.forget_mutable();
                    if previous == value { previous } else { Ty::Unknown }
                } else if op == "=" {
                    value
                } else if op == "+=" && (previous == Ty::String || value == Ty::String) {
                    Ty::String
                } else if previous == Ty::Unknown || value == Ty::Unknown {
                    Ty::Unknown
                } else if previous == Ty::BigInt && value == Ty::BigInt && op != ">>>=" {
                    Ty::BigInt
                } else {
                    Ty::Number
                };
                if let E::Name(name) = &target.kind {
                    env.set(name, ty);
                }
                ty
            }
            E::DestructureAssign(pattern, value) => {
                let ty = self.expr(value, env, depth + 1)?;
                self.walk_pattern(pattern, env, PatternMode::Assign, expr.at, depth + 1)?;
                ty
            }
            E::Update(target, _, _) => {
                let operand = self.expr(target, env, depth + 1)?;
                let ty = if matches!(operand, Ty::BigInt | Ty::Unknown) { operand } else { Ty::Number };
                if let E::Name(name) = &target.kind {
                    env.set(name, ty);
                }
                ty
            }
        };
        Ok(Some((ty, may_skip)))
    }
}
