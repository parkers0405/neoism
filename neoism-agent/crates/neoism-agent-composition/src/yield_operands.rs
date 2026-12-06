//! Lower a parked operand to ordinary generator instructions. In particular,
//! branch-local work must not be hoisted into the unconditional prefix.
use super::*;

// Only split expression forms we lower. A string, comment or nested function
// containing the word `yield` must not change ordinary call dispatch.
pub(super) fn contains(e: &js::Expression<'_>, budget: usize) -> bool {
    use js::Expression as X;
    if budget == 0 { return true; } // normal lowering enforces the depth limit
    let has = |e: &js::Expression<'_>| contains(e, budget - 1);
    match e {
        X::YieldExpression(_) => true,
        X::ParenthesizedExpression(p) => has(&p.expression),
        X::UnaryExpression(u) => has(&u.argument), X::AwaitExpression(a) => has(&a.argument),
        X::ArrayExpression(a) => a.elements.iter().any(|x| match x { js::ArrayExpressionElement::SpreadElement(s) => has(&s.argument), _ => x.as_expression().is_some_and(has) }),
        X::ObjectExpression(o) => o.properties.iter().any(|p| matches!(p, js::ObjectPropertyKind::ObjectProperty(p) if has(&p.value))),
        X::ChainExpression(c) => match &c.expression {
            js::ChainElement::ComputedMemberExpression(m) => has(&m.object) || has(&m.expression),
            js::ChainElement::StaticMemberExpression(m) => has(&m.object),
            js::ChainElement::CallExpression(c) => has(&c.callee) || c.arguments.iter().any(|a| has(argument(a).1)),
            _ => false,
        },
        X::TemplateLiteral(t) => t.expressions.iter().any(has),
        X::TaggedTemplateExpression(t) => has(&t.tag) || t.quasi.expressions.iter().any(has),
        X::NewExpression(c) => has(&c.callee) || c.arguments.iter().any(|a| has(argument(a).1)),
        X::SequenceExpression(s) => s.expressions.iter().any(has),
        X::AssignmentExpression(a) => has(&a.right) || matches!(&a.left,js::AssignmentTarget::ComputedMemberExpression(m) if has(&m.expression)),
        X::BinaryExpression(b) => has(&b.left) || has(&b.right),
        X::LogicalExpression(b) => has(&b.left) || has(&b.right),
        X::ConditionalExpression(c) => has(&c.test) || has(&c.consequent) || has(&c.alternate),
        X::CallExpression(c) => has(&c.callee) || c.arguments.iter().any(|a| has(argument(a).1)),
        X::StaticMemberExpression(m) => has(&m.object), X::ComputedMemberExpression(m) => has(&m.object) || has(&m.expression),
        _ => false,
    }
}

pub(super) fn call_free(s: &Stmt) -> bool {
    match &s.kind {
        S::Block(body) => body.iter().all(call_free),
        S::If(test, yes, no) => generator_expression(test, &mut |_| true) && call_free(yes) && no.as_deref().is_none_or(call_free),
        _ => generator_statement(s, &mut |_| true),
    }
}

fn slot(span: Span, role: &str, value: Option<Expr>, out: &mut Vec<Stmt>) -> Expr {
    let at = span.start as usize;
    let name = format!("#park:{at}:{}:{role}", span.end);
    out.push(Stmt { at, kind: S::Bind(vec![(name.clone(), false, value)]) });
    Expr { at, kind: E::Name(name) }
}

fn store(target: Expr, value: Expr) -> Expr {
    Expr { at: target.at, kind: E::Assign(Box::new(target), "=".into(), Box::new(value)) }
}

fn branch(test: Expr, yes: Vec<Stmt>, no: Option<Vec<Stmt>>, out: &mut Vec<Stmt>) {
    let at = test.at;
    let block = |stmts| Box::new(Stmt { at, kind: S::Block(stmts) });
    out.push(Stmt { at, kind: S::If(test, block(yes), no.map(block)) });
}

