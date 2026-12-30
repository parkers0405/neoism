use crate::{Diagnostic, Limits};
#[path = "classes.rs"]
mod classes;
#[path = "yield_operands.rs"]
mod yield_operands;
use oxc_allocator::Allocator;
use oxc_ast::ast as js;
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType, Span};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Expr {
    pub at: usize,
    pub kind: E,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum E {
    TypeofName(String),
    ClassInstance(usize),
    Literal(serde_json::Value),
    Elision,
    BigInt(crate::runtime::bigint::Big),
    Name(String),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    GetterObject(Vec<(String, Expr)>),
    KeyedGetterObject(Vec<Expr>), // alternating converted key and value
    Member(Box<Expr>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Await(Box<Expr>),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, String, Box<Expr>),
    Update(Box<Expr>, bool, bool),
    Function(Arc<Function>),
    Template { quasis: Vec<String>, substitutions: Vec<Expr> },
    TemplateSite(Vec<(Option<String>, String)>),
    // Only a chain's base/callee spine can propagate a skipped step. The
    // boundary turns that outcome into an ordinary undefined value.
    Chain(Box<Expr>),
    ChainMember(Box<Expr>, Box<Expr>, bool),
    ChainCall(Box<Expr>, Vec<Expr>, bool),
    // Keep the old literal shapes when no new entry syntax is needed.
    SpreadArray(Vec<(bool, Expr)>), // true means spread, not a single element
    SpreadObject(Vec<(Option<String>, Expr)>), // None means spread, not a named property
    // Keep Call/ChainCall unchanged. The last field is Some(optional) on a chain spine.
    SpreadCall(Box<Expr>, Vec<(bool, Expr)>, Option<bool>),
    ComputedObject(Vec<ObjectOperand>),
    DestructureAssign(Box<Pattern>, Box<Expr>),
    Sequence(Vec<Expr>),
    Delete(Box<Expr>, Box<Expr>),
    #[serde(rename = "NewCollection")]
    Construct(Box<Expr>, Vec<Expr>),
    SpreadConstruct(Box<Expr>, Vec<(bool, Expr)>),
    RegExp(String, String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum ObjectOperand {
    Static(String, Expr),
    Spread(Expr),
    // Separate adjacent operands give the key and value stable checkpoint paths.
    Key(Expr),
    Value(Expr),
}

impl E {
    pub(crate) fn draft_child(&self, index: usize) -> Option<&Expr> {
        match self {
            Self::SpreadArray(items) | Self::SpreadCall(_, items, _) | Self::SpreadConstruct(_, items) => items.get(index).map(|(_, expr)| expr),
            Self::SpreadObject(items) => items.get(index).map(|(_, expr)| expr),
            Self::ComputedObject(items) => items.get(index).map(|item| match item {
                ObjectOperand::Static(_, expr) | ObjectOperand::Spread(expr)
                | ObjectOperand::Key(expr) | ObjectOperand::Value(expr) => expr,
            }),
            _ => None,
        }
    }

    pub(crate) fn call_argument(&self, index: usize) -> Option<(bool, &Expr)> {
        match self {
            Self::Call(_, args) | Self::ChainCall(_, args, _) | Self::Construct(_, args) => args.get(index).map(|arg| (false, arg)),
            Self::SpreadCall(_, args, _) | Self::SpreadConstruct(_, args) => args.get(index).map(|(spread, arg)| (*spread, arg)),
            _ => None,
        }
    }

    pub(crate) fn is_call(&self) -> bool {
        matches!(self, Self::Call(..) | Self::ChainCall(..) | Self::SpreadCall(..))
    }

    pub(crate) fn is_construct(&self) -> bool {
        matches!(self, Self::Construct(..) | Self::SpreadConstruct(..))
    }

    pub(crate) fn is_chain_step(&self) -> bool {
        matches!(self, Self::ChainMember(..) | Self::ChainCall(..) | Self::SpreadCall(_, _, Some(_)))
    }

    pub(crate) fn is_optional_step(&self) -> bool {
        matches!(self, Self::ChainMember(_, _, true) | Self::ChainCall(_, _, true) | Self::SpreadCall(_, _, Some(true)))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Function {
    #[serde(default, skip_serializing_if = "is_false")]
    pub arguments: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub params: Vec<String>,
    pub body: Vec<Stmt>,
    pub asynchronous: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub generator: bool,
    // Identifier-only functions keep their original wire representation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_patterns: Option<ParameterPatterns>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

// Materialize one iterable at its operand boundary. Use the VM's source-derived
// for-of activation: factory, next, done/value getters and the partial output
// then have the same checkpoint roots and callback checks as a written loop.
fn iterable_operand(spread: bool, source: Expr) -> Expr {
    if !spread || matches!(source.kind, E::Array(_) | E::SpreadArray(_)) { return source; }
    let at = source.at;
    let expr = |kind| Expr { at, kind };
    let stmt = |kind| Stmt { at, kind };
    let name = |k: &str| expr(E::Name(k.into()));
    let member = |key| expr(E::Member(Box::new(name("#out")), Box::new(key)));
    let len = member(expr(E::Literal("length".into())));
    let append = stmt(S::Expr(expr(E::Assign(Box::new(member(len)), "=".into(), Box::new(name("#item"))))));
    let function = Function { name: String::new(), arguments: false, params: vec!["#src".into()], asynchronous: false, generator: false, parameter_patterns: None, body: vec![
        stmt(S::If(expr(E::Unary("#spread-array".into(), Box::new(name("#src")))), Box::new(stmt(S::Return(Some(name("#src"))))), None)),
        stmt(S::Bind(vec![("#out".into(), true, Some(expr(E::Array(vec![]))))])),
        stmt(S::ForOf("#item".into(), true, name("#src"), Box::new(append))),
        stmt(S::Return(Some(name("#out")))),
    ] };
    expr(E::Call(Box::new(expr(E::Function(Arc::new(function)))), vec![source]))
}

// Snapshot the source at this operand, not when the containing record finishes.
// Member reads use normal call frames, so a suspended getter is never replayed.
fn snapshot_spread(source: Expr) -> Expr {
    let at = source.at;
    let expr = |kind| Expr { at, kind };
    let stmt = |kind| Stmt { at, kind };
    let name = |k: &str| expr(E::Name(k.into()));
    let member = |k| expr(E::Member(Box::new(name(k)), Box::new(name("#key"))));
    let keys = expr(E::Unary("#spread-keys".into(), Box::new(name("#src"))));
    let live = expr(E::Binary("#spread-enumerable".into(), Box::new(name("#src")), Box::new(name("#key"))));
    let len = expr(E::Member(Box::new(name("#out")),Box::new(expr(E::Literal("length".into())))));
    let append = expr(E::Member(Box::new(name("#out")),Box::new(len)));
    let copy = stmt(S::Expr(expr(E::Assign(Box::new(append), "=".into(), Box::new(expr(E::Array(vec![name("#key"),member("#src")])))))));
    let function = Function { name: String::new(), arguments: false, params: vec!["#src".into()], asynchronous: false, generator: false, parameter_patterns: None, body: vec![
        stmt(S::Bind(vec![("#out".into(), true, Some(expr(E::Array(vec![]))))])),
        stmt(S::ForOf("#key".into(), true, keys, Box::new(stmt(S::If(live, Box::new(copy), None))))),
        stmt(S::Return(Some(name("#out")))),
    ] };
    expr(E::Call(Box::new(expr(E::Function(Arc::new(function)))), vec![source]))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ParameterPatterns {
    pub items: Vec<Pattern>,
    pub rest: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Stmt {
    pub at: usize,
    pub kind: S,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum S {
    Empty,
    Expr(Expr),
    Bind(Vec<(String, bool, Option<Expr>)>),
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    While(Expr, Box<Stmt>),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Box<Stmt>),
    ForOf(String, bool, Expr, Box<Stmt>),
    Return(Option<Expr>),
    Break,
    Continue,
    Throw(Expr),
    Try(Vec<Stmt>, Option<String>, Vec<Stmt>),
    // Only declarations containing a pattern use this form. Keep Bind's wire shape.
    Destructure(Vec<(Pattern, Option<Expr>)>, bool),
    // Keep catch-only Try's existing serialized shape.
    TryFinally(Vec<Stmt>, Option<CatchClause>, Vec<Stmt>),
    // Keep the identifier-only ForOf variant and its serialized shape.
    ForOfPattern(Pattern, bool, Expr, Box<Stmt>),
    // Named and omitted catches keep their original serialized forms.
    TryPattern(Vec<Stmt>, Pattern, Vec<Stmt>, Option<Vec<Stmt>>),
    ForOfAssign(Pattern, Expr, Box<Stmt>),
    ForAwaitOf(Pattern, PatternMode, Expr, Box<Stmt>),
    GeneratorForAwait(String, bool, Expr, Box<Stmt>),
    GeneratorForOf(String, bool, Expr, Box<Stmt>),
    GeneratorForPattern(Pattern, bool, bool, Expr, Box<Stmt>),
    DoWhile(Expr, Box<Stmt>),
    Switch(Expr, Vec<SwitchCase>),
    Label(Box<Stmt>),
    // Targets are source offsets in the current activation: the label for break,
    // the underlying loop (shared by stacked iteration labels) for continue.
    BreakTo(usize),
    ContinueTo(usize),
    ForIn(Pattern, PatternMode, Expr, Box<Stmt>),
    Yield(Option<Expr>),
    YieldStar(Expr),
    YieldBind(String, bool, Option<Expr>),
    // Keep the existing YieldStar and YieldBind checkpoint shapes.
    YieldStarBind(String, bool, Expr),
    // Ordered generator instructions in the For head scope, plus a Bind shape
    // used only to enumerate lexical names for preflight and iteration copies.
    GeneratorForInit(Vec<Stmt>, Box<Stmt>),
}

impl S {
    pub(crate) fn plain_yield(&self) -> Option<&Option<Expr>> {
        match self {
            Self::Yield(expr) | Self::YieldBind(_, _, expr) => Some(expr),
            _ => None,
        }
    }

    pub(crate) fn delegated_yield(&self) -> Option<&Expr> {
        match self {
            Self::YieldStar(expr) | Self::YieldStarBind(_, _, expr) => Some(expr),
            _ => None,
        }
    }
}

// Source and recovered ASTs use the same allowlist. Calls in an ordinary
// operand also require a checked runtime target; binding patterns stay call-free.
pub(crate) fn generator_expression(e: &Expr, visit: &mut impl FnMut(usize) -> bool) -> bool {
    generator_operand(e, visit, true)
}

fn generator_operand(e: &Expr, visit: &mut impl FnMut(usize) -> bool, calls: bool) -> bool {
    let expr = |e: &Expr, visit: &mut _| generator_operand(e, visit, calls);
    visit(e.at) && match &e.kind {
        E::Elision => true,
        E::Literal(v) => !v.is_array() && !v.is_object(),
        E::Name(n) if calls && matches!(n.as_str(), "tools" | "suspend" | "search" | "describe") => false,
        E::Name(_) | E::TypeofName(_) | E::BigInt(_) => true,
        // Template conversion is VM-local and cannot invoke a script or host
        // hook. Tagged templates are calls and do not take this path.
        E::Template {quasis,substitutions} => quasis.len().checked_sub(1) == Some(substitutions.len()) && substitutions.iter().all(|e|expr(e,visit)),
        E::Array(items) | E::Sequence(items) | E::KeyedGetterObject(items) => items.iter().all(|e| expr(e, visit)),
        E::Object(items) | E::GetterObject(items) => items.iter().all(|(_, e)| expr(e, visit)),
        E::Unary(_, e) | E::Update(e, _, _) | E::Chain(e) => expr(e, visit),
        E::Member(a, b) | E::ChainMember(a, b, _) | E::Binary(_, a, b) | E::Assign(a, _, b) => {
            expr(a, visit) && expr(b, visit)
        }
        E::Conditional(a, b, c) => expr(a, visit) && expr(b, visit) && expr(c, visit),
        E::Call(target, args) | E::ChainCall(target, args, _) | E::Construct(target, args) if calls => expr(target, visit) && args.iter().all(|arg| expr(arg, visit)),
        _ => false,
    }
}

// Inspect only the current producer's statements, not nested functions.
pub(crate) fn generator_features(body: &[Stmt]) -> (bool, bool) {
    generator_features_with_close(body, false)
}

pub(crate) fn generator_needs_delegate_close(body: &[Stmt]) -> bool {
    generator_features_with_close(body, true).0
}

fn generator_features_with_close(body: &[Stmt], include_item_close: bool) -> (bool, bool) {
    fn visit(stmt: &Stmt, features: &mut (bool, bool), include_item_close: bool) {
        let mut list = |body: &[Stmt]| body.iter().for_each(|stmt| visit(stmt, features, include_item_close));
        match &stmt.kind {
            S::TryFinally(body, catch, cleanup) => {
                list(body);
                if let Some(catch) = catch { list(&catch.body); }
                list(cleanup);
            }
            S::YieldStar(_) | S::YieldStarBind(..) => features.1 = true,
            S::Block(body) => list(body),
            S::Try(body, _, catch) => { list(body); list(catch); }
            S::If(_, yes, no) => { visit(yes, features, include_item_close); if let Some(no) = no { visit(no, features, include_item_close); } }
            S::GeneratorForOf(..) | S::GeneratorForPattern(..) if include_item_close => features.0 = true,
            S::GeneratorForInit(steps, _) => list(steps),
            S::For(init, _, _, body) => {
                if let Some(init) = init { visit(init, features, include_item_close); }
                visit(body, features, include_item_close);
            }
            S::While(_, body) | S::DoWhile(_, body) | S::ForOf(_, _, _, body)
            | S::GeneratorForOf(_, _, _, body) | S::GeneratorForPattern(_, _, _, _, body) | S::ForIn(_, _, _, body) => visit(body, features, include_item_close),
            _ => {}
        }
    }
    let mut features = (false, false);
    body.iter().for_each(|stmt| visit(stmt, &mut features, include_item_close));
    features
}

pub(crate) fn generator_statement(stmt: &Stmt, visit: &mut impl FnMut(usize) -> bool) -> bool {
    use generator_expression as expr;
    fn pattern(p: &Pattern, at: usize, visit: &mut impl FnMut(usize) -> bool) -> bool {
        visit(at) && match p {
            Pattern::Name(name) => !reserved(name) && !blocked(name),
            Pattern::Object(fields) | Pattern::ObjectRest(fields, _) => {
                fields.iter().all(|(key, child)| !blocked(key) && pattern(child, at, visit))
                    && p.rest().is_none_or(|rest| pattern(rest, at, visit))
            }
            Pattern::Array(fields) | Pattern::ArrayRest(fields, _) => {
                fields.iter().all(|child| visit(at) && child.as_ref().is_none_or(|child| pattern(child, at, visit)))
                    && p.rest().is_none_or(|rest| pattern(rest, at, visit))
            }
            Pattern::Default(child, init) => pattern(child, at, visit) && generator_operand(init, visit, false),
            Pattern::ComputedObject(fields, rest) => {
                fields.iter().all(|(key, child)| {
                    let valid_key = match key {
                        BindingKey::Static(key) => !blocked(key),
                        BindingKey::Computed(key) => generator_operand(key, visit, false),
                    };
                    valid_key && pattern(child, at, visit)
                }) && rest.as_ref().is_none_or(|rest| pattern(rest, at, visit))
            }
            Pattern::Member(_) => false,
        }
    }
    visit(stmt.at) && match &stmt.kind {
        S::Empty => true,
        S::Bind(items) => items.iter().all(|(_, _, init)| visit(stmt.at) && init.as_ref().is_none_or(|e| expr(e, visit))),
        S::Destructure(items, _) => items.iter().all(|(target, init)| {
            pattern(target, stmt.at, visit) && init.as_ref().is_none_or(|e| expr(e, visit))
        }),
        S::Expr(e) | S::Throw(e) | S::YieldStar(e) => expr(e, visit),
        S::Yield(e) | S::Return(e) => e.as_ref().is_none_or(|e| expr(e, visit)),
        S::YieldBind(name, _, e) => !reserved(name) && !blocked(name)
            && e.as_ref().is_none_or(|e| expr(e, visit)),
        S::YieldStarBind(name, _, e) => !reserved(name) && !blocked(name) && expr(e, visit),
        _ => false,
    }
}

pub(crate) fn async_generator_statement(stmt: &Stmt) -> bool {
    match &stmt.kind {
        S::YieldBind(name, ..) | S::YieldStarBind(name, ..) => !reserved(name) && !blocked(name),
        S::Empty | S::Bind(_) | S::Destructure(..) | S::Expr(_) | S::Throw(_) | S::Yield(_) | S::YieldStar(_) | S::Return(_) => true,
        _ => false,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SwitchCase {
    pub at: usize,
    pub test: Option<Expr>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct CatchClause {
    pub name: Option<String>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Pattern {
    Name(String),
    Object(Vec<(String, Pattern)>),
    Array(Vec<Option<Pattern>>),
    // Keep the serialized forms of patterns without rest unchanged.
    ObjectRest(Vec<(String, Pattern)>, Box<Pattern>),
    ArrayRest(Vec<Option<Pattern>>, Box<Pattern>),
    Default(Box<Pattern>, Expr),
    // Static-only objects retain their checkpoint representation.
    ComputedObject(Vec<(BindingKey, Pattern)>, Option<Box<Pattern>>),
    Member(Expr),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum BindingKey {
    Static(String),
    Computed(Expr),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum PatternMode {
    Declare(bool),
    Assign,
}

impl Pattern {
    pub(crate) fn generator_loop_names(&self, visit: &mut impl FnMut(&str) -> bool) -> bool {
        let valid = match self {
            Self::Name(name) => return !reserved(name) && !blocked(name) && visit(name),
            Self::Object(fields) | Self::ObjectRest(fields, _) => fields.iter().all(|(key, child)| !blocked(key) && child.generator_loop_names(visit)),
            Self::Array(items) | Self::ArrayRest(items, _) => items.iter().flatten().all(|child| child.generator_loop_names(visit)),
            Self::Default(child, init) => generator_operand(init, &mut |_| true, false) && child.generator_loop_names(visit),
            Self::ComputedObject(fields, _) => fields.iter().all(|(key, child)| {
                let valid_key = match key {
                    BindingKey::Static(key) => !blocked(key),
                    BindingKey::Computed(expr) => generator_operand(expr, &mut |_| true, false),
                };
                valid_key && child.generator_loop_names(visit)
            }),
            Self::Member(_) => false,
        };
        valid && self.rest().is_none_or(|rest| rest.generator_loop_names(visit))
    }

    pub(crate) fn member_target(&self) -> Option<(&Expr, Option<&Expr>)> {
        match self {
            Self::Member(target) => Some((target, None)),
            Self::Default(child, init) => match child.as_ref() {
                Self::Member(target) => Some((target, Some(init))),
                _ => None,
            },
            _ => None,
        }
    }

    fn object(properties: Vec<(BindingKey, Self)>, rest: Option<Box<Self>>) -> Self {
        if properties.iter().any(|(key, _)| matches!(key, BindingKey::Computed(_))) {
            return Self::ComputedObject(properties, rest);
        }
        let properties = properties.into_iter().map(|(key, child)| {
            let BindingKey::Static(key) = key else { unreachable!() };
            (key, child)
        }).collect();
        match rest {
            Some(rest) => Self::ObjectRest(properties, rest),
            None => Self::Object(properties),
        }
    }

    pub(crate) fn rest(&self) -> Option<&Self> {
        match self {
            Self::ObjectRest(_, rest) | Self::ArrayRest(_, rest) => Some(rest),
            Self::ComputedObject(_, rest) => rest.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn has_binding_expression(&self) -> bool {
        match self {
            Self::Default(..) | Self::ComputedObject(..) | Self::Member(_) => true,
            Self::Name(_) => false,
            Self::Object(items) | Self::ObjectRest(items, _) => {
                items.iter().any(|(_, item)| item.has_binding_expression()) || self.rest().is_some_and(Self::has_binding_expression)
            }
            Self::Array(items) | Self::ArrayRest(items, _) => {
                items.iter().flatten().any(Self::has_binding_expression) || self.rest().is_some_and(Self::has_binding_expression)
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum BindingTarget<'a> {
    Name(&'a str),
    Pattern(&'a Pattern),
}

impl S {
    pub(crate) fn catch_handler(&self) -> Option<(Option<BindingTarget<'_>>, &[Stmt])> {
        match self {
            Self::Try(_, name, body) => Some((name.as_deref().map(BindingTarget::Name), body)),
            Self::TryFinally(_, handler, _) => {
                let handler = handler.as_ref()?;
                Some((handler.name.as_deref().map(BindingTarget::Name), &handler.body))
            }
            Self::TryPattern(_, pattern, body, _) => Some((Some(BindingTarget::Pattern(pattern)), body)),
            _ => None,
        }
    }

    pub(crate) fn finally_body(&self) -> Option<&[Stmt]> {
        match self {
            Self::TryFinally(_, _, body) => Some(body),
            Self::TryPattern(_, _, _, body) => body.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn item_loop(&self) -> Option<(BindingTarget<'_>, PatternMode, &Expr, &Stmt)> {
        match self {
            Self::GeneratorForOf(name, constant, source, body) | Self::GeneratorForAwait(name, constant, source, body) =>
                Some((BindingTarget::Name(name), PatternMode::Declare(*constant), source, body)),
            Self::GeneratorForPattern(pattern, constant, _, source, body) => Some((BindingTarget::Pattern(pattern), PatternMode::Declare(*constant), source, body)),
            Self::ForOf(name, constant, source, body) => {
                Some((BindingTarget::Name(name), PatternMode::Declare(*constant), source, body))
            }
            Self::ForOfPattern(pattern, constant, source, body) => {
                Some((BindingTarget::Pattern(pattern), PatternMode::Declare(*constant), source, body))
            }
            Self::ForOfAssign(pattern, source, body) => {
                Some((BindingTarget::Pattern(pattern), PatternMode::Assign, source, body))
            }
            Self::ForAwaitOf(pattern, mode, source, body) | Self::ForIn(pattern, mode, source, body) => {
                let target = match (pattern, mode) {
                    (Pattern::Name(name), PatternMode::Declare(_)) => BindingTarget::Name(name),
                    _ => BindingTarget::Pattern(pattern),
                };
                Some((target, *mode, source, body))
            }
            _ => None,
        }
    }

    pub(crate) fn declaration(
        &self,
        index: usize,
    ) -> Option<(BindingTarget<'_>, bool, Option<&Expr>)> {
        match self {
            Self::Bind(bindings) => {
                let (name, constant, init) = bindings.get(index)?;
                Some((BindingTarget::Name(name), *constant, init.as_ref()))
            }
            Self::Destructure(bindings, constant) => {
                let (pattern, init) = bindings.get(index)?;
                let target = match pattern {
                    Pattern::Name(name) => BindingTarget::Name(name),
                    _ => BindingTarget::Pattern(pattern),
                };
                Some((target, *constant, init.as_ref()))
            }
            _ => None,
        }
    }

    pub(crate) fn declarations(
        &self,
    ) -> impl Iterator<Item = (BindingTarget<'_>, bool, Option<&Expr>)> {
        (0..).map_while(move |index| self.declaration(index))
    }
}
pub(crate) fn diagnostic(
    code: &str,
    at: usize,
    kind: &str,
    message: impl Into<String>,
) -> Diagnostic {
    let prefix = &code[..at.min(code.len())];
    Diagnostic {
        kind: kind.into(),
        message: message.into(),
        line: Some(prefix.bytes().filter(|b| *b == b'\n').count() + 1),
        column: Some(prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1),
    }
}
pub(crate) fn blocked(key: &str) -> bool {
    matches!(key, "__proto__" | "constructor" | "prototype")
}
pub(crate) fn reserved(key: &str) -> bool {
    matches!(
        key,
        "tools"
            | "search"
            | "describe"
            | "JSON"
            | "Object"
            | "Array"
            | "String"
            | "Number"
            | "Boolean"
            | "Function"
            | "BigInt"
            | "RegExp"
            | "Date"
            | "URL"
            | "URLSearchParams"
            | "Headers"
            | "Map"
            | "Set"
            | "Math"
            | "console"
            | "Promise"
            | "suspend"
            | "undefined"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delimiter {
    Paren,
    Bracket,
    Brace,
    Template,
    Substitution(usize),
}

fn parser_complexity(code: &str, at: usize) -> Diagnostic {
    diagnostic(code, at, "limit", "Parser complexity limit exceeded (nesting or expression run)")
}

fn line_terminator(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}')
}

// Match only the token boundary of the pinned Oxc lexer's read_regex, not its
// pattern grammar. An unterminated pattern or an unknown/duplicate ASCII flag
// is a lexer error, which parse_literal_regexp immediately makes fatal. Such a
// regexp interpretation cannot expose any later code to the parser.
fn regexp_end(code: &str, at: usize, work: &mut usize) -> Result<Option<usize>, Diagnostic> {
    // Oxc starts after the entire `/=` token, though `=` belongs to the pattern.
    let start = at + 1 + usize::from(code.as_bytes().get(at + 1) == Some(&b'='));
    let mut escaped = false;
    let mut class = false;
    for (offset, c) in code[start..].char_indices() {
        *work = work.checked_sub(c.len_utf8()).ok_or_else(|| parser_complexity(code, at))?;
        if line_terminator(c) {
            break;
        }
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => {
                let mut end = start + offset + 1;
                let mut seen = 0u8;
                for flag in code[end..].bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$')) {
                    let Some(bit) = b"dgimsuvy".iter().position(|&b| b == flag) else { return Ok(None) };
                    if seen & (1 << bit) != 0 { return Ok(None); }
                    seen |= 1 << bit;
                    end += 1;
                }
                return Ok(Some(end));
            }
            _ => {}
        }
    }
    Ok(None)
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Lexical {
    delimiters: Vec<Delimiter>,
    previous_identifier: bool,
    member_key: bool,
    quote: Option<char>,
    line_comment: bool,
    block_comment: bool,
    // An actual JS punctuator ending in `=` cannot terminate an expression or
    // complete a statement. In mjs, a slash directly after it (ignoring trivia)
    // cannot be consumed as division. Do not infer goals from words, braces,
    // newlines, or whether a token looks like an expression end.
    needs_operand_after_equals: bool,
}

#[derive(Clone, Default)]
struct LexicalPath {
    lexical: Lexical,
    run: usize,
    recursive_tokens: usize,
}

fn guard_lexical(code: &str, limits: &Limits) -> Result<usize, Diagnostic> {
    const MAX_PATHS: usize = 16;
    let backticks = code.contains('`');
    let max_depth = limits.max_depth.min(64);
    let mut required_depth = 0;
    let mut regexp_work = code.len().saturating_mul(32);
    let mut endpoints = std::collections::BTreeMap::new();
    let mut active = vec![(0, LexicalPath::default())];
    active[0].1.lexical.line_comment = code.starts_with("#!");
    let enqueue = |active: &mut Vec<(usize, LexicalPath)>, at, path: LexicalPath| {
        if let Some((_, other)) = active.iter_mut().find(|(pos, other)| *pos == at && other.lexical == path.lexical) {
            // Both limits are monotone until the same lexical event resets the
            // run. Taking maxima cannot discard either interpretation's cost.
            other.run = other.run.max(path.run);
            other.recursive_tokens = other.recursive_tokens.max(path.recursive_tokens);
        } else {
            if active.len() == MAX_PATHS { return Err(parser_complexity(code, at)); }
            let index = active.partition_point(|(pos, _)| *pos >= at);
            active.insert(index, (at, path));
        }
        Ok(())
    };
    // Advance in source order so paths can rejoin. A failure on ANY live path
    // rejects the source; a shadow quote/comment/delimiter must not be used as
    // evidence that Oxc cannot see later recursive syntax. No pattern AST is
    // constructed by this guard.
    while let Some((at, mut path)) = active.pop() {
        let mut chars = code[at..].chars();
        let Some(c) = chars.next() else {
            let Lexical { delimiters, quote, block_comment, .. } = &path.lexical;
            if !delimiters.is_empty() || quote.is_some() || *block_comment {
                return Err(diagnostic(code, at, "syntax", "Unterminated delimiter, string or comment"));
            }
            continue;
        };
        if c == '/' && !backticks && path.lexical.quote.is_none()
            && !path.lexical.line_comment && !path.lexical.block_comment
            && !matches!(chars.next(), Some('/' | '*'))
        {
            let end = if let Some(&end) = endpoints.get(&at) { end } else {
                let end = regexp_end(code, at, &mut regexp_work)?;
                endpoints.insert(at, end);
                end
            };
            if let Some(end) = end {
                let mut regexp = path.clone();
                regexp.lexical.previous_identifier = false;
                regexp.lexical.member_key = false;
                regexp.lexical.needs_operand_after_equals = false;
                regexp.run += 1;
                if regexp.run > 512 { return Err(parser_complexity(code, at)); }
                enqueue(&mut active, end, regexp)?;
                if path.lexical.needs_operand_after_equals { continue; }
            }
        }
        let next = path.advance(code, at, c, max_depth, backticks)?;
        required_depth = required_depth.max(path.lexical.delimiters.len());
        enqueue(&mut active, next, path)?;
    }
    Ok(required_depth)
}

impl LexicalPath {
    fn advance(&mut self, code: &str, at: usize, c: char, max_depth: usize, backticks: bool) -> Result<usize, Diagnostic> {
        let LexicalPath { lexical, run, recursive_tokens } = self;
        let Lexical { delimiters, previous_identifier, member_key, quote, line_comment, block_comment, needs_operand_after_equals } = lexical;
        let mut chars = code[at + c.len_utf8()..].char_indices();
        let peek = |chars: &std::str::CharIndices<'_>| chars.as_str().chars().next();
        let offset = |chars: &std::str::CharIndices<'_>| code.len() - chars.as_str().len();
        let complexity = || parser_complexity(code, at);
        let mismatched = || diagnostic(code, at, "syntax", "Mismatched parser delimiter");
        if delimiters.last() == Some(&Delimiter::Template) {
            match c {
                '\\' => { chars.next(); }
                '`' => {
                    delimiters.pop();
                }
                '$' if peek(&chars) == Some('{') => {
                    chars.next();
                    *run += 2;
                    *recursive_tokens += 1;
                    if delimiters.len() >= max_depth || *run > 512 || *recursive_tokens > 256 {
                        return Err(complexity());
                    }
                    // Keep the enclosing expression run alive across every substitution.
                    // Braces/commas inside a substitution only reset its own run.
                    delimiters.push(Delimiter::Substitution(*run));
                    *run = 0;
                }
                _ => return Ok(offset(&chars)),
            }
            *previous_identifier = false;
            *member_key = false;
            return Ok(offset(&chars));
        }
        if *line_comment {
            if line_terminator(c) {
                *line_comment = false;
            }
            return Ok(offset(&chars));
        }
        if *block_comment {
            if c == '*' && peek(&chars) == Some('/') {
                chars.next();
                *block_comment = false;
            }
            return Ok(offset(&chars));
        }
        if let Some(q) = *quote {
            if c == '\\' {
                if chars.next().is_some_and(|(_, c)| c == '\r')
                    && peek(&chars) == Some('\n')
                {
                    chars.next();
                }
            } else if c == q {
                *quote = None;
                *previous_identifier = false;
            } else if matches!(c, '\r' | '\n') {
                return Err(diagnostic(code, at, "syntax", "Unterminated quoted string"));
            }
            return Ok(offset(&chars));
        }
        if c == '/' && peek(&chars) == Some('/') {
            chars.next();
            *previous_identifier = false;
            *line_comment = true;
            return Ok(offset(&chars));
        }
        if c == '/' && peek(&chars) == Some('*') {
            chars.next();
            *previous_identifier = false;
            *block_comment = true;
            return Ok(offset(&chars));
        }
        if c == '/' && backticks {
            return Err(diagnostic(
                code, at, "unsupported",
                "Division and regexp syntax are unsupported in source containing backticks",
            ));
        }
        if c == '\\' {
            return Err(diagnostic(
                code,
                at,
                "unsupported",
                "Escaped identifiers are unsupported",
            ));
        }
        if !c.is_whitespace() && c != '\u{feff}' {
            *needs_operand_after_equals = c == '=';
        }
        if matches!(c, '\'' | '"') {
            *quote = Some(c);
            *run += 1;
            if *run > 512 {
                return Err(complexity());
            }
            return Ok(offset(&chars));
        }
        if matches!(
            c,
            '!' | '+'
                | '-'
                | '~'
                | '?'
                | ':'
                | '='
                | '&'
                | '|'
                | '^'
                | '*'
                | '/'
                | '%'
                | '<'
                | '>'
                | '`'
        ) {
            *recursive_tokens += 1;
        }
        if !*previous_identifier && (c.is_ascii_alphabetic() || c == '_') {
            let tail = &code[at..];
            let end = tail
                .find(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
                .unwrap_or(tail.len());
            let word = &tail[..end];
            let word_is_member = std::mem::take(member_key);
            // Unsupported recursive statement/expression introducers must not reach
            // Oxc, even if ordinary delimiter/run guards would allow their shape.
            if !word_is_member
                && !tail[end..].trim_start().starts_with(':')
                && matches!(
                    word,
                    "with"
                        | "export"
                        | "debugger"
                )
            {
                return Err(diagnostic(
                    code,
                    at,
                    "unsupported",
                    format!("Unsupported syntax introducer: {word}"),
                ));
            }
            // Count recursive expressions, not member or literal property names.
            if matches!(word, "delete" | "yield" | "new" | "extends") && !word_is_member && !tail[end..].trim_start().starts_with(':') {
                *recursive_tokens += 1;
            }
            for keyword in [
                "if", "else", "function", "try", "catch", "while", "for", "async",
                "await", "typeof", "void", "do", "switch",
            ] {
                if let Some(rest) = tail.strip_prefix(keyword) {
                    if !rest
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
                    {
                        *recursive_tokens += 1;
                        break;
                    }
                }
            }
        }
        *previous_identifier = c.is_alphanumeric() || c == '_' || c == '$';
        if !c.is_whitespace() {
            *run += c.len_utf8();
        }
        match c {
            '(' => {
                delimiters.push(Delimiter::Paren);
                *member_key = false;
            }
            '[' => {
                delimiters.push(Delimiter::Bracket);
                *member_key = false;
            }
            '{' => {
                delimiters.push(Delimiter::Brace);
                *run = 0;
            }
            ')' => {
                if delimiters.pop() != Some(Delimiter::Paren) { return Err(mismatched()); }
            }
            ']' => {
                if delimiters.pop() != Some(Delimiter::Bracket) {
                    return Err(mismatched());
                }
            }
            '}' => {
                *run = match delimiters.pop() {
                    Some(Delimiter::Brace) => 0,
                    Some(Delimiter::Substitution(outer_run)) => outer_run,
                    _ => return Err(mismatched()),
                };
            }
            '`' => delimiters.push(Delimiter::Template),
            ';' | ',' => *run = 0,
            '.' if code[at..].starts_with("...") => {
                chars.next();
                chars.next();
                *run += 2;
                *member_key = false;
            }
            '.' => *member_key = true,
            _ => {}
        }
        if delimiters.len() > max_depth || *run > 512 || *recursive_tokens > 256 {
            return Err(complexity());
        }
        Ok(offset(&chars))
    }
}

#[cfg(test)]
mod lexical_tests {
    use super::*;

    #[test]
    fn slash_coverage_does_not_depend_on_expression_end() {
        let limits = Limits::default();
        assert!(guard_lexical("return (7 ^ 3) / 2;", &limits).is_ok());
        assert!(guard_lexical("return 1 ^ /x/;", &limits).is_ok());
    }

    #[test]
    fn do_while_and_switch_keep_parser_guards() {
        let limits = Limits::default();
        let nested = format!("{}; {}", "do ".repeat(257), "while (false); ".repeat(257));
        assert_eq!(guard_lexical(&nested, &limits).unwrap_err().kind, "limit");
        for source in ["do /x/; while (false);", "switch (0) { case /x/: break; }"] {
            assert!(guard_lexical(source, &limits).is_ok());
        }
    }

    #[test]
    fn template_substitutions_do_not_bypass_parser_budgets() {
        let limits = Limits::default();
        let assert_limited = |source: &str| {
            assert_eq!(guard_lexical(source, &limits).unwrap_err().kind, "limit");
        };
        assert_limited(&format!("return {}0{};", "`${".repeat(64), "}`".repeat(64)));
        assert_limited(&format!("return `${{{}0{}}}`;", "(".repeat(64), ")".repeat(64)));
        assert_limited(&format!("return `${{x{}}}`;", ".a".repeat(256)));
        assert_limited(&format!("return `{}`;", "${!0}".repeat(128)));
        // The closing substitution must not reset an already-long enclosing run.
        assert_limited(&format!("return `a${{0}}`{};", ".a".repeat(253)));
        for terminator in ['\r', '\n', '\u{2028}', '\u{2029}'] {
            assert_limited(&format!("return `${{// comment{terminator}{}0}}`;", "!".repeat(256)));
        }
    }
}

/// Immutable, process-local source and lowered code. Clones share all program data.
#[derive(Clone)]
pub struct CompiledProgram {
    pub(super) source: Arc<str>,
    pub(super) body: Arc<[Stmt]>,
    pub(super) getters: Arc<[(String, Arc<Function>)]>,
    pub(super) methods: Arc<MethodDefs>,
    pub(super) classes: Arc<ClassDefs>,
    required_depth: usize,
    nodes: u64,
}

impl CompiledProgram {
    pub fn source(&self) -> &str { &self.source }

    pub(super) fn preflight(&self, limits: &Limits) -> Result<usize, Diagnostic> {
        source_limits(self.source(), limits)?;
        if self.required_depth > limits.max_depth || limits.max_steps.is_some_and(|max| self.nodes > max) {
            return Err(diagnostic(self.source(), 0, "limit", if self.required_depth > limits.max_depth { "AST nesting too deep" } else { "AST exceeds host step policy" }));
        }
        crate::preflight::check(self.source(), &self.body, limits)
    }
}

fn source_limits(code: &str, limits: &Limits) -> Result<(), Diagnostic> {
    if code.len().saturating_mul(64) > limits.allocation_limit() {
        return Err(diagnostic(
            code,
            0,
            "limit",
            "Source/AST allocation budget exceeded",
        ));
    }
    if code.len() > limits.max_source_bytes.min(64 * 1024) {
        return Err(diagnostic(code, 0, "limit", "Source length limit exceeded"));
    }
    Ok(())
}

pub(crate) fn parse(code: &str, limits: &Limits) -> Result<CompiledProgram, Diagnostic> {
    source_limits(code, limits)?;
    let required_depth = guard_lexical(code, limits)?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, code, SourceType::mjs())
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            ..ParseOptions::default()
        })
        .parse();
    if let Some(error) = parsed.errors.first() {
        let at = error
            .labels
            .as_ref()
            .and_then(|labels| labels.first())
            .map_or(0, |label| label.offset());
        return Err(diagnostic(code, at, "syntax", error.to_string()));
    }
    if parsed.panicked {
        return Err(diagnostic(code, 0, "syntax", "Parser could not complete"));
    }
    let mut lower = Lower {
        code,
        max_depth: limits.max_depth.min(64),
        required_depth,
        nodes: 0,
        max_nodes: limits.max_steps,
        control: Control { var_names: Some(BTreeSet::new()), ..Default::default() },
        class_names: BTreeSet::new(),
        class_defs: Default::default(),
        getters: Vec::new(),
        computed_methods: MethodDefs::default(),
        argument_reads: 0,
    };
    let mut body = Vec::new();
    let mut module_objects = BTreeSet::new();
    for stmt in &parsed.program.body {
        let js::Statement::ImportDeclaration(import) = stmt else { continue };
        lower.guard(import.span, 1)?;
        let module = import.source.value.as_str();
        let module = module.strip_prefix("node:").unwrap_or(module);
        let exports = native_module_exports(module);
        if exports.is_empty() || import.with_clause.is_some() || import.phase.is_some() {
            return lower.err(import.span, "Only native url, util and buffer imports without attributes are available");
        }
        let mut bindings = Vec::new();
        for spec in import.specifiers.iter().flatten() {
            lower.guard(spec.span(), 2)?;
            let (local, exported) = match spec {
                js::ImportDeclarationSpecifier::ImportSpecifier(named) => (named.local.name, Some(named.imported.name())),
                js::ImportDeclarationSpecifier::ImportDefaultSpecifier(default) => (default.local.name, None),
                js::ImportDeclarationSpecifier::ImportNamespaceSpecifier(ns) => (ns.local.name, None),
            };
            let exported = exported.as_ref().map(|name| name.as_str());
            if blocked(local.as_str()) || (reserved(local.as_str()) && exported != Some(local.as_str())) { return lower.err(spec.span(), "Reserved import binding"); }
            let at = spec.span().start as usize;
            let name = |key| Expr { at, kind: E::Name(key) };
            let source = {
                // Internal lexical bindings cannot be named by script. The ordinary heap
                // snapshots both module records and all aliases with no custom restore path.
                let key = format!("#module:{module}");
                let properties = || exports.iter().map(|export| (export.to_string(), name(format!("#import:{export}")))).collect::<Vec<_>>();
                if module_objects.insert(key.clone()) {
                    bindings.push((key.clone(), true, Some(Expr { at, kind: E::Object(properties()) })));
                }
                if !matches!(spec, js::ImportDeclarationSpecifier::ImportDefaultSpecifier(_)) {
                    let namespace = format!("#namespace:{module}");
                    if module_objects.insert(namespace.clone()) {
                        let mut props = properties();
                        props.push(("default".into(), name(key)));
                        bindings.push((namespace.clone(), true, Some(Expr { at, kind: E::Object(props) })));
                    }
                    match exported {
                        None => namespace,
                        Some("default") => format!("#module:{module}"),
                        Some(export) if exports.contains(&export) => format!("#import:{export}"),
                        _ => return lower.err(spec.span(), "Unavailable native module export"),
                    }
                } else { key }
            };
            bindings.push((local.to_string(), true, Some(name(source))));
        }
        body.push(Stmt { at: import.span.start as usize, kind: S::Bind(bindings) });
    }
    for stmt in &parsed.program.body {
        if matches!(stmt, js::Statement::VariableDeclaration(v) if matches!(v.kind, js::VariableDeclarationKind::Using | js::VariableDeclarationKind::AwaitUsing)) {
            return lower.syntax(stmt.span(), "using requires a block or function body");
        }
        if !matches!(stmt, js::Statement::ImportDeclaration(_)) { classes::append(&mut body,lower.stmt(stmt, 1)?); }
    }
    lower.hoist_vars(&mut body, &[], 0);
    let library = iterator_library();
    lower.computed_methods.slots.extend(library.1.slots.iter().map(|(at,f)| (*at,f.clone())));
    lower.computed_methods.callbacks.extend(library.1.callbacks.iter().map(|(at,f)| (*at,f.clone())));
    Ok(CompiledProgram { source: code.into(), body: body.into(), getters: lower.getters.into(),
        methods: Arc::new(lower.computed_methods), classes: Arc::new(lower.class_defs),
        required_depth: lower.required_depth, nodes: lower.nodes })
}

// Private program sites never overlap user source (capped at 64 KiB). Keeping
// their IDs stable lets script-iterator validation recover saved symbol slots.
pub(crate) fn iterator_library() -> &'static (Arc<Function>, MethodDefs) {
    static LIB: std::sync::OnceLock<(Arc<Function>, MethodDefs)> = std::sync::OnceLock::new();
    LIB.get_or_init(|| lower_helper(65537, include_str!("runtime/iterator_helpers.js")))
}

pub(crate) fn set_like_library() -> &'static Arc<Function> {
    static LIB: std::sync::OnceLock<Arc<Function>> = std::sync::OnceLock::new();
    LIB.get_or_init(|| lower_helper(131073, include_str!("runtime/set_like.js")).0)
}

fn lower_helper(base: usize, source: &str) -> (Arc<Function>, MethodDefs) {
    let code = " ".repeat(base) + source;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &code, SourceType::mjs()).parse();
    assert!(parsed.errors.is_empty());
    let mut lower = Lower { code: &code, max_depth: 64, required_depth: 0, nodes: 0, max_nodes: Some(10000),
        class_names: Default::default(), class_defs: Default::default(), control: Default::default(),
        getters: vec![], computed_methods: Default::default(), argument_reads: 0 };
    let stmt = lower.stmt(&parsed.program.body[0], 1).expect("private helper must lower");
    let S::Expr(Expr { kind: E::Function(f), .. }) = stmt.kind else { unreachable!() };
    (f, lower.computed_methods)
}
pub(crate) fn native_module_exports(module: &str) -> &'static [&'static str] {
    match module { "url" => &["URL", "URLSearchParams"], "util" => &["TextEncoder", "TextDecoder"], "buffer" => &["Buffer", "atob", "btoa"], _ => &[] }
}

fn valid_target(e: &Expr, effectful_keys: bool) -> bool {
    match &e.kind {
        E::Name(n) => !reserved(n) && !blocked(n),
        E::Member(base, key) => {
            valid_target(base, effectful_keys)
                && match &key.kind {
                    E::Literal(serde_json::Value::String(s)) => !blocked(s),
                    E::Literal(serde_json::Value::Number(_)) | E::Name(_) => true,
                    _ => effectful_keys,
                }
        }
        _ => false,
    }
}
pub(crate) struct ClassDef {
    pub(crate) accessors:BTreeMap<String,Vec<(String,Arc<Function>)>>,
    pub(crate) static_accessors:BTreeMap<String,Vec<(String,Arc<Function>)>>,
    pub(crate) adapters:BTreeMap<String,Vec<Arc<Function>>>,
    pub(crate) static_storage: bool,
    pub(crate) static_methods: BTreeMap<String,(String,Arc<Function>)>,
    pub(crate) keys: BTreeSet<String>,
    pub(crate) parent: Option<usize>,
    pub(crate) init: Arc<Function>,
    pub(crate) fields: Arc<Function>,
    pub(crate) name: String,
    pub(crate) factory: Arc<Function>,
    pub(crate) marker: Arc<Function>,
    pub(crate) methods: BTreeMap<String, (String, Arc<Function>)>,
}
pub(crate) type ClassDefs = BTreeMap<usize, ClassDef>;
#[derive(Default)]
pub(crate) struct MethodDefs {
    pub template_sites: BTreeSet<usize>,
    pub dynamic_accessors: Vec<Arc<Function>>,
    pub slots: BTreeMap<usize, Arc<Function>>,
    pub callbacks: BTreeMap<usize, Arc<Function>>,
}
struct Lower<'a> {
    argument_reads: usize,
    class_defs: ClassDefs,
    class_names: BTreeSet<String>,
    getters: Vec<(String, Arc<Function>)>,
    computed_methods: MethodDefs,
    code: &'a str,
    max_depth: usize,
    required_depth: usize,
    nodes: u64,
    max_nodes: Option<u64>,
    control: Control,
}

// These two source-independent script callbacks are registered only in programs
// which use an implicit arguments binding. They never resolve a host callable.
pub(crate) const ARGUMENTS_FACTORY: usize = usize::MAX - 2;
fn arguments_iterator(defs:&mut MethodDefs) {
    if defs.slots.contains_key(&ARGUMENTS_FACTORY){return;}
    let at=ARGUMENTS_FACTORY;
    let e=|kind|Expr{at,kind};let s=|kind|Stmt{at,kind};
    let name=|n:&str|e(E::Name(n.into()));let literal=|n:&str|e(E::Literal(n.into()));
    let mem=|a,b|e(E::Member(Box::new(a),Box::new(b)));
    let function=|name:&str,body|Arc::new(Function{name:name.into(),arguments:false,params:vec![],body,asynchronous:false,generator:false,parameter_patterns:None});
    let done=e(E::Binary(">=".into(),Box::new(name("#i")),Box::new(mem(name("#items"),literal("length")))));
    let result=|v:Option<Expr>|{let mut fields=vec![("done".into(),e(E::Literal(v.is_none().into())))];if let Some(v)=v{fields.push(("value".into(),v));}Box::new(s(S::Return(Some(e(E::Object(fields))))))};
    let next=function("next",vec![s(S::If(done,result(None),None)),*result(Some(mem(name("#items"),e(E::Update(Box::new(name("#i")),true,false)))))]);
    let factory=function("argumentsValues",vec![s(S::Bind(vec![("#method".into(),true,None)])),s(S::Bind(vec![("#items".into(),true,Some(e(E::Unary("#arguments-values".into(),Box::new(name("#receiver")))))),("#i".into(),false,Some(e(E::Literal(0.into()))))])),s(S::Return(Some(e(E::Object(vec![("next".into(),e(E::Function(next.clone())))])))))]);
    defs.callbacks.insert(at+1,next);defs.callbacks.insert(at,factory.clone());defs.slots.insert(at,factory);
}

#[derive(Default)]
struct Control {
    var_names: Option<BTreeSet<String>>,
    patterned_params: BTreeSet<String>,
    ordinary_receiver: bool,
    receiver_used: bool,
    class_receiver: bool,
    derived_cell: bool,
    super_site: Option<usize>,
    static_super: bool,
    getter: bool,
    labels: Vec<Label>,
    breakable: usize,
    iterations: usize,
}

struct Label {
    name: String,
    at: usize,
    iteration: Option<usize>,
}

fn is_iteration(stmt: &js::Statement<'_>) -> bool {
    matches!(stmt, js::Statement::WhileStatement(_) | js::Statement::DoWhileStatement(_)
        | js::Statement::ForStatement(_) | js::Statement::ForOfStatement(_) | js::Statement::ForInStatement(_))
}

impl Lower<'_> {
    fn syntax<T>(&self, span: Span, message: &str) -> Result<T, Diagnostic> {
        Err(diagnostic(self.code, span.start as usize, "syntax", message))
    }

    fn in_function<T>(&mut self, lower: impl FnOnce(&mut Self) -> Result<T, Diagnostic>) -> Result<T, Diagnostic> {
        let outer = std::mem::take(&mut self.control);
        let result = lower(self);
        self.control = outer;
        result
    }

    fn err<T>(&self, span: Span, message: &str) -> Result<T, Diagnostic> {
        Err(diagnostic(
            self.code,
            span.start as usize,
            "unsupported",
            message,
        ))
    }
    fn guard(&mut self, span: Span, depth: usize) -> Result<(), Diagnostic> {
        self.nodes += 1;
        self.required_depth = self.required_depth.max(depth + 1);
        if depth >= self.max_depth || self.max_nodes.is_some_and(|max| self.nodes > max) {
            return Err(diagnostic(
                self.code,
                span.start as usize,
                "limit",
                if depth >= self.max_depth { "AST nesting too deep" } else { "AST exceeds host node policy" },
            ));
        }
        Ok(())
    }
    fn binding(&self, b: &js::BindingPattern<'_>) -> Result<String, Diagnostic> {
        match &b.kind {
            js::BindingPatternKind::BindingIdentifier(i)
                if !reserved(&i.name) && !blocked(&i.name) =>
            {
                Ok(i.name.to_string())
            }
            _ => self.err(
                b.span(),
                "Only simple, non-reserved identifier bindings are supported",
            ),
        }
    }
    fn pattern(
        &mut self,
        b: &js::BindingPattern<'_>,
        depth: usize,
        names: &mut BTreeSet<String>,
    ) -> Result<Pattern, Diagnostic> {
        self.guard(b.span(), depth)?;
        Ok(match &b.kind {
            js::BindingPatternKind::BindingIdentifier(_) => {
                let name = self.binding(b)?;
                if !names.insert(name.clone()) {
                    return Err(diagnostic(
                        self.code,
                        b.span().start as usize,
                        "binding",
                        format!("Duplicate binding: {name}"),
                    ));
                }
                Pattern::Name(name)
            }
            js::BindingPatternKind::ObjectPattern(object) => {
                let mut properties = Vec::new();
                for property in &object.properties {
                    let key = self.pattern_key(&property.key, property.computed, property.span, depth + 1)?;
                    properties.push((key, self.pattern(&property.value, depth + 1, names)?));
                }
                let rest = if let Some(rest) = &object.rest {
                    if !matches!(&rest.argument.kind, js::BindingPatternKind::BindingIdentifier(_)) {
                        return self.err(rest.span, "Object rest requires an identifier binding");
                    }
                    Some(Box::new(self.pattern(&rest.argument, depth + 1, names)?))
                } else {
                    None
                };
                Pattern::object(properties, rest)
            }
            js::BindingPatternKind::ArrayPattern(array) => {
                let mut items = Vec::new();
                for item in &array.elements {
                    items.push(if let Some(item) = item {
                        Some(self.pattern(item, depth + 1, names)?)
                    } else {
                        self.guard(b.span(), depth + 1)?;
                        None
                    });
                }
                if let Some(rest) = &array.rest {
                    if matches!(&rest.argument.kind, js::BindingPatternKind::AssignmentPattern(_)) {
                        return self.err(rest.span, "A rest binding cannot have a default");
                    }
                    Pattern::ArrayRest(items, Box::new(self.pattern(&rest.argument, depth + 1, names)?))
                } else {
                    Pattern::Array(items)
                }
            }
            js::BindingPatternKind::AssignmentPattern(default) => Pattern::Default(
                Box::new(self.pattern(&default.left, depth + 1, names)?),
                self.expr(&default.right, depth + 1)?,
            ),
        })
    }

    fn pattern_key(&mut self, key: &js::PropertyKey<'_>, computed: bool, span: Span, depth: usize) -> Result<BindingKey, Diagnostic> {
        if computed {
            let Some(expr) = key.as_expression() else {
                return self.err(span, "Unsupported computed binding key");
            };
            let expr = self.expr(expr, depth)?;
            if matches!(&expr.kind, E::Literal(serde_json::Value::String(s)) if blocked(s)) {
                return self.err(span, "Prototype binding keys are forbidden");
            }
            return Ok(BindingKey::Computed(expr));
        }
        let key = match key {
            js::PropertyKey::StaticIdentifier(i) => i.name.to_string(),
            js::PropertyKey::StringLiteral(s) => s.value.to_string(),
            js::PropertyKey::NumericLiteral(n) => n.value.to_string(),
            _ => return self.err(span, "Unsupported object binding key"),
        };
        if blocked(&key) {
            return self.err(span, "Prototype binding keys are forbidden");
        }
        Ok(BindingKey::Static(key))
    }

    fn assignment_name(&self, name: &str, span: Span) -> Result<Pattern, Diagnostic> {
        if reserved(name) || blocked(name) {
            return self.err(span, "Destructuring assignment requires a non-reserved local identifier");
        }
        Ok(Pattern::Name(name.to_string()))
    }

    fn assignment_item(&mut self, item: &js::AssignmentTargetMaybeDefault<'_>, depth: usize) -> Result<Pattern, Diagnostic> {
        if let js::AssignmentTargetMaybeDefault::AssignmentTargetWithDefault(default) = item {
            self.guard(default.span, depth)?;
            Ok(Pattern::Default(
                Box::new(self.assignment_pattern(&default.binding, depth + 1)?),
                self.expr(&default.init, depth + 1)?,
            ))
        } else if let Some(target) = item.as_assignment_target() {
            self.assignment_pattern(target, depth)
        } else {
            self.err(item.span(), "Unsupported destructuring assignment target")
        }
    }

    fn assignment_pattern(&mut self, target: &js::AssignmentTarget<'_>, depth: usize) -> Result<Pattern, Diagnostic> {
        self.guard(target.span(), depth)?;
        Ok(match target {
            js::AssignmentTarget::AssignmentTargetIdentifier(id) => self.assignment_name(&id.name, id.span)?,
            js::AssignmentTarget::StaticMemberExpression(_) | js::AssignmentTarget::ComputedMemberExpression(_) => {
                Pattern::Member(self.lower_target(target, depth, true)?)
            }
            js::AssignmentTarget::ArrayAssignmentTarget(array) => {
                let mut items = Vec::new();
                for item in &array.elements {
                    items.push(if let Some(item) = item {
                        Some(self.assignment_item(item, depth + 1)?)
                    } else {
                        self.guard(array.span, depth + 1)?;
                        None
                    });
                }
                match &array.rest {
                    Some(rest) => Pattern::ArrayRest(items, Box::new(self.assignment_pattern(&rest.target, depth + 1)?)),
                    None => Pattern::Array(items),
                }
            }
            js::AssignmentTarget::ObjectAssignmentTarget(object) => {
                let mut properties = Vec::new();
                for property in &object.properties {
                    properties.push(match property {
                        js::AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(p) => {
                            self.guard(p.span, depth + 1)?;
                            let name = &p.binding.name;
                            let child = self.assignment_name(name, p.binding.span)?;
                            let child = match &p.init {
                                Some(init) => {
                                    self.guard(p.binding.span, depth + 2)?;
                                    Pattern::Default(Box::new(child), self.expr(init, depth + 2)?)
                                }
                                None => child,
                            };
                            (BindingKey::Static(name.to_string()), child)
                        }
                        js::AssignmentTargetProperty::AssignmentTargetPropertyProperty(p) => (
                            self.pattern_key(&p.name, p.computed, p.span, depth + 1)?,
                            self.assignment_item(&p.binding, depth + 1)?,
                        ),
                    });
                }
                let rest = if let Some(rest) = &object.rest {
                    if !matches!(&rest.target, js::AssignmentTarget::AssignmentTargetIdentifier(_)
                        | js::AssignmentTarget::StaticMemberExpression(_) | js::AssignmentTarget::ComputedMemberExpression(_)) {
                        return self.err(rest.span, "Object rest assignment requires a local identifier or member target");
                    }
                    Some(Box::new(self.assignment_pattern(&rest.target, depth + 1)?))
                } else {
                    None
                };
                Pattern::object(properties, rest)
            }
            _ => return self.err(target.span(), "Unsupported destructuring assignment target"),
        })
    }
    fn params(
        &mut self, p: &js::FormalParameters<'_>, depth: usize,
    ) -> Result<(Vec<String>, Option<ParameterPatterns>), Diagnostic> {
        if p.rest.is_some() || p.items.iter().any(|item| {
            !matches!(&item.pattern.kind, js::BindingPatternKind::BindingIdentifier(_))
        }) {
            let mut names = BTreeSet::new();
            let items = p.items.iter().map(|item| self.pattern(&item.pattern, depth, &mut names))
                .collect::<Result<Vec<_>, _>>()?;
            let rest = if let Some(rest) = &p.rest {
                if !matches!(&rest.argument.kind, js::BindingPatternKind::BindingIdentifier(_)) {
                    return self.err(rest.span, "A rest parameter requires an identifier binding");
                }
                let Pattern::Name(name) = self.pattern(&rest.argument, depth, &mut names)? else { unreachable!() };
                Some(name)
            } else {
                None
            };
            self.control.patterned_params = names;
            return Ok((Vec::new(), Some(ParameterPatterns { items, rest })));
        }
        let mut names = Vec::new();
        for p in &p.items {
            let n = self.binding(&p.pattern)?;
            if names.contains(&n) {
                return self.err(p.span, "Duplicate parameter");
            }
            names.push(n);
        }
        Ok((names, None))
    }
    fn list(
        &mut self,
        list: &[js::Statement<'_>],
        depth: usize,
    ) -> Result<Vec<Stmt>, Diagnostic> {
        let mut out=Vec::with_capacity(list.len());for stmt in list{classes::append(&mut out,self.stmt(stmt,depth+1)?);}Ok(out)
    }
    // Allocate a single mutable slot in the activation, including for declarations
    // in unreachable blocks. Initializers stay on their original resumable paths.
    fn hoist_vars(&mut self, body: &mut Vec<Stmt>, params: &[String], at: usize) {
        let bindings: Vec<_> = self.control.var_names.take().into_iter().flatten()
            .filter(|name| !params.contains(name) && !self.control.patterned_params.contains(name)).map(|name| (name, false, None)).collect();
        if !bindings.is_empty() { body.insert(0, Stmt { at, kind: S::Bind(bindings) }); }
    }

    fn vars(
        &mut self,
        v: &js::VariableDeclaration<'_>,
        depth: usize,
    ) -> Result<S, Diagnostic> {
        if v.kind == js::VariableDeclarationKind::Var {
            let mut initializers = Vec::new();
            for d in &v.declarations {
                let mut names = BTreeSet::new();
                let pattern = self.pattern(&d.id, depth + 1, &mut names)?;
                let Some(vars) = &mut self.control.var_names else { return self.err(v.span, "var unavailable in this activation"); };
                vars.extend(names);
                if let Some(init) = &d.init {
                    let at = d.span.start as usize;
                    let rhs = Box::new(self.expr(init, depth + 1)?);
                    let kind = match pattern {
                        Pattern::Name(name) => E::Assign(Box::new(Expr { at, kind: E::Name(name) }), "=".into(), rhs),
                        pattern => E::DestructureAssign(Box::new(pattern), rhs),
                    };
                    initializers.push(Expr { at, kind });
                }
            }
            return Ok(match initializers.len() {
                0 => S::Empty,
                1 => S::Expr(initializers.pop().unwrap()),
                _ => S::Expr(Expr { at: v.span.start as usize, kind: E::Sequence(initializers) }),
            });
        }
        // PsychoScript 0.1.3 treats using (including await using) as a constant
        // lexical binding: no implicit await, disposer lookup or host cleanup.
        let constant = v.kind != js::VariableDeclarationKind::Let;
        if matches!(v.kind, js::VariableDeclarationKind::Using | js::VariableDeclarationKind::AwaitUsing) && v.declarations.iter().any(|d| d.init.is_none()) {
            return self.syntax(v.span, "Missing initializer in using declaration");
        }
        if v.declarations.iter().any(|d| {
            !matches!(&d.id.kind, js::BindingPatternKind::BindingIdentifier(_))
        }) {
            let mut names = BTreeSet::new();
            let mut out = Vec::new();
            for d in &v.declarations {
                let pattern = self.pattern(&d.id, depth + 1, &mut names)?;
                if d.init.is_none() && (constant || !matches!(&pattern, Pattern::Name(_))) {
                    return self.err(d.id.span(), "Const and destructuring bindings require an initializer");
                }
                let init = d.init.as_ref().map(|e| self.expr(e, depth + 1)).transpose()?;
                out.push((pattern, init));
            }
            return Ok(S::Destructure(out, constant));
        }
        let mut out = Vec::new();
        for d in &v.declarations {
            let name = self.binding(&d.id)?;
            let mut init = d.init.as_ref().map(|e| self.expr(e, depth + 1)).transpose()?;
            if let Some(Expr { at, kind: E::Function(f) }) = &mut init {
                if f.name.is_empty() {
                    Arc::make_mut(f).name = name.clone();
                    if let Some(slot) = self.computed_methods.callbacks.get_mut(at) { *slot = f.clone(); }
                }
            }
            out.push((name, constant, init));
        }
        Ok(S::Bind(out))
    }
    fn function(
        &mut self,
        f: &js::Function<'_>,
        depth: usize,
    ) -> Result<Arc<Function>, Diagnostic> {
        self.script_function(f, depth, false)
    }

    fn script_function(&mut self, f: &js::Function<'_>, depth: usize, getter: bool) -> Result<Arc<Function>, Diagnostic> {
        let fun = self.function_with_receiver(f, depth, getter, false)?;
        if !fun.generator { self.computed_methods.callbacks.insert(f.span.start as usize, fun.clone()); }
        Ok(fun)
    }

    fn protocol_property(&mut self, value: &js::Expression<'_>, depth: usize) -> Result<Expr, Diagnostic> {
        if let js::Expression::FunctionExpression(f) = value {
            if !f.generator && f.id.is_none() {
                let at = f.span.start as usize;
                let fun = self.function_with_receiver(f, depth + 1, false, true)?;
                self.computed_methods.callbacks.insert(at, fun.clone());
                return Ok(Expr { at, kind: E::Function(fun) });
            }
        }
        self.expr(value, depth)
    }

    fn function_with_receiver(&mut self, f: &js::Function<'_>, depth: usize, getter: bool, method: bool) -> Result<Arc<Function>, Diagnostic> {
        self.function_in_class(f,depth,getter,method,None)
    }

    fn function_in_class(&mut self,f:&js::Function<'_>,depth:usize,getter:bool,method:bool,class:Option<(Option<usize>,bool,usize)>)->Result<Arc<Function>,Diagnostic>{
        let body = f.body.as_ref().ok_or_else(|| {
            diagnostic(
                self.code,
                f.span.start as usize,
                "unsupported",
                "Function requires body",
            )
        })?;
        self.in_function(|lower| {
            let before = lower.argument_reads;
            lower.control.var_names = Some(BTreeSet::new());
            lower.control.getter = getter;
            lower.control.ordinary_receiver = !getter && !f.generator;
            if let Some((parent,is_static,_))=class{lower.control.class_receiver=true;lower.control.super_site=parent;lower.control.static_super=is_static;}
            let (mut params, parameter_patterns) = lower.params(&f.params, depth + 1)?;
            if getter {
                if params.len() > 1 || parameter_patterns.is_some() || f.generator || f.r#async {
                    return lower.err(f.span, "Accessors require plain parameters and a synchronous body");
                }
                params.insert(0, "this".into()); // supplied only by accessor dispatch
            }
            let mut body = if f.generator {
                if parameter_patterns.is_some() {
                    return lower.err(f.span, "Generators require plain identifier parameters");
                }
                lower.generator_list(&body.statements, depth + 2, f.r#async)?
            } else {
                lower.list(&body.statements, depth + 1)?
            };
            lower.hoist_vars(&mut body, &params, f.span.start as usize);
            if method || lower.control.receiver_used { body.insert(0, Stmt { at: class.map_or(f.span.start as usize,|(_,_,pos)|pos), kind: S::Bind(vec![("#method".into(), true, None)]) }); }
            let arguments=std::mem::replace(&mut lower.argument_reads,before)!=before;
            if arguments {arguments_iterator(&mut lower.computed_methods);}
            Ok(Arc::new(Function {
                arguments,
                name: f.id.as_ref().map(|id| id.name.to_string()).unwrap_or_default(),
                params,
                body,
                asynchronous: f.r#async,
                generator: f.generator,
                parameter_patterns,
            }))
        })
    }

    fn for_init(&mut self, init: Option<&js::ForStatementInit<'_>>, depth: usize) -> Result<Option<Box<Stmt>>, Diagnostic> {
        init.map(|init| match init {
            js::ForStatementInit::VariableDeclaration(v) => self.vars(v, depth).map(|kind| Box::new(Stmt { at: v.span.start as usize, kind })),
            _ => self.expr(init.to_expression(), depth + 1).map(|expr| Box::new(Stmt { at: expr.at, kind: S::Expr(expr) })),
        }).transpose()
    }

    fn generator_loop_body(&mut self, stmt: &js::Statement<'_>, depth: usize, asynchronous: bool) -> Result<Box<Stmt>, Diagnostic> {
        self.control.iterations += 1;
        self.control.breakable += 1;
        let body = self.generator_stmt(stmt, depth, asynchronous);
        self.control.iterations -= 1;
        self.control.breakable -= 1;
        body.map(Box::new)
    }

    fn generator_header(&mut self, expr: &js::Expression<'_>, depth: usize, asynchronous: bool, prefix: &mut Vec<Stmt>) -> Result<Expr, Diagnostic> {
        let start = prefix.len();
        let lowered = self.yielding_operand(expr, depth, prefix)?;
        if !asynchronous && (!prefix[start..].iter().all(yield_operands::call_free) || !generator_expression(&lowered, &mut |_| true)) {
            return self.err(expr.span(), "Synchronous generator headers require call-free expressions");
        }
        Ok(lowered)
    }

    // Split strict operands around yield into the generator's existing lexical
    // slots. Return/throw injected by a pull then unwinds the normal try stack;
    // neither catch nor finally needs to replay the completed left operand.
    fn yielding_operand(&mut self, e: &js::Expression<'_>, depth: usize, prefix: &mut Vec<Stmt>) -> Result<Expr, Diagnostic> {
        let at = e.span().start as usize;
        if !yield_operands::contains(e, 128) { return self.expr(e, depth); }
        match e {
            js::Expression::ParenthesizedExpression(p) => {
                self.guard(e.span(), depth)?;
                self.yielding_operand(&p.expression, depth + 1, prefix)
            }
            js::Expression::YieldExpression(y) => {
                self.guard(y.span, depth)?;
                let value = y.argument.as_ref().map(|arg| self.yielding_operand(arg, depth + 1, prefix)).transpose()?;
                let name = format!("#yield:{at}");
                let kind = if y.delegate {
                    S::YieldStarBind(name.clone(), true, value.ok_or_else(|| diagnostic(self.code, at, "syntax", "Missing yield* operand"))?)
                } else { S::YieldBind(name.clone(), true, value) };
                prefix.push(Stmt { at, kind });
                Ok(Expr { at, kind: E::Name(name) })
            }
            js::Expression::BinaryExpression(b) => {
                self.guard(b.span, depth)?;
                let mut left = self.yielding_operand(&b.left, depth + 1, prefix)?;
                if b.operator.as_str() == "in" && matches!(&left.kind, E::Literal(serde_json::Value::String(s)) if blocked(s)) { return self.err(b.span, "Prototype member access is forbidden"); }
                let split = prefix.len();
                let right = self.yielding_operand(&b.right, depth + 1, prefix)?;
                if split != prefix.len() {
                    let name = format!("#operand:{at}:{}", b.span.end);
                    prefix.insert(split, Stmt { at, kind: S::Bind(vec![(name.clone(), true, Some(left))]) });
                    left = Expr { at, kind: E::Name(name) };
                }
                Ok(Expr { at, kind: E::Binary(b.operator.as_str().into(), Box::new(left), Box::new(right)) })
            }
            _ => self.other_yield_operand(e, depth, prefix),
        }
    }

    fn generator_list(&mut self, list: &[js::Statement<'_>], depth: usize, asynchronous: bool) -> Result<Vec<Stmt>, Diagnostic> {
        let mut out = Vec::new();
        for stmt in list {
            // Emit the binding in the surrounding lexical scope, not a synthetic
            // block: later statements and closures must see the initialized value.
            if let js::Statement::VariableDeclaration(v) = stmt {
                if matches!(v.kind, js::VariableDeclarationKind::Const | js::VariableDeclarationKind::Let) && v.declarations.len() == 1 {
                    let d = &v.declarations[0];
                    if let Some(init) = d.init.as_ref().filter(|e| match e { js::Expression::YieldExpression(y) => !y.delegate && y.argument.as_ref().is_some_and(|a| yield_operands::contains(a,128)), _ => yield_operands::contains(e,128) }) {
                        if matches!(d.id.kind, js::BindingPatternKind::BindingIdentifier(_)) {
                            self.guard(v.span, depth)?;
                            let start = out.len();
                            let name = self.binding(&d.id)?;
                            let rhs = self.yielding_operand(init, depth + 1, &mut out)?;
                            out.push(Stmt { at: v.span.start as usize, kind: S::Bind(vec![(name, v.kind == js::VariableDeclarationKind::Const, Some(rhs))]) });
                            if !asynchronous && !out[start..].iter().all(yield_operands::call_free) { return self.err(v.span,"Generator initializer requires call-free operands"); }
                            continue;
                        }
                    }
                }
            }
            out.push(self.generator_stmt(stmt,depth,asynchronous)?);
        }
        Ok(out)
    }

    fn generator_stmt(&mut self, stmt: &js::Statement<'_>, depth: usize, asynchronous: bool) -> Result<Stmt, Diagnostic> {
        if let js::Statement::ReturnStatement(r) = stmt {
            if let Some(arg) = &r.argument {
                self.guard(r.span, depth)?;
                let mut prefix = Vec::new();
                let value = self.yielding_operand(arg, depth + 1, &mut prefix)?;
                let at = r.span.start as usize;
                let end = Stmt { at, kind: S::Return(Some(value)) };
                if !asynchronous && !prefix.iter().chain(std::iter::once(&end)).all(yield_operands::call_free) {
                    return self.err(r.span, "Synchronous generator returns require call-free operands");
                }
                if prefix.is_empty() { return Ok(end); }
                prefix.push(end);
                return Ok(Stmt { at, kind: S::Block(prefix) });
            }
        }
        let operand = match stmt {
            js::Statement::ExpressionStatement(s) if !matches!(&s.expression, js::Expression::YieldExpression(y) if y.delegate || !y.argument.as_ref().is_some_and(|e| yield_operands::contains(e,128))) => Some((&s.expression, false)),
            js::Statement::ThrowStatement(s) => Some((&s.argument, true)),
            _ => None,
        };
        if let Some((e, throw)) = operand.filter(|(e,_)| yield_operands::contains(e,128)) {
            self.guard(stmt.span(), depth)?;
            let mut prefix = Vec::new();
            let result = self.yielding_operand(e, depth + 1, &mut prefix)?;
            let at = stmt.span().start as usize;
            prefix.push(Stmt { at, kind: if throw { S::Throw(result) } else { S::Expr(result) } });
            if !asynchronous && !prefix.iter().all(yield_operands::call_free) { return self.err(stmt.span(), "Generator operands require call-free expressions"); }
            return Ok(Stmt { at, kind: S::Block(prefix) });
        }
        {
            // Recurse only through supported control structures. In particular,
            // arbitrary yield expressions still fail closed.
            let mut header_prefix = Vec::new();
            let kind = match stmt {
                js::Statement::BlockStatement(b) => {
                    self.guard(stmt.span(), depth)?;
                    Some(S::Block(self.generator_list(&b.body, depth + 1, asynchronous)?))
                }
                js::Statement::IfStatement(i) => {
                    self.guard(stmt.span(), depth)?;
                    let mut prefix = Vec::new();
                    let test = self.yielding_operand(&i.test, depth + 1, &mut prefix)?;
                    if !asynchronous && (!prefix.iter().all(yield_operands::call_free) || !generator_expression(&test,&mut |_|true)) { return self.err(i.span,"Generator tests require call-free operands"); }
                    let kind = S::If(test,
                        Box::new(self.generator_stmt(&i.consequent, depth + 1, asynchronous)?),
                        i.alternate.as_ref().map(|s| self.generator_stmt(s, depth + 1, asynchronous).map(Box::new)).transpose()?);
                    if prefix.is_empty() { Some(kind) } else { prefix.push(Stmt { at:i.span.start as usize, kind }); Some(S::Block(prefix)) }
                }
                js::Statement::TryStatement(t) => {
                    self.guard(stmt.span(), depth)?;
                    let body = self.generator_list(&t.block.body, depth + 2, asynchronous)?;
                    let catch = if let Some(handler) = &t.handler {
                        Some(CatchClause {
                            name: handler.param.as_ref().map(|param| self.binding(&param.pattern)).transpose()?,
                            body: self.generator_list(&handler.body.body, depth + 2, asynchronous)?,
                        })
                    } else { None };
                    let kind = if let Some(cleanup) = &t.finalizer {
                        S::TryFinally(body, catch, self.generator_list(&cleanup.body, depth + 2, asynchronous)?)
                    } else if let Some(CatchClause { name, body: handler }) = catch {
                        S::Try(body, name, handler)
                    } else {
                        return self.err(t.span, "Async generator try requires catch or finally");
                    };
                    Some(kind)
                }
                js::Statement::WhileStatement(w) => {
                    self.guard(stmt.span(), depth)?;
                    let mut prefix = Vec::new();
                    let test = self.yielding_operand(&w.test, depth + 1, &mut prefix)?;
                    if !asynchronous && (!prefix.iter().all(yield_operands::call_free) || !generator_expression(&test,&mut |_|true)) { return self.err(w.span,"Generator tests require call-free operands"); }
                    let body = self.generator_loop_body(&w.body, depth + 1, asynchronous)?;
                    if prefix.is_empty() { Some(S::While(test,body)) } else {
                        // Continue must re-enter the test with a fresh set of slots.
                        let at = w.span.start as usize;
                        prefix.push(Stmt { at, kind:S::If(test,body,Some(Box::new(Stmt { at,kind:S::Break }))) });
                        Some(S::While(Expr { at,kind:E::Literal(true.into()) },Box::new(Stmt { at,kind:S::Block(prefix) })))
                    }
                }
                js::Statement::DoWhileStatement(w) => {
                    self.guard(stmt.span(), depth)?;
                    let body = self.generator_loop_body(&w.body, depth + 1, asynchronous)?;
                    let mut check = Vec::new();
                    let test = self.generator_header(&w.test, depth + 1, asynchronous,&mut check)?;
                    if check.is_empty() { Some(S::DoWhile(test, body)) } else {
                        let at = w.span.start as usize;
                        check.push(yield_operands::stop_if_false(test));
                        let mut turn = vec![yield_operands::after_first(w.span,check,&mut header_prefix)];
                        turn.push(*body);
                        Some(S::While(Expr {at,kind:E::Literal(true.into())},Box::new(Stmt {at,kind:S::Block(turn)})))
                    }
                }
                js::Statement::ForStatement(f) => {
                    self.guard(stmt.span(), depth)?;
                    let at = f.span.start as usize;
                    let init = match f.init.as_ref() {
                        Some(js::ForStatementInit::VariableDeclaration(v)) if v.declarations.iter().any(|d|d.init.as_ref().is_some_and(|x|yield_operands::contains(x,128))) => {
                            if !matches!(v.kind,js::VariableDeclarationKind::Let|js::VariableDeclarationKind::Const) {return self.err(v.span,"A parked for declaration requires let or const");}
                            let constant = v.kind == js::VariableDeclarationKind::Const;
                            if let Some(d) = v.declarations.first().filter(|d| v.declarations.len() == 1 && matches!(d.id.kind, js::BindingPatternKind::BindingIdentifier(_))) {
                                // Preserve existing single-identifier checkpoint PCs.
                                let name = self.binding(&d.id)?;
                                let value = self.generator_header(d.init.as_ref().unwrap(),depth+1,asynchronous,&mut header_prefix)?;
                                Some(Box::new(Stmt {at,kind:S::Bind(vec![(name,constant,Some(value))])}))
                            } else {
                                let mut steps = Vec::new();
                                let mut names = BTreeSet::new();
                                for d in &v.declarations {
                                    let pattern = self.pattern(&d.id, depth + 1, &mut names)?;
                                    let value = d.init.as_ref().map(|e| self.generator_header(e, depth + 1, asynchronous, &mut steps)).transpose()?;
                                    if value.is_none() && (constant || !matches!(pattern, Pattern::Name(_))) {
                                        return self.err(d.span, "Const and destructuring bindings require an initializer");
                                    }
                                    let bind = Stmt { at: d.span.start as usize, kind: S::Destructure(vec![(pattern, value)], constant) };
                                    if !asynchronous && !generator_statement(&bind, &mut |_| true) { return self.err(d.span, "Synchronous generator bindings require call-free operands"); }
                                    steps.push(bind);
                                }
                                let shape = S::Bind(names.into_iter().map(|name| (name, constant, None)).collect());
                                Some(Box::new(Stmt { at, kind: S::GeneratorForInit(steps, Box::new(Stmt { at, kind: shape })) }))
                            }
                        }
                        Some(x) if x.as_expression().is_some_and(|e|yield_operands::contains(e,128)) => {
                            let value = self.generator_header(x.to_expression(),depth+1,asynchronous,&mut header_prefix)?;
                            Some(Box::new(Stmt {at,kind:S::Expr(value)}))
                        }
                        _ => self.for_init(f.init.as_ref(), depth)?,
                    };
                    if !asynchronous && init.as_ref().is_some_and(|stmt| !matches!(stmt.kind, S::GeneratorForInit(..)) && !generator_statement(stmt, &mut |_| true)) {
                        return self.err(f.span, "Synchronous generator for initializers require simple declarations or call-free expressions");
                    }
                    let mut check = Vec::new(); let mut advance = Vec::new();
                    let test = f.test.as_ref().map(|e| self.generator_header(e, depth + 1, asynchronous,&mut check)).transpose()?;
                    let update = f.update.as_ref().map(|e| self.generator_header(e, depth + 1, asynchronous,&mut advance)).transpose()?;
                    let body = self.generator_loop_body(&f.body, depth + 1, asynchronous)?;
                    if check.is_empty() && advance.is_empty() { Some(S::For(init,test,update,body)) } else {
                        // The ordinary For tape still allocates/clones lexical bindings
                        // before the update, including on a continue through finally.
                        let mut turn = Vec::new();
                        if let Some(v) = update {
                            advance.push(Stmt {at:v.at,kind:S::Expr(v)});
                            turn.push(yield_operands::after_first(f.span,advance,&mut header_prefix));
                        }
                        turn.append(&mut check);
                        if let Some(v) = test { turn.push(yield_operands::stop_if_false(v)); }
                        turn.push(*body);
                        Some(S::For(init,None,None,Box::new(Stmt {at,kind:S::Block(turn)})))
                    }
                }
                js::Statement::ForOfStatement(f) if !f.r#await || asynchronous => {
                    self.guard(f.span, depth)?;
                    let js::ForStatementLeft::VariableDeclaration(decl) = &f.left else {
                        return self.err(f.span, "Generator for-of requires one const/let binding");
                    };
                    let [binding] = decl.declarations.as_slice() else {
                        return self.err(f.span, "Generator for-of requires one const/let binding");
                    };
                    if !matches!(decl.kind, js::VariableDeclarationKind::Const | js::VariableDeclarationKind::Let)
                        || binding.init.is_some() {
                        return self.err(f.span, "Generator for-of requires one const/let binding without an initializer");
                    }
                    let pattern = self.pattern(&binding.id, depth + 1, &mut BTreeSet::new())?;
                    if !pattern.generator_loop_names(&mut |_| true) {
                        return self.err(binding.id.span(), "Generator loop patterns require call-free defaults and computed keys");
                    }
                    let source = self.generator_header(&f.right, depth + 1, asynchronous,&mut header_prefix)?;
                    let constant = decl.kind == js::VariableDeclarationKind::Const;
                    let body = self.generator_loop_body(&f.body, depth + 1, asynchronous)?;
                    Some(if let Pattern::Name(name) = pattern {
                        if f.r#await {
                            S::GeneratorForAwait(name, constant, source, body)
                        } else if !asynchronous && generator_features(std::slice::from_ref(body.as_ref())).1 {
                            // Keep the existing native-only instruction layout in a sync
                            // loop that can park an active yield* edge.
                            S::ForOf(name, constant, source, body)
                        } else {
                            S::GeneratorForOf(name, constant, source, body)
                        }
                    } else {
                        if !asynchronous && generator_features(std::slice::from_ref(body.as_ref())).1 {
                            return self.err(f.span, "A synchronous loop enclosing yield* requires an identifier binding");
                        }
                        S::GeneratorForPattern(pattern, constant, f.r#await, source, body)
                    })
                }
                js::Statement::ForInStatement(f) => {
                    self.guard(f.span, depth)?;
                    let js::ForStatementLeft::VariableDeclaration(decl) = &f.left else {
                        return self.err(f.span, "Generator for-in requires one const/let identifier");
                    };
                    let [binding] = decl.declarations.as_slice() else {
                        return self.err(f.span, "Generator for-in requires one const/let identifier");
                    };
                    if !matches!(decl.kind, js::VariableDeclarationKind::Const | js::VariableDeclarationKind::Let) || binding.init.is_some() {
                        return self.err(f.span, "Generator for-in requires one const/let identifier without an initializer");
                    }
                    let name = self.binding(&binding.id)?;
                    let source = self.generator_header(&f.right, depth + 1, asynchronous,&mut header_prefix)?;
                    let body = self.generator_loop_body(&f.body, depth + 1, asynchronous)?;
                    Some(S::ForIn(Pattern::Name(name), PatternMode::Declare(decl.kind == js::VariableDeclarationKind::Const), source, body))
                }
                js::Statement::BreakStatement(b) if b.label.is_none() => {
                    self.guard(stmt.span(), depth)?;
                    Some(self.jump(None, b.span, false)?)
                }
                js::Statement::ContinueStatement(c) if c.label.is_none() => {
                    self.guard(stmt.span(), depth)?;
                    Some(self.jump(None, c.span, true)?)
                }
                _ => None,
            };
            if let Some(kind) = kind {
                let at = stmt.span().start as usize;
                let end = Stmt { at, kind };
                if header_prefix.is_empty() {return Ok(end);}
                header_prefix.push(end);
                return Ok(Stmt { at,kind:S::Block(header_prefix) });
            }
        }
        if let js::Statement::VariableDeclaration(decl) = stmt {
            if matches!(decl.kind, js::VariableDeclarationKind::Let | js::VariableDeclarationKind::Const) {
                if let [binding] = decl.declarations.as_slice() {
                    if let (js::BindingPatternKind::BindingIdentifier(_), Some(js::Expression::YieldExpression(y))) =
                        (&binding.id.kind, &binding.init)
                    {
                        self.guard(stmt.span(), depth)?;
                        self.guard(y.span, depth + 1)?;
                        let name = self.binding(&binding.id)?;
                        let value = y.argument.as_ref().map(|e| self.expr(e, depth + 2)).transpose()?;
                        let constant = decl.kind == js::VariableDeclarationKind::Const;
                        let kind = if y.delegate {
                            let Some(value) = value else {
                                return self.err(y.span, "Generator delegation (yield*) requires an operand");
                            };
                            S::YieldStarBind(name, constant, value)
                        } else {
                            S::YieldBind(name, constant, value)
                        };
                        let lowered = Stmt { at: stmt.span().start as usize, kind };
                        if asynchronous || generator_statement(&lowered, &mut |_| true) {
                            return Ok(lowered);
                        }
                        return self.err(y.span, "Generator yield operands must use call-free expressions");
                    }
                }
            }
        }
        if let js::Statement::ExpressionStatement(statement) = stmt {
            if let js::Expression::YieldExpression(yield_expr) = &statement.expression {
                self.guard(stmt.span(), depth)?;
                self.guard(yield_expr.span, depth + 1)?;
                let value = yield_expr.argument.as_ref().map(|e| self.expr(e, depth + 2)).transpose()?;
                let kind = if yield_expr.delegate {
                    let Some(value) = value else {
                        return self.err(yield_expr.span, "Generator delegation (yield*) requires an operand");
                    };
                    S::YieldStar(value)
                } else {
                    S::Yield(value)
                };
                let lowered = Stmt { at: stmt.span().start as usize, kind };
                if asynchronous || generator_statement(&lowered, &mut |_| true) {
                    return Ok(lowered);
                }
                return self.err(stmt.span(), "Generator yield operands must use call-free expressions");
            }
        }
        let lowered = self.stmt(stmt, depth)?;
        if asynchronous {
            if !async_generator_statement(&lowered) {
                return self.err(stmt.span(), "Unsupported async generator statement (control flow is limited to blocks, if/else, and while)");
            }
        } else if !generator_statement(&lowered, &mut |_| true) {
            return self.err(stmt.span(), "Unsupported synchronous generator statement or non-call-free operand");
        }
        Ok(lowered)
    }
    fn stmt(&mut self, s: &js::Statement<'_>, depth: usize) -> Result<Stmt, Diagnostic> {
        self.guard(s.span(), depth)?;
        if matches!(s, js::Statement::LabeledStatement(_)) {
            return self.labeled(s, depth);
        }
        let iteration = is_iteration(s) as usize;
        let breakable = (iteration != 0 || matches!(s, js::Statement::SwitchStatement(_))) as usize;
        self.control.iterations += iteration;
        self.control.breakable += breakable;
        let result = self.stmt_inner(s, depth);
        self.control.iterations -= iteration;
        self.control.breakable -= breakable;
        result
    }

    fn labeled(&mut self, mut body: &js::Statement<'_>, mut depth: usize) -> Result<Stmt, Diagnostic> {
        let start = self.control.labels.len();
        // Collect only consecutive labels; a block or branch breaks the chain
        // even if it contains a loop.
        while let js::Statement::LabeledStatement(label) = body {
            if self.control.labels.len() > start {
                self.guard(label.span, depth)?;
            }
            if self.control.labels.iter().any(|active| active.name == label.label.name.as_str()) {
                return self.syntax(label.label.span, "Duplicate active label");
            }
            self.control.labels.push(Label {
                name: label.label.name.to_string(),
                at: label.span.start as usize,
                iteration: None,
            });
            body = &label.body;
            depth += 1;
        }
        if matches!(body, js::Statement::FunctionDeclaration(_) | js::Statement::VariableDeclaration(_)) {
            return self.syntax(body.span(), "A label cannot directly enclose a declaration");
        }
        if is_iteration(body) {
            for label in &mut self.control.labels[start..] {
                label.iteration = Some(body.span().start as usize);
            }
        }
        let result = self.stmt(body, depth);
        let labels = self.control.labels.drain(start..).rev();
        Ok(labels.fold(result?, |body, label| Stmt {
            at: label.at,
            kind: S::Label(Box::new(body)),
        }))
    }

    fn jump(&self, label: Option<&js::LabelIdentifier<'_>>, span: Span, continuing: bool) -> Result<S, Diagnostic> {
        if let Some(label) = label {
            let Some(target) = self.control.labels.iter().rev().find(|active| active.name == label.name.as_str()) else {
                return self.syntax(label.span, "Unknown label in this function or script");
            };
            if continuing {
                return match target.iteration {
                    Some(at) => Ok(S::ContinueTo(at)),
                    None => self.syntax(label.span, "continue requires an iteration label"),
                };
            }
            return Ok(S::BreakTo(target.at));
        }
        if continuing {
            if self.control.iterations == 0 {
                return self.syntax(span, "continue outside a loop");
            }
            Ok(S::Continue)
        } else {
            if self.control.breakable == 0 {
                return self.syntax(span, "break outside a loop or switch");
            }
            Ok(S::Break)
        }
    }

    fn stmt_inner(&mut self, s: &js::Statement<'_>, depth: usize) -> Result<Stmt, Diagnostic> {
        let kind = match s {
            js::Statement::EmptyStatement(_) => S::Empty,
            js::Statement::ExpressionStatement(e) => S::Expr(self.expr(&e.expression, depth + 1)?),
            js::Statement::VariableDeclaration(v) => self.vars(v, depth)?,
            js::Statement::BlockStatement(b) => S::Block(self.list(&b.body, depth)?),
            js::Statement::IfStatement(i) => S::If(self.expr(&i.test, depth+1)?, Box::new(self.stmt(&i.consequent, depth+1)?), i.alternate.as_ref().map(|s| self.stmt(s, depth+1).map(Box::new)).transpose()?),
            js::Statement::WhileStatement(w) => S::While(self.expr(&w.test, depth+1)?, Box::new(self.stmt(&w.body, depth+1)?)),
            js::Statement::DoWhileStatement(w) => {
                let body = self.stmt(&w.body, depth + 1)?;
                S::DoWhile(self.expr(&w.test, depth + 1)?, Box::new(body))
            }
            js::Statement::SwitchStatement(switch) => {
                let discriminant = self.expr(&switch.discriminant, depth + 1)?;
                let mut cases = Vec::new();
                let mut has_default = false;
                for case in &switch.cases {
                    self.guard(case.span, depth + 1)?;
                    if case.consequent.iter().any(|s| matches!(s, js::Statement::VariableDeclaration(v) if matches!(v.kind, js::VariableDeclarationKind::Using | js::VariableDeclarationKind::AwaitUsing))) {
                        return self.syntax(case.span, "using in a switch case requires a block");
                    }
                    if case.test.is_none() && std::mem::replace(&mut has_default, true) {
                        return Err(diagnostic(self.code, case.span.start as usize, "syntax", "Duplicate switch default"));
                    }
                    cases.push(SwitchCase {
                        at: case.span.start as usize,
                        test: case.test.as_ref().map(|test| self.expr(test, depth + 2)).transpose()?,
                        body: self.list(&case.consequent, depth + 1)?,
                    });
                }
                S::Switch(discriminant, cases)
            }
            js::Statement::ForStatement(f) => {
                let init = self.for_init(f.init.as_ref(), depth)?;
                S::For(init, f.test.as_ref().map(|e| self.expr(e, depth+1)).transpose()?, f.update.as_ref().map(|e| self.expr(e, depth+1)).transpose()?, Box::new(self.stmt(&f.body, depth+1)?))
            }
            js::Statement::ForOfStatement(f) => {
                if let js::ForStatementLeft::VariableDeclaration(v) = &f.left {
                    if v.kind == js::VariableDeclarationKind::Var && v.declarations.len() == 1 && v.declarations[0].init.is_none() {
                        let mut names = BTreeSet::new();
                        let pattern = self.pattern(&v.declarations[0].id, depth + 1, &mut names)?;
                        let Some(vars) = &mut self.control.var_names else { return self.err(v.span, "var unavailable in this activation"); };
                        vars.extend(names);
                        let source = self.expr(&f.right, depth + 1)?;
                        let body = Box::new(self.stmt(&f.body, depth + 1)?);
                        let kind = if f.r#await { S::ForAwaitOf(pattern, PatternMode::Assign, source, body) } else { S::ForOfAssign(pattern, source, body) };
                        return Ok(Stmt { at: f.span.start as usize, kind });
                    }
                    if v.declarations.len() != 1 || !matches!(v.kind, js::VariableDeclarationKind::Const | js::VariableDeclarationKind::Let) { return self.err(f.span, "for-of requires one const/let binding"); }
                    let declaration = &v.declarations[0];
                    if declaration.init.is_some() { return self.err(f.span, "for-of bindings cannot have an initializer"); }
                    let constant = v.kind == js::VariableDeclarationKind::Const;
                    let binding = &declaration.id;
                    match &binding.kind {
                        js::BindingPatternKind::BindingIdentifier(_) => {
                            let name = self.binding(binding)?;
                            let source = self.expr(&f.right, depth + 1)?;
                            let body = Box::new(self.stmt(&f.body, depth + 1)?);
                            if f.r#await {
                                S::ForAwaitOf(Pattern::Name(name), PatternMode::Declare(constant), source, body)
                            } else {
                                S::ForOf(name, constant, source, body)
                            }
                        }
                        js::BindingPatternKind::ArrayPattern(_) | js::BindingPatternKind::ObjectPattern(_) => {
                            let pattern = self.pattern(binding, depth + 1, &mut BTreeSet::new())?;
                            let source = self.expr(&f.right, depth + 1)?;
                            let body = Box::new(self.stmt(&f.body, depth + 1)?);
                            if f.r#await {
                                S::ForAwaitOf(pattern, PatternMode::Declare(constant), source, body)
                            } else {
                                S::ForOfPattern(pattern, constant, source, body)
                            }
                        }
                        _ => return self.err(f.span, "for-of requires an identifier, array or object binding"),
                    }
                } else {
                    let pattern = self.assignment_pattern(f.left.to_assignment_target(), depth + 1)?;
                    let source = self.expr(&f.right, depth + 1)?;
                    let body = Box::new(self.stmt(&f.body, depth + 1)?);
                    if f.r#await {
                        S::ForAwaitOf(pattern, PatternMode::Assign, source, body)
                    } else {
                        S::ForOfAssign(pattern, source, body)
                    }
                }
            }
            js::Statement::ForInStatement(f) => {
                let (pattern, mode) = if let js::ForStatementLeft::VariableDeclaration(v) = &f.left {
                    if v.declarations.len() != 1 || !matches!(v.kind, js::VariableDeclarationKind::Const | js::VariableDeclarationKind::Let | js::VariableDeclarationKind::Var) {
                        return self.err(f.span, "for-in requires one const/let identifier binding");
                    }
                    let declaration = &v.declarations[0];
                    if declaration.init.is_some() {
                        return self.err(f.span, "for-in bindings cannot have an initializer");
                    }
                    let name = self.binding(&declaration.id)?;
                    let mode = if v.kind == js::VariableDeclarationKind::Var {
                        let Some(vars) = &mut self.control.var_names else { return self.err(v.span, "var unavailable in this activation"); };
                        vars.insert(name.clone()); PatternMode::Assign
                    } else { PatternMode::Declare(v.kind == js::VariableDeclarationKind::Const) };
                    (Pattern::Name(name), mode)
                } else {
                    let target = f.left.to_assignment_target();
                    if !matches!(target, js::AssignmentTarget::AssignmentTargetIdentifier(_)
                        | js::AssignmentTarget::StaticMemberExpression(_) | js::AssignmentTarget::ComputedMemberExpression(_)) {
                        return self.err(f.span, "for-in assignment requires an identifier or member target");
                    }
                    (self.assignment_pattern(target, depth + 1)?, PatternMode::Assign)
                };
                S::ForIn(pattern, mode, self.expr(&f.right, depth + 1)?, Box::new(self.stmt(&f.body, depth + 1)?))
            }
            js::Statement::ReturnStatement(r) => S::Return(r.argument.as_ref().map(|e| self.expr(e, depth+1)).transpose()?),
            js::Statement::BreakStatement(b) => self.jump(b.label.as_ref(), b.span, false)?,
            js::Statement::ContinueStatement(c) => self.jump(c.label.as_ref(), c.span, true)?,
            js::Statement::ThrowStatement(t) => S::Throw(self.expr(&t.argument, depth+1)?),
            js::Statement::TryStatement(t) => {
                let body = self.list(&t.block.body, depth + 1)?;
                let catch = if let Some(h) = &t.handler {
                    if let Some(p) = h.param.as_ref().filter(|p| matches!(
                        &p.pattern.kind, js::BindingPatternKind::ObjectPattern(_) | js::BindingPatternKind::ArrayPattern(_)
                    )) {
                        let pattern = self.pattern(&p.pattern, depth + 1, &mut BTreeSet::new())?;
                        let handler = self.list(&h.body.body, depth + 1)?;
                        let cleanup = t.finalizer.as_ref().map(|f| self.list(&f.body, depth + 1)).transpose()?;
                        return Ok(Stmt {
                            at: t.span.start as usize,
                            kind: S::TryPattern(body, pattern, handler, cleanup),
                        });
                    }
                    Some(CatchClause {
                        name: h.param.as_ref().map(|p| self.binding(&p.pattern)).transpose()?,
                        body: self.list(&h.body.body, depth + 1)?,
                    })
                } else {
                    None
                };
                if let Some(finalizer) = &t.finalizer {
                    S::TryFinally(body, catch, self.list(&finalizer.body, depth + 1)?)
                } else if let Some(CatchClause { name, body: handler }) = catch {
                    S::Try(body, name, handler)
                } else {
                    return self.err(t.span, "try requires catch or finally");
                }
            }
            js::Statement::ClassDeclaration(c) => self.class_declaration(c, depth + 1)?,
            js::Statement::FunctionDeclaration(f) => {
                let Some(id) = &f.id else { return self.err(f.span, "Function declaration requires name"); };
                if reserved(&id.name) || blocked(&id.name) { return self.err(f.span, "Reserved binding"); }
                S::Bind(vec![(id.name.to_string(), true, Some(Expr { at: f.span.start as usize, kind: E::Function(self.function(f, depth+1)?) }))])
            }
            _ => return self.err(s.span(), "Unsupported statement"),
        };
        Ok(Stmt {
            at: s.span().start as usize,
            kind,
        })
    }
    fn target(
        &mut self,
        t: &js::AssignmentTarget<'_>,
        depth: usize,
    ) -> Result<Expr, Diagnostic> {
        self.lower_target(t, depth, false)
    }

    fn lower_target(&mut self, t: &js::AssignmentTarget<'_>, depth: usize, effectful_keys: bool) -> Result<Expr, Diagnostic> {
        let kind = match t {
            js::AssignmentTarget::AssignmentTargetIdentifier(i) if !reserved(&i.name) => {
                E::Name(i.name.to_string())
            }
            js::AssignmentTarget::StaticMemberExpression(m) if !m.optional => E::Member(
                Box::new(self.expr(&m.object, depth + 1)?),
                Box::new(Expr {
                    at: m.span.start as usize,
                    kind: E::Literal(m.property.name.to_string().into()),
                }),
            ),
            js::AssignmentTarget::ComputedMemberExpression(m) if !m.optional => E::Member(
                Box::new(self.expr(&m.object, depth + 1)?),
                Box::new(self.expr(&m.expression, depth + 1)?),
            ),
            _ => {
                return self.err(
                    t.span(),
                    "Unsupported assignment target or reserved global assignment",
                )
            }
        };
        let expr = Expr {
            at: t.span().start as usize,
            kind,
        };
        if !valid_target(&expr, effectful_keys) {
            if effectful_keys {
                return self.err(t.span(), "Destructuring member targets require a local-rooted path without optional chaining or prototype members");
            }
            return self.err(t.span(), "Assignments require a local-rooted path with literal/identifier keys; global/prototype mutation and effectful targets are unsupported");
        }
        Ok(expr)
    }
    fn static_member(
        &mut self, m: &js::StaticMemberExpression<'_>, depth: usize,
    ) -> Result<E, Diagnostic> {
        if matches!(m.object,js::Expression::Super(_)){return self.super_property(m.span,Expr{at:m.span.start as usize,kind:E::Literal(m.property.name.to_string().into())},None,false);}
        if blocked(&m.property.name) {
            return self.err(m.span, "Prototype member access is forbidden");
        }
        let base = Box::new(self.expr(&m.object, depth + 1)?);
        let key = Box::new(Expr {
            at: m.span.start as usize,
            kind: E::Literal(m.property.name.to_string().into()),
        });
        Ok(if m.optional || base.kind.is_chain_step() {
            E::ChainMember(base, key, m.optional)
        } else {
            E::Member(base, key)
        })
    }

    fn computed_member(
        &mut self, m: &js::ComputedMemberExpression<'_>, depth: usize,
    ) -> Result<E, Diagnostic> {
        if matches!(m.object,js::Expression::Super(_)){let key=self.expr(&m.expression,depth+1)?;return self.super_property(m.span,key,None,false);}
        let key = Box::new(self.expr(&m.expression, depth + 1)?);
        if matches!(&key.kind, E::Literal(serde_json::Value::String(s)) if blocked(s)) {
            return self.err(m.span, "Prototype member access is forbidden");
        }
        let base = Box::new(self.expr(&m.object, depth + 1)?);
        Ok(if m.optional || base.kind.is_chain_step() {
            E::ChainMember(base, key, m.optional)
        } else {
            E::Member(base, key)
        })
    }

    fn spread_arguments(&mut self, arguments: &[js::Argument<'_>], depth: usize) -> Result<Vec<(bool, Expr)>, Diagnostic> {
        arguments.iter().map(|arg| {
            let (spread, operand) = match arg {
                js::Argument::SpreadElement(s) => (true, &s.argument),
                _ => (false, arg.to_expression()),
            };
            Ok((spread, iterable_operand(spread, self.expr(operand, depth + 1)?)))
        }).collect()
    }

    fn call(
        &mut self, c: &js::CallExpression<'_>, depth: usize,
    ) -> Result<E, Diagnostic> {
        if self.control.derived_cell && matches!(c.callee,js::Expression::Super(_)) {
            let target=Box::new(Expr{at:c.span.start as usize,kind:E::Name("#super".into())});
            return if c.arguments.iter().any(|a|matches!(a,js::Argument::SpreadElement(_))) {Ok(E::SpreadCall(target,self.spread_arguments(&c.arguments,depth)?,None))} else {Ok(E::Call(target,self.plain_class_args(c,depth)?))};
        }
        if let js::Expression::StaticMemberExpression(m) = &c.callee {
            if matches!(m.object, js::Expression::Super(_)) { return self.super_method(c, m, depth); }
        }
        if let js::Expression::ComputedMemberExpression(m)=&c.callee {if matches!(m.object,js::Expression::Super(_)){let key=self.expr(&m.expression,depth+1)?;let target=self.super_property(m.span,key,None,true)?;return self.super_call(c,target,depth);}}
        if c.arguments.iter().any(|arg| matches!(arg, js::Argument::SpreadElement(_))) {
            let args = self.spread_arguments(&c.arguments, depth)?;
            let callee = Box::new(self.expr(&c.callee, depth + 1)?);
            let optional = (c.optional || callee.kind.is_chain_step()).then_some(c.optional);
            return Ok(E::SpreadCall(callee, args, optional));
        }
        let mut args = Vec::new();
        for arg in &c.arguments {
            args.push(self.expr(arg.to_expression(), depth + 1)?);
        }
        let callee = Box::new(self.expr(&c.callee, depth + 1)?);
        Ok(if c.optional || callee.kind.is_chain_step() {
            E::ChainCall(callee, args, c.optional)
        } else {
            E::Call(callee, args)
        })
    }

    fn chain(&mut self, element: &js::ChainElement<'_>, depth: usize) -> Result<Expr, Diagnostic> {
        let span = element.span();
        self.guard(span, depth)?;
        let kind = match element {
            js::ChainElement::StaticMemberExpression(m) => self.static_member(m, depth)?,
            js::ChainElement::ComputedMemberExpression(m) => self.computed_member(m, depth)?,
            js::ChainElement::CallExpression(c) => self.call(c, depth)?,
            _ => return self.err(span, "Unsupported optional chain element"),
        };
        Ok(Expr { at: span.start as usize, kind })
    }

    fn tag_site(&mut self, tagged: &js::TaggedTemplateExpression<'_>, depth: usize) -> Result<(bool,Expr),Diagnostic> {
        let direct_raw = matches!(&tagged.tag, js::Expression::StaticMemberExpression(m) if !m.optional && m.property.name.as_str() == "raw" && matches!(&m.object, js::Expression::Identifier(id) if id.name.as_str() == "String"));
        let at = tagged.quasi.span.start as usize;
        self.guard(tagged.quasi.span, depth + 1)?;
        self.guard(tagged.quasi.span, depth + 2)?;
        let mut segments = Vec::new();
        let mut site = Vec::new();
        for quasi in &tagged.quasi.quasis {
            self.guard(quasi.span, depth + 3)?;
            let raw = quasi.value.raw.replace("\r\n", "\n").replace('\r', "\n");
            if direct_raw { segments.push(Expr {at:quasi.span.start as usize,kind:E::Literal(raw.into())}); }
            else {
                if quasi.lone_surrogates { return self.err(quasi.span, "Lone surrogates in template literals are unsupported"); }
                site.push((quasi.value.cooked.as_ref().map(ToString::to_string),raw));
            }
        }
        let kind = if direct_raw { E::Object(vec![("raw".into(), Expr { at, kind: E::Array(segments) })]) } else {
            self.computed_methods.template_sites.insert(at);
            E::TemplateSite(site)
        };
        Ok((direct_raw,Expr {at,kind}))
    }

    fn expr(&mut self, e: &js::Expression<'_>, depth: usize) -> Result<Expr, Diagnostic> {
        self.guard(e.span(), depth)?;
        let kind = match e {
            js::Expression::NullLiteral(_) => E::Literal(serde_json::Value::Null),
            js::Expression::BooleanLiteral(b) => E::Literal(b.value.into()),
            js::Expression::NumericLiteral(n) => { if !n.value.is_finite() || (n.value.fract() == 0.0 && n.value.abs() > 9_007_199_254_740_991.0) { return self.err(n.span, "Nonfinite or unsafe integer literal; use strings for large IDs"); } E::Literal(serde_json::json!(n.value)) }
            js::Expression::BigIntLiteral(n) => E::BigInt(crate::runtime::bigint::Big::literal(n.value.as_str())
                .ok_or_else(|| diagnostic(self.code, n.span.start as usize, "limit", "BigInt literal exceeds the size limit"))?),
            js::Expression::StringLiteral(s) => E::Literal(s.value.to_string().into()),
            js::Expression::RegExpLiteral(r) => {
                let pattern = r.regex.pattern.text.as_str();
                let flags = &self.code[r.span.start as usize + pattern.len() + 2..r.span.end as usize];
                E::RegExp(pattern.to_owned(), flags.to_owned())
            }
            js::Expression::TemplateLiteral(template) => {
                let mut quasis = Vec::with_capacity(template.quasis.len());
                for quasi in &template.quasis {
                    if quasi.lone_surrogates {
                        return self.err(quasi.span, "Lone surrogates in template literals are unsupported");
                    }
                    let Some(cooked) = &quasi.value.cooked else {
                        return self.err(quasi.span, "Invalid template escape sequence");
                    };
                    quasis.push(cooked.to_string());
                }
                let substitutions = template.expressions.iter()
                    .map(|expr| self.expr(expr, depth + 1))
                    .collect::<Result<_, _>>()?;
                E::Template { quasis, substitutions }
            }
            js::Expression::TaggedTemplateExpression(tagged) => {
                let tag = self.expr(&tagged.tag, depth + 1)?;
                let mut args = vec![self.tag_site(tagged,depth)?.1];
                for expr in &tagged.quasi.expressions {
                    args.push(self.expr(expr, depth + 1)?);
                }
                E::Call(Box::new(tag), args)
            }
            js::Expression::Identifier(i) => {
                if i.name.as_str() == "arguments" { self.argument_reads += 1; }
                E::Name(i.name.to_string())
            },
            js::Expression::ThisExpression(_) if self.control.derived_cell => E::Name("#derived-this".into()),
            js::Expression::ThisExpression(_) if self.control.class_receiver => E::Name("#receiver".into()),
            js::Expression::ThisExpression(_) if self.control.ordinary_receiver => { self.control.receiver_used = true; E::Name("#receiver".into()) }
            js::Expression::ThisExpression(_) if self.control.getter => E::Name("this".into()),
            js::Expression::ParenthesizedExpression(p) => return self.expr(&p.expression, depth+1),
            js::Expression::ArrayExpression(a) => {
                let mut values = Vec::new();
                for item in &a.elements {
                    let (spread, operand) = match item {
                        js::ArrayExpressionElement::SpreadElement(s) => (true, &s.argument),
                        js::ArrayExpressionElement::Elision(elision) => {
                            values.push((false, Expr { at: elision.span.start as usize, kind: E::Elision }));
                            continue;
                        }
                        _ => (false, item.to_expression()),
                    };
                    values.push((spread, iterable_operand(spread, self.expr(operand, depth + 1)?)));
                }
                if values.iter().any(|(spread, e)| *spread || matches!(e.kind, E::Elision)) {
                    E::SpreadArray(values)
                } else {
                    E::Array(values.into_iter().map(|(_, value)| value).collect())
                }
            }
            js::Expression::ObjectExpression(o) => {
                let mut out = Vec::new();
                let mut getters = false;
                let mut computed = false;
                let mut spread = false;
                for item in &o.properties {
                    let p = match item {
                        js::ObjectPropertyKind::ObjectProperty(p) => p,
                        js::ObjectPropertyKind::SpreadProperty(s) => {
                            spread = true;
                            out.push(ObjectOperand::Spread(self.expr(&s.argument, depth + 1)?));
                            continue;
                        }
                    };
                    if p.computed {
                        let Some(key) = p.key.as_expression() else {
                            return self.err(p.span, "Unsupported computed object key");
                        };
                        computed = true;
                        out.push(ObjectOperand::Key(self.expr(key, depth + 1)?));
                        if p.kind != js::PropertyKind::Init {
                            getters = true;
                            let js::Expression::FunctionExpression(f) = &p.value else { return self.err(p.span, "Expected accessor function"); };
                            let fun = self.script_function(f, depth + 2, true)?;
                            if fun.params.len() != 1 + usize::from(p.kind == js::PropertyKind::Set) { return self.err(f.span, "Invalid accessor arity"); }
                            self.computed_methods.dynamic_accessors.push(fun.clone());
                            out.push(ObjectOperand::Value(Expr { at: f.span.start as usize, kind: E::Function(fun) }));
                            continue;
                        }
                        let value = self.protocol_property(&p.value, depth + 1)?;
                        if let E::Function(f) = &value.kind {
                            if !f.asynchronous && !f.generator { self.computed_methods.slots.insert(value.at, f.clone()); }
                        }
                        out.push(ObjectOperand::Value(value));
                    } else {
                        let key = match &p.key {
                            js::PropertyKey::StaticIdentifier(i) => i.name.to_string(),
                            js::PropertyKey::StringLiteral(s) => s.value.to_string(),
                            js::PropertyKey::NumericLiteral(n) => n.value.to_string(),
                            _ => return self.err(p.span, "Unsupported object key"),
                        };
                        if blocked(&key) { return self.err(p.span, "Prototype keys are forbidden"); }
                        let value = if p.kind != js::PropertyKind::Init {
                            getters = true;
                            let js::Expression::FunctionExpression(f) = &p.value else { return self.err(p.span, "Invalid getter"); };
                            let function = self.script_function(f, depth + 2, true)?;
                            if function.params.len() != 1 + usize::from(p.kind == js::PropertyKind::Set) { return self.err(f.span, "Invalid accessor arity"); }
                            self.getters.push((key.clone(), function.clone()));
                            Expr { at: f.span.start as usize, kind: E::Function(function) }
                        } else if matches!(key.as_str(), "next" | "return" | "throw") { self.protocol_property(&p.value, depth + 1)? }
                        else { self.expr(&p.value, depth + 1)? };
                        out.push(ObjectOperand::Static(key, value));
                    }
                }
                if (computed || spread) && getters {
                    let mut entries = Vec::new();
                    for item in out {
                        match item {
                            ObjectOperand::Static(key, value) => {
                                entries.push(Expr { at: value.at, kind: E::Literal(key.into()) });
                                entries.push(value);
                            }
                            ObjectOperand::Key(key) => entries.push(Expr { at: key.at, kind: E::Unary("#accessor-key".into(), Box::new(key)) }),
                            ObjectOperand::Value(value) => entries.push(value),
                            ObjectOperand::Spread(source) => {
                                entries.push(Expr { at: source.at, kind: E::Literal(serde_json::Value::Null) });
                                entries.push(snapshot_spread(source));
                            }
                        }
                    }
                    E::KeyedGetterObject(entries)
                } else if computed {
                    E::ComputedObject(out)
                } else if spread {
                    E::SpreadObject(out.into_iter().map(|item| match item {
                        ObjectOperand::Static(key, value) => (Some(key), value),
                        ObjectOperand::Spread(value) => (None, value),
                        _ => unreachable!("no computed operands"),
                    }).collect())
                } else {
                    let fields = out.into_iter().map(|item| match item {
                        ObjectOperand::Static(key, value) => (key, value),
                        _ => unreachable!("only static operands"),
                    }).collect();
                    if getters { E::GetterObject(fields) } else { E::Object(fields) }
                }
            }
            js::Expression::ChainExpression(c) => E::Chain(Box::new(self.chain(&c.expression, depth + 1)?)),
            js::Expression::StaticMemberExpression(m) => self.static_member(m, depth)?,
            js::Expression::ComputedMemberExpression(m) => self.computed_member(m, depth)?,
            js::Expression::ImportExpression(i) => {
                if i.options.is_some() || i.phase.is_some() { return self.err(i.span, "Dynamic import options are not supported"); }
                E::Call(Box::new(Expr { at: i.span.start as usize, kind: E::Name("#dynamicImport".into()) }), vec![self.expr(&i.source, depth + 1)?])
            }
            js::Expression::CallExpression(c) => self.call(c, depth)?,
            js::Expression::NewExpression(c) => {
                let callee = Box::new(self.expr(&c.callee, depth + 1)?);
                let factory = match &callee.kind {
                    E::Name(name) if self.class_names.contains(name) => Some(classes::construction_target(c.span.start as usize, name)),
                    _ => None,
                };
                if c.arguments.iter().any(|arg| matches!(arg, js::Argument::SpreadElement(_))) {
                    let args = self.spread_arguments(&c.arguments, depth)?;
                    match factory { Some(f) => E::SpreadCall(f, args, None), None => E::SpreadConstruct(callee, args) }
                } else {
                    let mut args = Vec::new();
                    for arg in &c.arguments { args.push(self.expr(arg.to_expression(), depth + 1)?); }
                    match factory { Some(f) => E::Call(f, args), None => E::Construct(callee, args) }
                }
            }
            js::Expression::AwaitExpression(a) => E::Await(Box::new(self.expr(&a.argument, depth+1)?)),
            js::Expression::ClassExpression(c) => self.class_expression(c,depth+1)?,
            js::Expression::UnaryExpression(u) => {
                let op = u.operator.as_str();
                let operand = self.expr(&u.argument, depth + 1)?;
                if op == "delete" {
                    if matches!(&operand.kind, E::Member(..)) && valid_target(&operand, true) {
                        let E::Member(base, key) = operand.kind else { unreachable!() };
                        E::Delete(base, key)
                    } else {
                        return self.err(u.span, "Delete requires a local-rooted member without optional chaining or prototype members");
                    }
                } else {
                    if !matches!(op, "!" | "+" | "-" | "~" | "typeof" | "void") {
                        return self.err(u.span, "Unsupported unary operator");
                    }
                    match (op, operand) {
                        ("typeof", Expr { kind: E::Name(name), .. }) => E::TypeofName(name),
                        (_, operand) => E::Unary(op.into(), Box::new(operand)),
                    }
                }
            }
            js::Expression::BinaryExpression(b) => {
                let op = b.operator.as_str();
                if !matches!(op, "+" | "-" | "*" | "/" | "%" | "**" | "==" | "!=" | "===" | "!==" | "<" | "<=" | ">" | ">=" | "&" | "|" | "^" | "<<" | ">>" | ">>>" | "in" | "instanceof") {
                    return self.err(b.span, "Unsupported binary operator");
                }
                let left = self.expr(&b.left, depth + 1)?;
                if op == "in" && matches!(&left.kind, E::Literal(serde_json::Value::String(key)) if blocked(key)) {
                    return self.err(b.span, "Prototype member access is forbidden");
                }
                E::Binary(op.into(), Box::new(left), Box::new(self.expr(&b.right, depth + 1)?))
            }
            js::Expression::LogicalExpression(b) => E::Binary(b.operator.as_str().into(), Box::new(self.expr(&b.left, depth+1)?), Box::new(self.expr(&b.right, depth+1)?)),
            js::Expression::ConditionalExpression(c) => E::Conditional(Box::new(self.expr(&c.test, depth+1)?), Box::new(self.expr(&c.consequent, depth+1)?), Box::new(self.expr(&c.alternate, depth+1)?)),
            js::Expression::SequenceExpression(sequence) => E::Sequence(sequence.expressions.iter().map(|expr| self.expr(expr, depth + 1)).collect::<Result<_, _>>()?),
            js::Expression::AssignmentExpression(a) => {
                let super_key=match &a.left{
                    js::AssignmentTarget::StaticMemberExpression(m) if matches!(m.object,js::Expression::Super(_))=>Some(Expr{at:m.span.start as usize,kind:E::Literal(m.property.name.to_string().into())}),
                    js::AssignmentTarget::ComputedMemberExpression(m) if matches!(m.object,js::Expression::Super(_))=>Some(self.expr(&m.expression,depth+1)?),_=>None};
                if let Some(k)=super_key {if a.operator.as_str()!="="{return self.err(a.span,"Compound super assignment is unsupported");}let rhs=self.expr(&a.right,depth+1)?;return Ok(Expr{at:a.span.start as usize,kind:self.super_property(a.span,k,Some(rhs),false)?});}
                let op = a.operator.as_str();
                if matches!(&a.left, js::AssignmentTarget::ArrayAssignmentTarget(_) | js::AssignmentTarget::ObjectAssignmentTarget(_)) {
                    if op != "=" { return self.err(a.span, "Destructuring assignment requires ="); }
                    E::DestructureAssign(Box::new(self.assignment_pattern(&a.left, depth + 1)?), Box::new(self.expr(&a.right, depth + 1)?))
                } else {
                    if !matches!(op, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "**=" | "&=" | "|=" | "^=" | "<<=" | ">>=" | ">>>=" | "&&=" | "||=" | "??=") { return self.err(a.span, "Unsupported assignment operator"); }
                    E::Assign(Box::new(self.target(&a.left, depth + 1)?), op.into(), Box::new(self.expr(&a.right, depth + 1)?))
                }
            }
            js::Expression::UpdateExpression(u) => {
                let target = Expr {
                    at: u.argument.span().start as usize,
                    kind: match &u.argument {
                        js::SimpleAssignmentTarget::AssignmentTargetIdentifier(i) => E::Name(i.name.to_string()),
                        js::SimpleAssignmentTarget::StaticMemberExpression(m) => self.static_member(m, depth + 1)?,
                        js::SimpleAssignmentTarget::ComputedMemberExpression(m) => self.computed_member(m, depth + 1)?,
                        _ => return self.err(u.span, "Unsupported update target"),
                    },
                };
                if !valid_target(&target, true) {
                    return self.err(u.span, "Updates require a local-rooted target without optional chaining or prototype members");
                }
                E::Update(Box::new(target), u.operator.as_str() == "++", u.prefix)
            }
            js::Expression::ArrowFunctionExpression(f) => {
                let receiver = self.control.class_receiver;
                let ordinary = self.control.ordinary_receiver;
                let mut used = false;
                let cell = self.control.derived_cell;
                let super_site = self.control.super_site;
                let static_super=self.control.static_super;
                let arrow = self.in_function(|lower| {
                lower.control.var_names = Some(BTreeSet::new());
                lower.control.super_site = super_site;
                lower.control.static_super=static_super;
                lower.control.class_receiver = receiver;
                lower.control.ordinary_receiver = ordinary;
                lower.control.derived_cell = cell;
                let mut body = lower.list(&f.body.statements, depth+1)?;
                if f.expression { if let Some(Stmt { kind: S::Expr(e), at }) = body.pop() { body.push(Stmt { at, kind: S::Return(Some(e)) }); } else { return lower.err(f.span, "Invalid expression arrow"); } }
                let (params, parameter_patterns) = lower.params(&f.params, depth + 1)?;
                lower.hoist_vars(&mut body, &params, f.span.start as usize);
                used = lower.control.receiver_used;
                Ok(E::Function(Arc::new(Function { arguments: false, name: String::new(), params, body, asynchronous: f.r#async, generator: false, parameter_patterns })))
                })?;
                self.control.receiver_used |= used;
                arrow
            }
            js::Expression::FunctionExpression(f) => {
                let function = self.function(f, depth + 1)?;
                if let Some(id) = &f.id {
                    let name = id.name.as_str();
                    if reserved(name) || blocked(name) { return self.err(id.span, "Reserved function name"); }
                    let at = f.span.start as usize;
                    if !function.generator { self.computed_methods.callbacks.insert(at, function.clone()); }
                    // The private scope, not the surrounding declaration, owns the self-reference.
                    let body = vec![Stmt { at, kind: S::Bind(vec![(name.into(), true, Some(Expr { at, kind: E::Function(function) }))]) },
                        Stmt { at, kind: S::Return(Some(Expr { at, kind: E::Name(name.into()) })) }];
                    E::Call(Box::new(Expr { at, kind: E::Function(Arc::new(Function { arguments: false, name: String::new(), params: vec![], body, asynchronous: false, generator: false, parameter_patterns: None })) }), vec![])
                } else { E::Function(function) }
            }
            js::Expression::YieldExpression(_) => return self.err(e.span(), "Yield requires a standalone generator statement or the entire initializer of a single let/const identifier"),
            _ => return self.err(e.span(), "Unsupported expression (new, regex, this and imports are unavailable)"),
        };
        if let E::Function(f) = &kind { if !f.generator { self.computed_methods.callbacks.insert(e.span().start as usize, f.clone()); } }
        Ok(Expr {
            at: e.span().start as usize,
            kind,
        })
    }
}
