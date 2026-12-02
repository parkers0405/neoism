//! Class declarations lower to lexical closures and ordinary record allocations. No
//! hidden script property can be guessed by a computed member access: the private
//! names below exist only in lexical environments and are not JS identifiers.
use super::*;

fn expr(at: usize, kind: E) -> Expr {
    Expr { at, kind }
}
fn name(at: usize, key: &str) -> Expr {
    expr(at, E::Name(key.into()))
}
fn function(at: usize, params: Vec<String>, body: Vec<Stmt>) -> Expr {
    expr(
        at,
        E::Function(Arc::new(Function {
            arguments: false,
            name: String::new(),
            params,
            body,
            asynchronous: false,
            generator: false,
            parameter_patterns: None,
        })),
    )
}
fn bind(at: usize, key: &str, value: Expr) -> Stmt {
    Stmt { at, kind: S::Bind(vec![(key.into(), true, Some(value))]) }
}

fn accessor_record(at: usize, mut entries: Vec<(usize, String, Expr)>) -> Expr {
    entries.sort_by_key(|e| e.0);
    let mut items = Vec::with_capacity(entries.len() * 2);
    for (_, k, v) in entries {
        items.push(if k.starts_with("#key:") { name(at, &k) } else { expr(at, E::Literal(k.into())) });
        items.push(v);
    }
    expr(at, E::KeyedGetterObject(items))
}

// Only script-running phases need independent statement continuations. Commit the
// closure/identity bundle atomically as before, so partial classes cannot be restored.
pub(super) fn append(out: &mut Vec<Stmt>, stmt: Stmt) {
    let Stmt { at, kind: S::Bind(items) } = &stmt else {
        out.push(stmt);
        return;
    };
    if !items.iter().any(|(k, _, _)| k.starts_with("#key:") || k.starts_with("#initialized:")) {
        out.push(stmt);
        return;
    }
    let at = *at;
    let S::Bind(items) = stmt.kind else { unreachable!() };
    let mut install = Vec::new();
    let mut after = None;
    for item in items {
        if item.0.starts_with("#key:") {
            out.push(Stmt { at, kind: S::Bind(vec![item]) });
        } else if item.0.starts_with("#initialized:") {
            after = Some(Stmt { at, kind: S::Expr(item.2.unwrap()) });
        } else {
            if item.0.starts_with("#parent:") {
                out.push(Stmt { at, kind: S::Expr(item.2.as_ref().unwrap().clone()) });
            }
            install.push(item);
        }
    }
    out.push(Stmt { at, kind: S::Bind(install) });
    out.extend(after);
}

pub(super) fn construction_target(at: usize, class: &str) -> Box<Expr> {
    // Check the actual binding, not just the spelling of the callee (shadowing).
    let identity = E::Binary("===".into(), Box::new(name(at, class)), Box::new(name(at, &format!("#class:{class}"))));
    let callee = E::Conditional(
        Box::new(expr(at, identity)),
        Box::new(name(at, &format!("#new:{class}"))),
        Box::new(name(at, "undefined")),
    );
    Box::new(expr(at, callee))
}