fn needed(op: &str, left: Expr) -> Expr {
    let at = left.at;
    match op {
        "&&" => left,
        "||" => Expr { at, kind: E::Unary("!".into(), Box::new(left)) },
        "??" => {
            let equals = |kind| Expr { at, kind: E::Binary("===".into(), Box::new(left.clone()), Box::new(Expr { at, kind })) };
            Expr { at, kind: E::Binary("||".into(), Box::new(equals(E::Literal(serde_json::Value::Null))), Box::new(equals(E::Name("undefined".into())))) }
        }
        _ => unreachable!(),
    }
}

pub(super) fn stop_if_false(test: Expr) -> Stmt {
    let at = test.at;
    Stmt { at, kind:S::If(Expr { at, kind:E::Unary("!".into(),Box::new(test)) },Box::new(Stmt { at,kind:S::Break }),None) }
}

pub(super) fn after_first(span: Span, work: Vec<Stmt>, prefix: &mut Vec<Stmt>) -> Stmt {
    let at = span.start as usize;
    let first = slot(span,"first",Some(Expr {at,kind:E::Literal(true.into())}),prefix);
    let clear = store(first.clone(),Expr {at,kind:E::Literal(false.into())});
    Stmt {at,kind:S::If(first,Box::new(Stmt {at,kind:S::Expr(clear)}),Some(Box::new(Stmt {at,kind:S::Block(work)})))}
}

fn argument<'a,'b>(a: &'a js::Argument<'b>) -> (bool, &'a js::Expression<'b>) {
    match a { js::Argument::SpreadElement(s) => (true, &s.argument), _ => (false, a.to_expression()) }
}

fn diagnostic_name(x: &js::Expression<'_>, depth: usize) -> Option<String> {
    if depth == 0 {return None;}
    match x {
        js::Expression::Identifier(i) => Some(i.name.to_string()),
        js::Expression::CallExpression(c) => Some(format!("{}(...)",diagnostic_name(&c.callee,depth-1)?)),
        js::Expression::StaticMemberExpression(m) => Some(format!("{}.{}",diagnostic_name(&m.object,depth-1)?,m.property.name)),
        js::Expression::ComputedMemberExpression(m) => match &m.expression {js::Expression::StringLiteral(k) => Some(format!("{}.{}",diagnostic_name(&m.object,depth-1)?,k.value)),_ => None},
        _ => None,
    }
}

fn checked_call(x:&js::Expression<'_>, v:Expr) -> Expr {
    Expr {at:x.span().start as usize,kind:E::Unary(format!("#park-call:{}",diagnostic_name(x,128).unwrap_or_else(||"The called value".into())),Box::new(v))}
}

fn invoke(at: usize, function: Expr, receiver: Option<Expr>, mut args: Vec<(bool,Expr)>) -> Expr {
    let callee = if let Some(receiver) = receiver {
        args.insert(0,(false,receiver));
        Expr { at, kind: E::Member(Box::new(function),Box::new(Expr { at, kind:E::Literal("call".into()) })) }
    } else { function };
    let kind = if args.iter().any(|(spread,_)| *spread) { E::SpreadCall(Box::new(callee),args,None) }
        else { E::Call(Box::new(callee),args.into_iter().map(|(_,v)|v).collect()) };
    Expr { at, kind }
}

enum Step<'a,'b> { Static(&'a js::StaticMemberExpression<'b>), Key(&'a js::ComputedMemberExpression<'b>), Call(&'a js::CallExpression<'b>) }

