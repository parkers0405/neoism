//! Lower a parked operand to ordinary generator instructions. In particular,
//! branch-local work must not be hoisted into the unconditional prefix.
use super::*;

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
        "??" => Expr { at, kind: E::Binary("==".into(), Box::new(left), Box::new(Expr { at, kind: E::Literal(serde_json::Value::Null) })) },
        _ => unreachable!(),
    }
}

impl Lower<'_> {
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
                let mut target = self.target(&a.left, d)?;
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
            X::CallExpression(c) if !c.optional && !c.arguments.iter().any(|a| matches!(a, js::Argument::SpreadElement(_))) => {
                let callee = self.yielding_operand(&c.callee, d, out)?;
                let mut args = Vec::new();
                let mut steps = Vec::new();
                for a in &c.arguments {
                    let arg = self.yielding_operand(a.to_expression(), d, &mut steps)?;
                    args.push(slot(a.span(), "argument", Some(arg), &mut steps));
                }
                // Preserve both the selected script method and its receiver, not
                // a property lookup to be repeated after the next pull.
                let callee = match callee.kind {
                    E::Member(base, key) => {
                        let receiver = slot(span, "this", Some(*base), out);
                        let method = Expr { at, kind: E::Member(Box::new(receiver.clone()), key) };
                        let method = slot(span, "method", Some(method), out);
                        args.insert(0, receiver);
                        Expr { at, kind: E::Member(Box::new(method), Box::new(Expr { at, kind: E::Literal("call".into()) })) }
                    }
                    _ => slot(span, "callee", Some(callee), out),
                };
                out.extend(steps);
                E::Call(Box::new(callee), args)
            }
            X::ArrayExpression(a) if a.elements.iter().all(|x| x.as_expression().is_some()) => {
                let mut values = Vec::new();
                for x in &a.elements {
                    let value = self.yielding_operand(x.to_expression(), d, out)?;
                    values.push(slot(x.span(), "element", Some(value), out));
                }
                E::Array(values)
            }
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