impl Lower<'_> {
    pub(super) fn plain_class_args(&mut self, call: &js::CallExpression<'_>, depth: usize) -> Result<Vec<Expr>, Diagnostic> {
        if call.optional || call.arguments.iter().any(|a| matches!(a, js::Argument::SpreadElement(_))) {
            return self.err(call.span, "Optional and spread super calls are unsupported");
        }
        call.arguments.iter().map(|a| self.expr(a.to_expression(), depth + 1)).collect()
    }

    pub(super) fn super_method(
        &mut self,
        call: &js::CallExpression<'_>,
        member: &js::StaticMemberExpression<'_>,
        depth: usize,
    ) -> Result<E, Diagnostic> {
        let key = member.property.name.as_str();
        if blocked(key) {
            return self.err(member.span, "Prototype keys are forbidden");
        }
        let at = call.span.start as usize;
        // Retain established activation paths for ordinary instance methods.
        let Some(site) = self.control.super_site else {
            return self.err(member.span, "Expected derived class");
        };
        if !self.control.static_super && self.class_defs[&site].accessors.is_empty() {
            let bound = E::Binary(
                format!("#super-method:{key}"),
                Box::new(name(at, if self.control.derived_cell { "#derived-this" } else { "#receiver" })),
                Box::new(name(at, &format!("#decl:{site}"))),
            );
            return self.super_call(call, bound, depth);
        }
        let target = self.super_property(member.span, expr(at, E::Literal(key.into())), None, true)?;
        self.super_call(call, target, depth)
    }

    pub(super) fn super_call(&mut self, call: &js::CallExpression<'_>, target: E, depth: usize) -> Result<E, Diagnostic> {
        let target = Box::new(expr(call.span.start as usize, target));
        if call.arguments.iter().any(|a| matches!(a, js::Argument::SpreadElement(_))) {
            return Ok(E::SpreadCall(target, self.spread_arguments(&call.arguments, depth)?, call.optional.then_some(true)));
        }
        let args = call.arguments.iter().map(|a| self.expr(a.to_expression(), depth + 1)).collect::<Result<_, _>>()?;
        Ok(if call.optional { E::ChainCall(target, args, true) } else { E::Call(target, args) })
    }

    pub(super) fn super_property(&self, span: Span, key: Expr, rhs: Option<Expr>, callee: bool) -> Result<E, Diagnostic> {
        let Some(site) = self.control.super_site else {
            return self.err(span, "super member requires a derived class");
        };
        if matches!(&key.kind,E::Literal(serde_json::Value::String(k)) if blocked(k)) {
            return self.err(span, "Prototype keys are forbidden");
        }
        let at = span.start as usize;
        let var = |k: &str| name(at, k);
        let boxed = |k: &str| Box::new(var(k));
        let lookup = |op: &str| {
            expr(
                at,
                E::Binary(
                    format!("#lookup:{}:{op}", if self.control.static_super { "static" } else { "instance" }),
                    boxed("#k"),
                    boxed("#base"),
                ),
            )
        };
        let mut params = vec!["#self".into(), "#base".into(), "#k".into()];
        let mut args = vec![
            var(if self.control.derived_cell { "#derived-this" } else { "#receiver" }),
            var(&format!("#decl:{site}")),
            expr(at, E::Unary("#class-key".into(), Box::new(key))),
        ];
        let write = rhs.is_some();
        let mut body = vec![bind(at, "#access", lookup(if write { "set" } else { "get" }))];
        let ret = if let Some(rhs) = rhs {
            params.push("#rhs".into());
            args.push(rhs);
            let invoke = expr(at, E::Call(boxed("#access"), vec![var("#self"), var("#rhs")]));
            let target = expr(at, E::Member(boxed("#self"), boxed("#k")));
            let assign = expr(at, E::Assign(Box::new(target), "=".into(), boxed("#rhs")));
            body.push(Stmt { at, kind: S::Expr(expr(at, E::Conditional(boxed("#access"), Box::new(invoke), Box::new(assign)))) });
            var("#rhs")
        } else {
            let invoke = expr(at, E::Call(boxed("#access"), vec![var("#self")]));
            let v = expr(at, E::Conditional(boxed("#access"), Box::new(invoke), Box::new(lookup("value"))));
            if callee {
                expr(at, E::Binary("#bind-method".into(), Box::new(v), boxed("#self")))
            } else {
                v
            }
        };
        body.push(Stmt { at, kind: S::Return(Some(ret)) });
        Ok(E::Call(Box::new(function(at, params, body)), args))
    }

    pub(super) fn class_declaration(&mut self, c: &js::Class<'_>, depth: usize) -> Result<S, Diagnostic> {
        let local = format!("#anonymous:{}", c.span.start);
        let class = c.id.as_ref().map_or(local.as_str(), |i| i.name.as_str());
        if reserved(class) || blocked(class) || !c.decorators.is_empty() {
            return self.err(c.span, "Only ordinary named classes are supported");
        }
        self.class_names.insert(class.into());
        let at = c.span.start as usize;
        let mut bindings = Vec::new();
        let parent = match &c.super_class {
            None => None,
            Some(js::Expression::Identifier(base)) if base.name.as_str() != class => {
                let mut candidates = self.class_defs.iter().filter(|(_, c)| c.name == base.name.as_str());
                let Some((&site, _)) = candidates.next() else {
                    return self.err(base.span, "extends requires a preceding script class declaration");
                };
                if candidates.next().is_some() {
                    return self.err(base.span, "Ambiguous base declaration");
                }
                let mut ancestor = Some(site);
                let mut count = depth;
                while let Some(s) = ancestor {
                    self.guard(base.span, count)?;
                    count += 1;
                    ancestor = self.class_defs[&s].parent;
                }
                let checked = expr(
                    at,
                    E::Binary(
                        "#extends".into(),
                        Box::new(name(at, base.name.as_str())),
                        Box::new(name(at, &format!("#decl:{site}"))),
                    ),
                );
                bindings.push((format!("#parent:{at}"), true, Some(checked)));
                Some(site)
            }
            Some(base) => return self.err(base.span(), "extends requires a named script base class"),
        };
        let mut methods = BTreeMap::new();
        let mut accessors = parent.map(|site| self.class_defs[&site].accessors.clone()).unwrap_or_default();
        let mut static_accessors = parent.map(|site| self.class_defs[&site].static_accessors.clone()).unwrap_or_default();
        let mut own_static = BTreeSet::new();
        let mut own_accessors = BTreeSet::new();
        let mut static_methods = BTreeMap::new();
        let mut static_fields = Vec::new();
        let mut keys = BTreeSet::new();
        let mut static_storage = parent.is_some_and(|site| self.class_defs[&site].static_storage);
        let mut fields = Vec::new();
        let mut ctor = None;
        let mut super_args = None;
        let mut before_super = Vec::new();
        let mut control_flow = false;
        for item in &c.body.body {
            self.guard(item.span(), depth)?;
            let pos = item.span().start as usize;
            let (raw, computed, is_static) = match item {
                js::ClassElement::MethodDefinition(m) if m.decorators.is_empty() => (&m.key, m.computed, m.r#static),
                js::ClassElement::PropertyDefinition(p) if p.decorators.is_empty() => (&p.key, p.computed, p.r#static),
                _ => return self.err(item.span(), "Unsupported class element"),
            };
            static_storage |= is_static;
            let key = if computed {
                let Some(k) = raw.as_expression() else {
                    return self.err(item.span(), "Invalid computed class key");
                };
                let slot = format!("#key:{pos}");
                let k = self.expr(k, depth + 1)?;
                keys.insert(slot.clone());
                bindings.push((slot.clone(), true, Some(expr(pos, E::Unary("#class-key".into(), Box::new(k))))));
                slot
            } else {
                match raw {
                    js::PropertyKey::StaticIdentifier(k) => k.name.to_string(),
                    js::PropertyKey::StringLiteral(k) if !k.value.starts_with("#key:") => k.value.to_string(),
                    js::PropertyKey::NumericLiteral(k) => k.value.to_string(),
                    _ => return self.err(item.span(), "Class requires a public named member"),
                }
            };
            let constructor =
                matches!(item, js::ClassElement::MethodDefinition(m) if m.kind == js::MethodDefinitionKind::Constructor);
            if !constructor && blocked(&key) {
                return self.err(item.span(), "Prototype keys are forbidden");
            }
            match item {
                js::ClassElement::MethodDefinition(m) => {
                    if matches!(m.kind, js::MethodDefinitionKind::Get | js::MethodDefinitionKind::Set) {
                        let f = if is_static {
                            self.in_function(|l| {
                                l.control.class_receiver = true;
                                l.control.super_site = parent;
                                l.control.static_super = true;
                                let (mut params, p) = l.params(&m.value.params, depth + 1)?;
                                if p.is_some() {
                                    return l.err(m.span, "Static accessor needs plain parameters");
                                }
                                params.insert(0, "#receiver".into());
                                let body = l.list(&m.value.body.as_ref().unwrap().statements, depth + 1)?;
                                Ok(Arc::new(Function {
                                    arguments: false,
                                    name: String::new(),
                                    params,
                                    body,
                                    asynchronous: false,
                                    generator: false,
                                    parameter_patterns: None,
                                }))
                            })?
                        } else {
                            let f = self.script_function(&m.value, depth + 1, true)?;
                            if computed {
                                self.computed_methods.dynamic_accessors.push(f.clone());
                            } else {
                                self.getters.push((key.clone(), f.clone()));
                            }
                            f
                        };
                        let (table, own, methods) = if is_static {
                            (&mut static_accessors, &mut own_static, &mut static_methods)
                        } else {
                            (&mut accessors, &mut own_accessors, &mut methods)
                        };
                        if own.insert(key.clone()) {
                            table.remove(&key);
                        }
                        let slot = format!("#accessor:{pos}");
                        let pair = table.entry(key.clone()).or_insert_with(Vec::new);
                        pair.retain(|(_, old)| old.params.len() != f.params.len());
                        pair.push((slot.clone(), f.clone()));
                        methods.remove(&key);
                        bindings.push((slot, true, Some(expr(pos, E::Function(f)))));
                        continue;
                    }
                    if !constructor {
                        if m.kind != js::MethodDefinitionKind::Method {
                            return self.err(m.span, "Unsupported method kind");
                        }
                        if !is_static {
                            accessors.remove(&key);
                        } else {
                            static_accessors.remove(&key);
                        }
                        let slot = format!("#method:{pos}");
                        let f = self.function_in_class(&m.value, depth + 1, false, true, Some((parent, is_static, pos)))?;
                        (if is_static { &mut static_methods } else { &mut methods })
                            .insert(key.clone(), (slot.clone(), f.clone()));
                        bindings.push((slot, true, Some(expr(pos, E::Function(f)))));
                        continue;
                    }
                    if m.value.generator || m.value.r#async {
                        return self.err(m.span, "Constructor must be synchronous");
                    }
                    let (params, body) = self.in_function(|lower| {
                        lower.control.var_names = Some(Default::default());
                        lower.control.class_receiver = true;
                        lower.control.super_site = parent;
                        lower.control.static_super=is_static;
                        let (params, patterns) = lower.params(&m.value.params, depth + 1)?;
                        if patterns.is_some() { return lower.err(m.span, "Class methods require plain parameters"); }
                        let Some(body) = &m.value.body else { return lower.err(m.span, "Expected method body"); };
                        if constructor && parent.is_some() {
                            // Preserve established straight-line activation paths. New forms use a
                            // single mutable receiver cell captured by every invocation of super().
                            let direct=body.statements.iter().filter(|s|matches!(s,js::Statement::ExpressionStatement(e) if matches!(&e.expression,js::Expression::CallExpression(c) if matches!(c.callee,js::Expression::Super(_))))).count();
                            let simple=direct==1 && body.statements.iter().take_while(|s|!matches!(s,js::Statement::ExpressionStatement(e) if matches!(&e.expression,js::Expression::CallExpression(c) if matches!(c.callee,js::Expression::Super(_))))).all(|s|matches!(s,js::Statement::VariableDeclaration(_) | js::Statement::ExpressionStatement(_))) && !lower.code[body.span.start as usize..body.span.end as usize].contains("...") && lower.code[body.span.start as usize..body.span.end as usize].matches("super").count()==1;
                            if !simple {control_flow=true;lower.control.derived_cell=true;let mut body=lower.list(&body.statements,depth+1)?;lower.hoist_vars(&mut body,&params,pos);return Ok((params,body));}
                            lower.control.class_receiver = false;
                            lower.control.super_site = None;
                            for (i, stmt) in body.statements.iter().enumerate() {
                                if let js::Statement::ExpressionStatement(first) = stmt {
                                    if let js::Expression::CallExpression(call) = &first.expression {
                                        if matches!(call.callee, js::Expression::Super(_)) {
                                            super_args = Some(lower.plain_class_args(call,depth+1)?);
                                            lower.control.class_receiver = true;
                                            lower.control.super_site = parent;
                                            let body=body.statements[i+1..].iter().map(|s| lower.stmt(s,depth+1)).collect::<Result<Vec<_>,_>>()?;
                                            lower.hoist_vars(&mut before_super,&params,pos);
                                            return Ok((params,body));
                                        }
                                    }
                                }
                                if !matches!(stmt,js::Statement::VariableDeclaration(_) | js::Statement::ExpressionStatement(_)) { return lower.err(stmt.span(),"Only straight-line bindings and expressions are supported before super(...)"); }
                                before_super.push(lower.stmt(stmt,depth+1)?);
                            }
                            lower.err(m.span,"Derived constructor requires a direct super(...)")
                        } else {
                            let mut body = lower.list(&body.statements, depth + 1)?;
                            lower.hoist_vars(&mut body,&params,pos);
                            Ok((params,body))
                        }
                    })?;
                    ctor = Some((params, body));
                }
                js::ClassElement::PropertyDefinition(p) => {
                    if is_static {
                        static_accessors.remove(&key);
                    }
                    let value = self
                        .in_function(|lower| {
                            lower.control.class_receiver = true;
                            lower.control.super_site = parent;
                            lower.control.static_super = is_static;
                            p.value.as_ref().map(|v| lower.expr(v, depth + 1)).transpose()
                        })?
                        .unwrap_or_else(|| name(pos, "undefined"));
                    let k = if computed { name(pos, &key) } else { expr(pos, E::Literal(key.into())) };
                    let target = expr(pos, E::Member(Box::new(name(pos, "#receiver")), Box::new(k)));
                    (if is_static { &mut static_fields } else { &mut fields }).push(Stmt {
                        at: pos,
                        kind: S::Expr(expr(pos, E::Assign(Box::new(target), "=".into(), Box::new(value)))),
                    });
                }
                _ => unreachable!(),
            }
        }
        let (params, body) = ctor.unwrap_or_else(|| {
            let arity = parent.map_or(0, |p| self.class_defs[&p].factory.params.len());
            ((0..arity).map(|i| format!("#forward:{i}")).collect(), Vec::new())
        });
        if !accessors.is_empty() {
            // Fields are own data definitions, not assignments through a base setter.
            for stmt in &mut fields {
                let S::Expr(e) = &mut stmt.kind else { unreachable!() };
                let E::Assign(target, _, value) = &e.kind else { unreachable!() };
                let E::Member(recv, k) = &target.kind else { unreachable!() };
                let at = e.at;
                let yes = || expr(at, E::Literal(true.into()));
                let desc = expr(
                    at,
                    E::Object(vec![
                        ("value".into(), *value.clone()),
                        ("enumerable".into(), yes()),
                        ("configurable".into(), yes()),
                        ("writable".into(), yes()),
                    ]),
                );
                let define =
                    expr(at, E::Member(Box::new(name(at, "Object")), Box::new(expr(at, E::Literal("defineProperty".into())))));
                e.kind = E::Call(Box::new(define), vec![*recv.clone(), *k.clone(), desc]);
            }
        }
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
            let call = expr(
                at,
                E::Call(Box::new(function(at, params.clone(), body.clone())), args.iter().map(|p| name(at, p)).collect()),
            );
            factory.push(bind(at, "#result", call));
            factory.push(constructor_result(at, false));
        }
        let field_fn = function(at, vec!["#receiver".into()], fields);
        let mut init = before_super;
        if control_flow {
            let base = parent.unwrap();
            let params: Vec<_> = (0..self.class_defs[&base].factory.params.len()).map(|i| format!("#forward:{i}")).collect();
            let forwarded = std::iter::once(name(at, "#seed")).chain(params.iter().map(|p| name(at, p))).collect();
            let make = expr(at, E::Call(Box::new(name(at, &format!("#init:{base}"))), forwarded));
            let set = expr(at, E::Assign(Box::new(name(at, "#cell")), "=".into(), Box::new(name(at, "#made"))));
            let super_fn = function(
                at,
                params,
                vec![
                    bind(at, "#made", make),
                    Stmt { at, kind: S::Expr(expr(at, E::Unary("#super-once".into(), Box::new(name(at, "#cell"))))) },
                    Stmt { at, kind: S::Expr(set) },
                    Stmt { at, kind: S::Expr(expr(at, E::Call(Box::new(name(at, &field_slot)), vec![name(at, "#cell")]))) },
                    Stmt { at, kind: S::Return(Some(name(at, "#cell"))) },
                ],
            );
            init.push(Stmt { at, kind: S::Bind(vec![("#cell".into(), false, None), ("#super".into(), true, Some(super_fn))]) });
        } else {
            let receiver = if let Some(site) = parent {
                let mut args = vec![name(at, "#seed")];
                args.extend(super_args.unwrap_or_else(|| params.iter().map(|p| name(at, p)).collect()));
                expr(at, E::Call(Box::new(name(at, &format!("#init:{site}"))), args))
            } else {
                name(at, "#seed")
            };
            init.push(bind(at, "#receiver", receiver));
            init.push(Stmt {
                at,
                kind: S::Expr(expr(at, E::Call(Box::new(name(at, &field_slot)), vec![name(at, "#receiver")]))),
            });
        }
        let call = expr(at, E::Call(Box::new(function(at, vec![], body)), vec![]));
        init.push(bind(at, "#result", call));
        if control_flow {
            let test = expr(at, E::Unary("#derived-result".into(), Box::new(name(at, "#result"))));
            init.push(Stmt {
                at,
                kind: S::Return(Some(expr(
                    at,
                    E::Conditional(Box::new(test), Box::new(name(at, "#result")), Box::new(name(at, "#derived-this"))),
                ))),
            });
        } else {
            init.push(constructor_result(at, parent.is_some()));
        }
        let init_fn = function(at, std::iter::once("#seed".into()).chain(params).collect(), init);
        let forwarded = std::iter::once(name(at, "#receiver")).chain(args.iter().map(|p| name(at, p))).collect();
        if parent.is_some() {
            factory.push(Stmt { at, kind: S::Return(Some(expr(at, E::Call(Box::new(name(at, &init_slot)), forwarded)))) });
        }
        let factory = function(at, args, factory);
        let fail = Stmt { at, kind: S::Throw(expr(at, E::Literal("Class requires new".into()))) };
        let marker = function(at, vec![], vec![fail]);
        let (E::Function(make), E::Function(tag)) = (&factory.kind, &marker.kind) else { unreachable!() };
        let (E::Function(init), E::Function(fields)) = (&init_fn.kind, &field_fn.kind) else { unreachable!() };
        if !accessors.is_empty() {
            let entries = accessors
                .iter()
                .flat_map(|(key, pair)| {
                    pair.iter().map(|(slot, _)| (slot[10..].parse().expect("accessor site"), key.clone(), name(at, slot)))
                })
                .collect();
            bindings.push((
                format!("#holder:{at}"),
                true,
                Some(expr(at, E::Unary("#hide-accessors".into(), Box::new(accessor_record(at, entries))))),
            ));
        }
        let mut adapters: BTreeMap<String, Vec<Arc<Function>>> = BTreeMap::new();
        let mut static_entries = Vec::new();
        for (key, pair) in &static_accessors {
            for (slot, body) in pair {
                let mut args = vec![name(at, &format!("#decl:{at}"))];
                let mut params = vec!["this".into()];
                if body.params.len() == 2 {
                    params.push("#value".into());
                    args.push(name(at, "#value"));
                }
                let call = expr(at, E::Call(Box::new(name(at, slot)), args));
                let adapter = function(at, params, vec![Stmt { at, kind: S::Return(Some(call)) }]);
                let E::Function(f) = &adapter.kind else { unreachable!() };
                if key.starts_with("#key:") {
                    self.computed_methods.dynamic_accessors.push(f.clone());
                } else {
                    self.getters.push((key.clone(), f.clone()));
                }
                adapters.entry(key.clone()).or_default().push(f.clone());
                static_entries.push((slot[10..].parse().expect("accessor site"), key.clone(), adapter));
            }
        }
        self.class_defs.insert(
            at,
            ClassDef {
                static_accessors,
                adapters,
                accessors,
                keys,
                static_storage,
                static_methods,
                parent,
                init: init.clone(),
                fields: fields.clone(),
                name: class.into(),
                methods,
                factory: make.clone(),
                marker: tag.clone(),
            },
        );
        bindings.push((format!("#new:{class}"), true, Some(factory)));
        bindings.push((class.into(), true, Some(marker)));
        bindings.push((format!("#class:{class}"), true, Some(name(at, class))));
        bindings.push((format!("#decl:{at}"), true, Some(name(at, class))));
        bindings.push((field_slot, true, Some(field_fn)));
        bindings.push((init_slot, true, Some(init_fn)));
        if static_storage {
            let store = if static_entries.is_empty() { expr(at, E::Object(vec![])) } else { accessor_record(at, static_entries) };
            bindings.push((format!("#static:{at}"), true, Some(store)));
        }
        if !static_fields.is_empty() {
            let f = function(at, vec!["#receiver".into()], static_fields);
            bindings.push((format!("#initialized:{at}"), true, Some(expr(at, E::Call(Box::new(f), vec![name(at, class)])))));
        }
        Ok(S::Bind(bindings))
    }

    pub(super) fn class_expression(&mut self, c: &js::Class<'_>, depth: usize) -> Result<E, Diagnostic> {
        let at = c.span.start as usize;
        let local = c.id.as_ref().map(|id| id.name.to_string()).unwrap_or_else(|| format!("#anonymous:{at}"));
        let known = self.class_names.contains(&local);
        let kind = self.class_declaration(c, depth)?;
        if !known {
            self.class_names.remove(&local);
        }
        let mut body = Vec::new();
        append(&mut body, Stmt { at, kind });
        body.push(Stmt { at, kind: S::Return(Some(name(at, &format!("#decl:{at}")))) });
        let make = function(at, vec![], body);
        Ok(E::Call(Box::new(make), vec![]))
    }
}

fn constructor_result(at: usize, derived: bool) -> Stmt {
    let check = if derived { "#derived-result" } else { "#object-result" };
    let object = expr(at, E::Unary(check.into(), Box::new(name(at, "#result"))));
    Stmt {
        at,
        kind: S::Return(Some(expr(
            at,
            E::Conditional(Box::new(object), Box::new(name(at, "#result")), Box::new(name(at, "#receiver"))),
        ))),
    }
}