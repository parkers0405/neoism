//! Adapt calls before activation creation. Binding captures VM values, not a
//! callable slot: even a malformed capture cannot substitute a tool for the body.
use super::*;

pub(super) enum Dispatch { Bound(V), Call(V, Vec<V>) }

pub(super) const REJECTION: &str = "The Function constructor is not supported; write the function inline.";

pub(super) fn helper(key: &str) -> bool { matches!(key, "call" | "apply" | "bind") }

// Read length once, then each indexed value once, through ordinary member
// expressions. Getter calls (including pauses) belong to the normal VM stack.
// No lookup of Array.from, push, a prototype helper, or a host callable.
fn array_like_adapter() -> Arc<Function> {
    static BODY: std::sync::OnceLock<Arc<Function>> = std::sync::OnceLock::new();
    BODY.get_or_init(|| {
        let expr = |kind| Expr { at: 0, kind };
        let stmt = |kind| Stmt { at: 0, kind };
        let name = |s: &str| expr(E::Name(s.into()));
        let member = |s: &str, k| expr(E::Member(Box::new(name(s)), Box::new(k)));
        let unary = |op: &str, x| expr(E::Unary(op.into(), Box::new(x)));
        let bind = |s: &str, x| stmt(S::Bind(vec![(s.into(), true, Some(x))]));
        let len = member("list", expr(E::Literal("length".into())));
        let index = || member("items", expr(E::Literal("length".into())));
        let more = expr(E::Binary("<".into(), Box::new(index()), Box::new(name("count"))));
        let append = expr(E::Assign(Box::new(member("items", index())), "=".into(), Box::new(member("list", index()))));
        let call = expr(E::SpreadCall(Box::new(unary("#script-call-target", name("target"))), vec![(true, name("items"))], None));
        Arc::new(Function { arguments: false, name: String::new(), params: vec!["target".into(), "list".into()], asynchronous: false, generator: false, parameter_patterns: None,
            body: vec![bind("count", unary("#argument-count", len)), bind("items", expr(E::Array(vec![]))), stmt(S::While(more, Box::new(stmt(S::Expr(append))))), stmt(S::Return(Some(call)))] })
    }).clone()
}

impl Engine {
    pub(super) fn function_type_error<T>(&self, message: &str) -> R<T> {
        let error = self.script_error("TypeError", &[self.string(message.into())?], 0)?;
        Err(self.thrown(error, usize::MAX)?)
    }
    pub(super) fn bound_prefix(&self, env: usize) -> Option<usize> {
        match self.state.lock().unwrap().envs.get(env)?.vars.get("#boundArgs")? {
            (V::Array(id), true) => Some(*id), _ => None,
        }
    }

    fn argument_snapshot(&self, id: usize) -> R<Vec<V>> {
        let mut s = self.state.lock().unwrap();
        let a = s.arrays.get(id).ok_or_else(|| fault("checkpoint", "Invalid argument array", 0, true))?;
        let bytes = a.iter().fold(a.len().saturating_mul(std::mem::size_of::<V>()), |n, v| n.saturating_add(literal_spread::owned_clone_bytes(v)));
        self.admit(&mut s, bytes)?;
        Ok(s.arrays[id].clone())
    }

    pub(super) fn bound_args(&self, env: usize, args: Vec<V>) -> R<Vec<V>> {
        let Some(id) = self.bound_prefix(env) else { return Ok(args); };
        let mut prefix = self.argument_snapshot(id)?;
        self.reserve((prefix.len().saturating_add(args.len())).saturating_mul(std::mem::size_of::<V>()))?;
        prefix.reserve_exact(args.len());
        prefix.extend(args);
        Ok(prefix)
    }

