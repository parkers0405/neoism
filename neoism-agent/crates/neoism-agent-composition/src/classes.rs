//! Class declarations lower to lexical closures and ordinary record allocations. No
//! hidden script property can be guessed by a computed member access: the private
//! names below exist only in lexical environments and are not JS identifiers.
use super::*;

fn expr(at: usize, kind: E) -> Expr { Expr { at, kind } }
fn name(at: usize, key: &str) -> Expr { expr(at, E::Name(key.into())) }
fn function(at: usize, params: Vec<String>, body: Vec<Stmt>) -> Expr {
    expr(at, E::Function(Arc::new(Function { params, body, asynchronous: false, generator: false, parameter_patterns: None })))
}
fn bind(at: usize, key: &str, value: Expr) -> Stmt {
    Stmt { at, kind: S::Bind(vec![(key.into(), true, Some(value))]) }
}

pub(super) fn construction_target(at: usize, class: &str) -> Box<Expr> {
    // Check the actual binding, not just the spelling of the callee (shadowing).
    let identity = E::Binary("===".into(), Box::new(name(at, class)), Box::new(name(at, &format!("#class:{class}"))));
    let callee = E::Conditional(Box::new(expr(at, identity)), Box::new(name(at, &format!("#new:{class}"))), Box::new(name(at, "undefined")));
    Box::new(expr(at, callee))
}