impl Lower<'_> {
    fn parked_arguments(&mut self, args: &[js::Argument<'_>], d: usize, out: &mut Vec<Stmt>) -> Result<Vec<(bool,Expr)>, Diagnostic> {
        let mut values = Vec::new();
        for a in args {
            let (spread,x) = argument(a);
            let mut value = self.yielding_operand(x,d,out)?;
            // Expand now, not when a later pull finally invokes the callee.
            if spread { value = Expr { at:a.span().start as usize,kind:E::SpreadArray(vec![(true,iterable_operand(true,value))]) }; }
            values.push((spread,slot(a.span(),if spread {"spread"} else {"argument"},Some(value),out)));
        }
        Ok(values)
    }

    // Each optional guard encloses the entire remaining spine. Parentheses
    // delimit spines: an actual undefined value is not a skipped operation.
    fn parked_chain(&mut self, c: &js::ChainExpression<'_>, depth: usize, out: &mut Vec<Stmt>) -> Result<Expr,Diagnostic> {
        let mut step = match &c.expression {
            js::ChainElement::CallExpression(x) => Step::Call(x), js::ChainElement::ComputedMemberExpression(x) => Step::Key(x),
            js::ChainElement::StaticMemberExpression(x) => Step::Static(x), _ => return self.err(c.span,"Unsupported optional chain element"),
        };
        let mut spine = Vec::new();
        let base = loop {
            self.guard(c.span,depth+spine.len())?;
            let child = match step { Step::Call(x) => &x.callee, Step::Key(x) => &x.object, Step::Static(x) => &x.object };
            spine.push(step);
            step = match child { js::Expression::CallExpression(x) => Step::Call(x), js::Expression::ComputedMemberExpression(x) => Step::Key(x), js::Expression::StaticMemberExpression(x) => Step::Static(x), _ => break child };
        };
        let result = slot(c.span,"chain",None,out);
        let mut value = self.yielding_operand(base,depth+spine.len(),out)?;
        let mut receiver = None;
        let mut guards = Vec::new();
        let mut body = Vec::new();
        for step in spine.into_iter().rev() {
            let (span,optional) = match step { Step::Call(x) => (x.span,x.optional), Step::Key(x) => (x.span,x.optional), Step::Static(x) => (x.span,x.optional) };
            let at = span.start as usize;
            value = slot(span,"chain-input",Some(value),&mut body);
            if optional { guards.push((needed("??",value.clone()),std::mem::take(&mut body))); }
            value = match step {
                Step::Call(x) => invoke(at,checked_call(&x.callee,value),receiver.take(),self.parked_arguments(&x.arguments,depth+1,&mut body)?),
                member => {
                    let key = match member { Step::Key(m) => self.yielding_operand(&m.expression,depth+1,&mut body)?, Step::Static(m) => Expr { at,kind:E::Literal(m.property.name.to_string().into()) }, _ => unreachable!() };
                    if matches!(&key.kind,E::Literal(serde_json::Value::String(k)) if blocked(k)) { return self.err(span,"Prototype member access is forbidden"); }
                    receiver = Some(value.clone());
                    Expr { at,kind:E::Member(Box::new(value),Box::new(key)) }
                }
            };
        }
        body.push(Stmt { at:result.at,kind:S::Expr(store(result.clone(),value)) });
        for (test,mut prefix) in guards.into_iter().rev() { branch(test,vec![],Some(body),&mut prefix); body=prefix; }
        out.extend(body);
        Ok(result)
    }
    pub(super) fn other_yield_operand(&mut self, e: &js::Expression<'_>, depth: usize, out: &mut Vec<Stmt>) -> Result<Expr, Diagnostic> {
        use js::Expression as X;
        let span = e.span();
        let at = span.start as usize;
        self.guard(span, depth)?;
        let d = depth + 1;
        let kind = match e {
            X::ConditionalExpression(c) => {
                let test = self.yielding_operand(&c.test, d, out)?;
                let result = slot(span, "branch", None, out);
                let mut arm = |operand| -> Result<Vec<Stmt>, Diagnostic> {
                    let mut body = Vec::new();
                    let value = self.yielding_operand(operand, d, &mut body)?;
                    body.push(Stmt { at, kind: S::Expr(store(result.clone(), value)) });
                    Ok(body)
                };
                branch(test, arm(&c.consequent)?, Some(arm(&c.alternate)?), out);
                return Ok(result);
            }
            X::LogicalExpression(b) => {
                let left = self.yielding_operand(&b.left, d, out)?;
                let result = slot(span, "logical", Some(left), out);
                let mut body = Vec::new();
                let value = self.yielding_operand(&b.right, d, &mut body)?;
                body.push(Stmt { at, kind: S::Expr(store(result.clone(), value)) });
                branch(needed(b.operator.as_str(), result.clone()), body, None, out);
                return Ok(result);
            }
            X::AssignmentExpression(a) => {
                // Validate the original target before replacing any of its parts
                // with local slots: the latter must not confer write authority.
                let mut target = match &a.left { js::AssignmentTarget::ComputedMemberExpression(m) if contains(&m.expression,128) => {
                    let base = self.expr(&m.object, d)?;
                    if m.optional || !valid_target(&base, false) { return self.err(span, "Assignment requires a local-rooted target"); }
                    let base = slot(span, "key-base", Some(base), out);
                    let key = self.yielding_operand(&m.expression, d, out)?;
                    Expr { at, kind: E::Member(Box::new(base), Box::new(key)) }
                }, _ => self.target(&a.left, d)? };
                if let E::Member(base, key) = target.kind {
                    let base = slot(span, "receiver", Some(*base), out);
                    let key = slot(span, "key", Some(*key), out);
                    target.kind = E::Member(Box::new(base), Box::new(key));
                }
                let op = a.operator.as_str().trim_end_matches('=');
                if op.is_empty() { return Ok(store(target, self.yielding_operand(&a.right, d, out)?)); }
                let old = slot(span, "old", Some(target.clone()), out);
                if matches!(op, "&&"|"||"|"??") {
                    let mut body = Vec::new();
                    let rhs = self.yielding_operand(&a.right, d, &mut body)?;
                    body.push(Stmt { at, kind: S::Expr(store(old.clone(), store(target, rhs))) });
                    branch(needed(op, old.clone()), body, None, out);
                    return Ok(old);
                }
                let rhs = self.yielding_operand(&a.right, d, out)?;
                return Ok(store(target, Expr { at, kind: E::Binary(op.into(), Box::new(old), Box::new(rhs)) }));
            }
            X::CallExpression(c) if !c.optional => {
                let callee = self.yielding_operand(&c.callee, d, out)?;
                // Preserve both the selected script method and its receiver, not
                // a property lookup to be repeated after the next pull.
                let (callee,receiver) = match callee.kind {
                    E::Member(base, key) => {
                        let receiver = slot(span, "this", Some(*base), out);
                        let method = Expr { at, kind: E::Member(Box::new(receiver.clone()), key) };
                        let method = slot(span, "method", Some(method), out);
                        (method,Some(receiver))
                    }
                    _ => (slot(span, "callee", Some(callee), out),None),
                };
                return Ok(invoke(at,checked_call(&c.callee,callee),receiver,self.parked_arguments(&c.arguments,d,out)?));
            }
            X::NewExpression(c) => {
                let callee = self.yielding_operand(&c.callee,d,out)?;
                let dynamic = !matches!(c.callee,X::Identifier(_));
                let target = slot(span,"constructor",Some(callee),out);
                let args = self.parked_arguments(&c.arguments,d,out)?;
                let target = if dynamic {
                    let op = format!("#park-constructor:{}",diagnostic_name(&c.callee,128).unwrap_or_else(||"The called value".into()));
                    Expr {at,kind:E::Unary(op,Box::new(target))}
                } else { target };
                if args.iter().any(|(spread,_)| *spread) { E::SpreadConstruct(Box::new(target),args) }
                else { E::Construct(Box::new(target),args.into_iter().map(|(_,v)|v).collect()) }
            }
            X::TemplateLiteral(t) => {
                let mut quasis = Vec::new(); let mut substitutions = Vec::new();
                for q in &t.quasis {
                    if q.lone_surrogates { return self.err(q.span,"Lone surrogates in template literals are unsupported"); }
                    let Some(s) = &q.value.cooked else { return self.err(q.span,"Invalid template escape sequence"); };
                    quasis.push(s.to_string());
                }
                for x in &t.expressions {
                    let v = self.yielding_operand(x,d,out)?;
                    let converted = Expr { at:v.at,kind:E::Template {quasis:vec![String::new(),String::new()],substitutions:vec![v]} };
                    substitutions.push(slot(x.span(),"string",Some(converted),out));
                }
                E::Template {quasis,substitutions}
            }
            X::TaggedTemplateExpression(t) => {
                let tag = self.yielding_operand(&t.tag,d,out)?;
                let (raw,site) = self.tag_site(t,depth)?;
                let (tag,receiver) = match tag.kind {
                    E::Member(base,key) if !raw => {
                        let receiver = slot(span,"this",Some(*base),out);
                        let method = Expr {at,kind:E::Member(Box::new(receiver.clone()),key)};
                        (slot(span,"method",Some(method),out),Some(receiver))
                    }
                    _ => (slot(span,"tag",Some(tag),out),None),
                };
                let mut args = vec![(false,slot(t.quasi.span,"site",Some(site),out))];
                for x in &t.quasi.expressions {
                    let v = self.yielding_operand(x,d,out)?;
                    args.push((false,slot(x.span(),"substitution",Some(v),out)));
                }
                return Ok(invoke(at,checked_call(&t.tag,tag),receiver,args));
            }
            X::ArrayExpression(a) => {
                let mut values = Vec::new();
                for x in &a.elements {
                    if let js::ArrayExpressionElement::SpreadElement(s) = x {
                        let value = iterable_operand(true, self.yielding_operand(&s.argument, d, out)?);
                        let snapshot = Expr { at:x.span().start as usize, kind:E::SpreadArray(vec![(true,value)]) };
                        values.push((true, slot(x.span(), "spread", Some(snapshot), out)));
                        continue;
                    }
                    if let js::ArrayExpressionElement::Elision(e) = x {
                        values.push((false, Expr { at:e.span.start as usize, kind:E::Elision }));
                        continue;
                    }
                    let value = self.yielding_operand(x.to_expression(), d, out)?;
                    values.push((false, slot(x.span(), "element", Some(value), out)));
                }
                if values.iter().any(|(spread,v)| *spread || matches!(v.kind,E::Elision)) { E::SpreadArray(values) }
                else { E::Array(values.into_iter().map(|(_,v)|v).collect()) }
            }
            X::ObjectExpression(o) => {
                let mut fields = Vec::new();
                for item in &o.properties {
                    let js::ObjectPropertyKind::ObjectProperty(p) = item else {return self.err(span,"Spread with nested yield is unsupported")};
                    if p.computed || p.method || p.kind != js::PropertyKind::Init {return self.err(p.span,"Nested yield requires ordinary named fields")}
                    let key = match &p.key {
                        js::PropertyKey::StaticIdentifier(k) => k.name.to_string(), js::PropertyKey::StringLiteral(k) => k.value.to_string(),
                        js::PropertyKey::NumericLiteral(k) => k.value.to_string(), _ => return self.err(p.span,"Unsupported object key"),
                    };
                    if blocked(&key) {return self.err(p.span,"Prototype keys are forbidden")}
                    let value = self.yielding_operand(&p.value, d, out)?;
                    fields.push((key, slot(p.span,"field",Some(value),out)));
                }
                E::Object(fields)
            }
            X::ChainExpression(c) => return self.parked_chain(c,d,out),
            X::SequenceExpression(s) => {
                let (last, rest) = s.expressions.split_last().unwrap();
                for x in rest { let v = self.yielding_operand(x, d, out)?; out.push(Stmt { at: v.at, kind: S::Expr(v) }); }
                return self.yielding_operand(last, d, out);
            }
            X::StaticMemberExpression(m) if !m.optional && !blocked(&m.property.name) => E::Member(Box::new(self.yielding_operand(&m.object, d, out)?), Box::new(Expr { at, kind: E::Literal(m.property.name.to_string().into()) })),
            X::ComputedMemberExpression(m) if !m.optional => {
                let base = self.yielding_operand(&m.object, d, out)?;
                let base = slot(span, "base", Some(base), out);
                let key = self.yielding_operand(&m.expression, d, out)?;
                if matches!(&key.kind,E::Literal(serde_json::Value::String(s)) if blocked(s)) { return self.err(span,"Prototype member access is forbidden"); }
                E::Member(Box::new(base), Box::new(key))
            }
            X::UnaryExpression(u) if u.operator.as_str() != "delete" => E::Unary(u.operator.as_str().into(), Box::new(self.yielding_operand(&u.argument, d, out)?)),
            X::AwaitExpression(a) => E::Await(Box::new(self.yielding_operand(&a.argument, d, out)?)),
            _ => return self.expr(e, depth),
        };
        Ok(Expr { at, kind })
    }
}