    pub(super) fn function_metadata(&self, f: &Function, env: usize, key: &str) -> R<V> {
        let state = self.state.lock().unwrap();
        if key == "name" {
            if let Some((v @ V::Str(_), true)) = state.envs[env].vars.get("#boundName") { return Ok(v.clone()); }
            drop(state);
            self.reserve(f.name.len())?;
            return self.string(f.name.clone());
        }
        let len = f.parameter_patterns.as_ref().map_or(f.params.len(), |p| p.items.iter().take_while(|item| !matches!(item, Pattern::Default(..))).count());
        let prefix = match state.envs[env].vars.get("#boundArgs") { Some((V::Array(id), true)) => state.arrays.get(*id).map_or(0, Vec::len), _ => 0 };
        Ok(V::Num(len.saturating_sub(prefix) as f64))
    }

    pub(super) fn prepare_function_helper(&self, callee: V, mut args: Vec<V>) -> R<Dispatch> {
        if let V::Method(r, k) = &callee {
            if let (V::Collection(id), Some(other @ (V::Object(_) | V::GetterRecord(_)))) = (r.as_ref(), args.first()) {
                if crate::members::set_operation(k) && self.state.lock().unwrap().collections.instance_of(*id, "Set") {
                    let env = self.env(0)?;
                    for name in ["RangeError", "TypeError"] {
                        self.bind(env, name, V::Builtin(name.into()), true)?;
                    }
                    for name in ["callback", "iterator", "native", "noReturn"] {
                        self.bind(env, name, V::Builtin(format!("#set:{name}")), true)?;
                    }
                    self.reserve(128)?;
                    let mut state = self.state.lock().unwrap();
                    let n = state.function_ids;
                    state.function_ids += 1;
                    return Ok(Dispatch::Call(V::Function(lower::set_like_library().clone(), env, n), vec![r.as_ref().clone(), other.clone(), V::Str(Arc::new(k.clone()))]));
                }
            }
            if matches!(r.as_ref(),V::Object(_) | V::GetterRecord(_)) && k=="toLocaleString" {
                let target=self.class_member(r.as_ref().clone(),"toString".into(),true)?;
                if !matches!(&target,V::Function(..)) && !matches!(&target,V::Method(_,k) if k=="toString") {
                    return self.function_type_error("Expected a script toString method");
                }
                return Ok(Dispatch::Call(target,Vec::new()));
            }
        }
        if !matches!(&callee, V::Method(r, k) if matches!(r.as_ref(), V::Function(..)) && helper(k)) { return Ok(Dispatch::Call(callee, args)); }
        let V::Method(target, key) = callee else { unreachable!() };
        let V::Function(f, home, id) = *target else { unreachable!() };
        let receiver = if args.is_empty() { V::Undefined } else { args.remove(0) };
        let bound = self.bound_prefix(home).is_some();
        let captured = if !bound && classes::method(&f) { self.receiver_env(home, receiver)? } else { home };
        if key == "bind" {
            let args = self.bound_args(home, args)?;
            let name = self.function_metadata(&f, home, "name")?;
            let V::Str(name) = name else { unreachable!() };
            self.reserve(name.len().saturating_add(6))?;
            let name = self.string(format!("bound {name}"))?;
            let env = self.env(captured)?;
            let prefix = self.array(args)?;
            self.bind(env, "#boundArgs", prefix, true)?;
            self.bind(env, "#boundName", name, true)?;
            self.reserve(64)?;
            let mut state = self.state.lock().unwrap();
            let id = state.function_ids;
            state.function_ids += 1;
            return Ok(Dispatch::Bound(V::Function(f, env, id)));
        }
        if key == "apply" {
            args = match args.first() {
                None | Some(V::Undefined | V::Null) => vec![],
                Some(V::Array(id)) => self.argument_snapshot(*id)?,
                Some(list @ (V::Object(_) | V::GetterRecord(_) | V::ByteCodec(_))) => {
                    self.reserve(64 + 2 * std::mem::size_of::<V>())?;
                    let mut s = self.state.lock().unwrap();
                    let n = s.function_ids;
                    s.function_ids += 1;
                    return Ok(Dispatch::Call(V::Function(array_like_adapter(), 0, n), vec![V::Function(f, captured, id), list.clone()]));
                }
                _ => return self.function_type_error("Function.prototype.apply expects an array-like argument list."),
            };
        }
        Ok(Dispatch::Call(V::Function(f, captured, id), args))
    }
}