impl Lower<'_> {
    fn plain_class_args(&mut self, call: &js::CallExpression<'_>, depth: usize) -> Result<Vec<Expr>, Diagnostic> {
        if call.optional || call.arguments.iter().any(|a| matches!(a, js::Argument::SpreadElement(_))) {
            return self.err(call.span, "Optional and spread super calls are unsupported");
        }
        call.arguments.iter().map(|a| self.expr(a.to_expression(), depth + 1)).collect()
    }

    pub(super) fn super_method(&mut self, call: &js::CallExpression<'_>, member: &js::StaticMemberExpression<'_>, depth: usize) -> Result<E, Diagnostic> {
        let key = member.property.name.as_str();
        if blocked(key) { return self.err(member.span, "Prototype keys are forbidden"); }
        let Some(site) = self.control.super_site else { return self.err(member.span, "super method requires a derived class receiver"); };
        let at = call.span.start as usize;
        let bound = expr(at, E::Binary(format!("#super-method:{key}"), Box::new(name(at,"#receiver")), Box::new(name(at,&format!("#decl:{site}")))));
        Ok(E::Call(Box::new(bound), self.plain_class_args(call,depth)?))
    }

    pub(super) fn class_declaration(&mut self, c: &js::Class<'_>, depth: usize) -> Result<S, Diagnostic> {
        let Some(id) = &c.id else { return self.err(c.span, "Class requires a name"); };
        if reserved(&id.name) || blocked(&id.name) || !c.decorators.is_empty() {
            return self.err(c.span, "Only ordinary named classes are supported");
        }
        let class = id.name.as_str();
        self.class_names.insert(class.into());
        let at = c.span.start as usize;
        let mut bindings = Vec::new();
        let parent = match &c.super_class {
            None => None,
            Some(js::Expression::Identifier(base)) if base.name != id.name => {
                let mut candidates = self.class_defs.iter().filter(|(_,c)| c.name == base.name.as_str());
                let Some((&site,_)) = candidates.next() else { return self.err(base.span, "extends requires a preceding script class declaration"); };
                if candidates.next().is_some() { return self.err(base.span, "Ambiguous base declaration"); }
                let mut ancestor = Some(site);
                let mut count = depth;
                while let Some(s) = ancestor { self.guard(base.span, count)?; count += 1; ancestor = self.class_defs[&s].parent; }
                let checked = expr(at,E::Binary("#extends".into(),Box::new(name(at,base.name.as_str())),Box::new(name(at,&format!("#decl:{site}")))));
                bindings.push((format!("#parent:{at}"),true,Some(checked)));
                Some(site)
            }
            Some(base) => return self.err(base.span(), "extends requires a named script base class"),
        };
        let mut methods = BTreeMap::new();
        let mut fields = Vec::new();
        let mut ctor = None;
        let mut super_args = None;
        let mut before_super = Vec::new();
        for item in &c.body.body {
            self.guard(item.span(), depth)?;
            let pos = item.span().start as usize;
            let key = match item {
                js::ClassElement::MethodDefinition(m) if !m.computed && !m.r#static && m.decorators.is_empty() => &m.key,
                js::ClassElement::PropertyDefinition(p) if !p.computed && !p.r#static && p.decorators.is_empty() => &p.key,
                _ => return self.err(item.span(), "Unsupported class element"),
            };
            let key = match key {
                js::PropertyKey::StaticIdentifier(k) => k.name.as_str(),
                js::PropertyKey::StringLiteral(k) => k.value.as_str(),
                _ => return self.err(item.span(), "Class requires a public named member"),
            };
            let constructor = matches!(item, js::ClassElement::MethodDefinition(m) if m.kind == js::MethodDefinitionKind::Constructor);
            if !constructor && blocked(key) { return self.err(item.span(), "Prototype keys are forbidden"); }
            match item {
                js::ClassElement::MethodDefinition(m) => {
                    if (!constructor && m.kind != js::MethodDefinitionKind::Method) || m.value.generator || m.value.r#async {
                        return self.err(m.span, "Only synchronous ordinary class methods are supported");
                    }
                    let (params, mut body) = self.in_function(|lower| {
                        lower.control.class_receiver = true;
                        lower.control.super_site = parent;
                        let (params, patterns) = lower.params(&m.value.params, depth + 1)?;
                        if patterns.is_some() { return lower.err(m.span, "Class methods require plain parameters"); }
                        let Some(body) = &m.value.body else { return lower.err(m.span, "Expected method body"); };
                        if constructor && parent.is_some() {
                            lower.control.class_receiver = false;
                            lower.control.super_site = None;
                            for (i, stmt) in body.statements.iter().enumerate() {
                                if let js::Statement::ExpressionStatement(first) = stmt {
                                    if let js::Expression::CallExpression(call) = &first.expression {
                                        if matches!(call.callee, js::Expression::Super(_)) {
                                            super_args = Some(lower.plain_class_args(call,depth+1)?);
                                            lower.control.class_receiver = true;
                                            lower.control.super_site = parent;
                                            return Ok((params,body.statements[i+1..].iter().map(|s| lower.stmt(s,depth+1)).collect::<Result<Vec<_>,_>>()?));
                                        }
                                    }
                                }
                                if !matches!(stmt,js::Statement::VariableDeclaration(_) | js::Statement::ExpressionStatement(_)) { return lower.err(stmt.span(),"Only straight-line bindings and expressions are supported before super(...)"); }
                                before_super.push(lower.stmt(stmt,depth+1)?);
                            }
                            lower.err(m.span,"Derived constructor requires a direct super(...)")
                        } else { Ok((params, lower.list(&body.statements, depth + 1)?)) }
                    })?;
                    if constructor { ctor = Some((params, body)); } else {
                        body.insert(0, Stmt { at: pos, kind: S::Bind(vec![("#method".into(), true, None)]) });
                        let slot = format!("#method:{pos}");
                        let value = function(pos, params, body);
                        let E::Function(f) = &value.kind else { unreachable!() };
                        methods.insert(key.to_owned(), (slot.clone(), f.clone()));
                        bindings.push((slot, true, Some(value)));
                    }
                }
                js::ClassElement::PropertyDefinition(p) => {
                    let value = self.in_function(|lower| {
                        lower.control.class_receiver = true;
                        lower.control.super_site = parent;
                        p.value.as_ref().map(|v| lower.expr(v, depth + 1)).transpose()
                    })?.unwrap_or_else(|| name(pos, "undefined"));
                    let target = expr(pos, E::Member(Box::new(name(pos, "#receiver")), Box::new(expr(pos, E::Literal(key.into())))));
                    fields.push(Stmt { at: pos, kind: S::Expr(expr(pos, E::Assign(Box::new(target), "=".into(), Box::new(value)))) });
                }
                _ => unreachable!(),
            }
        }
        let (params, body) = ctor.unwrap_or_else(|| {
            let arity = parent.map_or(0, |p| self.class_defs[&p].factory.params.len());
            ((0..arity).map(|i| format!("#forward:{i}")).collect(),Vec::new())
        });
        // Run the user constructor as a nested closure so its early returns do not
        // skip the constructor-result selection. Fields are initialized first.
        let mut factory = vec![bind(at, "#receiver", expr(at, E::ClassInstance(at)))];
        let field_slot = format!("#fields:{at}");
        let init_slot = format!("#init:{at}");
        let args: Vec<_> = (0..params.len()).map(|i| format!("#arg:{i}")).collect();
        // Keep the original base factory IR (including its activation paths) for
        // existing checkpoints. Only derived construction calls the seeded initializer.
        if parent.is_none() {
            factory.extend(fields.iter().cloned());
            let call = expr(at,E::Call(Box::new(function(at,params.clone(),body.clone())),args.iter().map(|p|name(at,p)).collect()));
            factory.push(bind(at,"#result",call));
            factory.push(constructor_result(at,false));
        }
        let field_fn = function(at, vec!["#receiver".into()], fields);
        let mut init = before_super;
        let receiver = if let Some(site) = parent {
            let mut args = vec![name(at,"#seed")];
            args.extend(super_args.unwrap_or_else(|| params.iter().map(|p| name(at,p)).collect()));
            expr(at,E::Call(Box::new(name(at,&format!("#init:{site}"))),args))
        } else { name(at,"#seed") };
        init.push(bind(at,"#receiver",receiver));
        init.push(Stmt { at, kind: S::Expr(expr(at,E::Call(Box::new(name(at,&field_slot)),vec![name(at,"#receiver")])))});
        let call = expr(at, E::Call(Box::new(function(at, vec![], body)), vec![]));
        init.push(bind(at, "#result", call));
        init.push(constructor_result(at,parent.is_some()));
        let init_fn = function(at, std::iter::once("#seed".into()).chain(params).collect(), init);
        let forwarded = std::iter::once(name(at,"#receiver")).chain(args.iter().map(|p| name(at,p))).collect();
        if parent.is_some() { factory.push(Stmt {at,kind:S::Return(Some(expr(at,E::Call(Box::new(name(at,&init_slot)),forwarded))))}); }
        let factory = function(at, args, factory);
        let fail = Stmt { at, kind: S::Throw(expr(at, E::Literal("Class requires new".into()))) };
        let marker = function(at, vec![], vec![fail]);
        let (E::Function(make), E::Function(tag)) = (&factory.kind, &marker.kind) else { unreachable!() };
        let (E::Function(init), E::Function(fields)) = (&init_fn.kind,&field_fn.kind) else { unreachable!() };
        self.class_defs.insert(at, ClassDef { parent, init:init.clone(),fields:fields.clone(), name: class.into(), methods, factory: make.clone(), marker: tag.clone() });
        bindings.push((format!("#new:{class}"), true, Some(factory)));
        bindings.push((class.into(), true, Some(marker)));
        bindings.push((format!("#class:{class}"), true, Some(name(at, class))));
        bindings.push((format!("#decl:{at}"), true, Some(name(at, class))));
        bindings.push((field_slot,true,Some(field_fn)));
        bindings.push((init_slot,true,Some(init_fn)));
        Ok(S::Bind(bindings))
    }
}

fn constructor_result(at: usize, derived: bool) -> Stmt {
    let check = if derived { "#derived-result" } else { "#object-result" };
    let object = expr(at,E::Unary(check.into(),Box::new(name(at,"#result"))));
    Stmt { at, kind:S::Return(Some(expr(at,E::Conditional(Box::new(object),Box::new(name(at,"#result")),Box::new(name(at,"#receiver")))))) }
}