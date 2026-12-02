use super::*;

// Instance -> (source declaration, lexical environment of that declaration).
pub(super) type Instances = BTreeMap<usize, (usize, usize)>;

pub(super) fn method(f: &Function) -> bool {
    matches!(f.body.first().map(|s| &s.kind), Some(S::Bind(bindings)) if matches!(bindings.as_slice(), [(slot, true, None)] if slot == "#method"))
}

impl Engine {
    // Parent sites are immutable source metadata; only the script declaration
    // environment varies between executions of a declaration (e.g. a factory).
    fn class_chain<'a>(&'a self, s: &'a State, mut link: Option<(usize,usize)>) -> impl Iterator<Item=(usize,usize)> + 'a {
        std::iter::from_fn(move || {
            let (site, env) = link.take()?;
            let class = self.class_defs.get(&site)?;
            if let Some(parent) = class.parent {
                if let Some((V::Function(_, home, _), true)) = s.envs.get(env)?.vars.get(&format!("#parent:{site}")) {
                    link = Some((parent,*home));
                }
            }
            Some((site,env))
        })
    }

    pub(super) fn inherited(&self, s: &State, id: usize, key: &str) -> Option<V> {
        self.lookup_chain(s,s.instances.get(&id).copied(),key)
    }

    fn lookup_chain(&self,s:&State,link:Option<(usize,usize)>,key:&str)->Option<V>{
        self.class_chain(s,link).find_map(|(site, env)| {
            let (slot,_) = self.class_defs.get(&site)?.methods.get(key)?;
            s.envs.get(env)?.vars.get(slot).map(|(v,_)| v.clone())
        })
    }

    pub(super) fn class_operator(&self, op: &str, a: V, b: V) -> R<V> {
        let V::Function(f, env, id) = &b else { return Err(fault("type","Expected script class",usize::MAX,false)); };
        let Some(site) = f.body.first().map(|stmt| stmt.at) else { return Err(fault("type","Expected script class",usize::MAX,false)); };
        let s = self.state.lock().unwrap();
        if !self.class_defs.contains_key(&site) || !matches!(s.envs.get(*env).and_then(|e|e.vars.get(&format!("#decl:{site}"))),Some((V::Function(_,home,n),true)) if home==env && n==id) {
            return Err(fault("type","Expected script class",usize::MAX,false));
        }
        if op == "#extends" {
            return if equal(&a,&b) { Ok(b) } else { Err(fault("type","Base binding is not the declared script class",site,false)) };
        }
        if let Some(key) = op.strip_prefix("#super-method:") {
            if blocked(key) { return Err(fault("security","Prototype access is forbidden",site,false)); }
            let value = self.lookup_chain(&s,Some((site,*env)),key);
            drop(s);
            // Undefined still evaluates call arguments before the normal non-callable error.
            let Some(V::Function(f,home,id)) = value else { return Ok(V::Undefined); };
            return Ok(V::Function(f,self.receiver_env(home,a)?,id));
        }
        let link = match a { V::Object(id) => s.instances.get(&id).copied(), _ => None };
        let found = self.class_chain(&s,link).any(|class|class==(site,*env));
        Ok(V::Bool(found))
    }
    pub(super) fn class_instance(&self, site: usize, env: usize) -> R<V> {
        if !self.class_defs.contains_key(&site) { return Err(fault("checkpoint", "Invalid class site", site, true)); }
        self.reserve(128)?;
        let V::Object(id) = self.object(BTreeMap::new())? else { unreachable!() };
        let mut state = self.state.lock().unwrap();
        let declaration = state.envs[env].parent.ok_or_else(|| fault("checkpoint", "Missing class scope", site, true))?;
        state.instances.insert(id, (site, declaration));
        state.envs[env].vars.insert("#instance".into(), (V::Object(id), true));
        Ok(V::Object(id))
    }

    pub(super) fn class_lookup(&self, id: usize, key: &str) -> R<V> {
        let s = self.state.lock().unwrap();
        if let Some(value) = s.objects[id].get(key) { return Ok(value.clone()); }
        let inherited = self.inherited(&s,id,key);
        Ok(inherited.unwrap_or(V::Undefined))
    }
    pub(super) fn receiver_env(&self, captured: usize, receiver: V) -> R<usize> {
        let env = self.env(captured)?;
        self.bind(env, "#receiver", receiver, true)?;
        Ok(env)
    }

    // Resolve before arguments run; extracting the member returns the shared closure.
    pub(super) fn class_member(&self, receiver: V, key: String, callee: bool) -> R<V> {
        if !callee || !matches!(receiver, V::Object(_) | V::GetterRecord(_)) {
            return self.member(receiver, key);
        }
        let value = self.member(receiver.clone(), key)?;
        if let V::Function(f, captured, id) = value {
            let env = if method(&f) { self.receiver_env(captured, receiver)? } else { captured };
            return Ok(V::Function(f, env, id));
        }
        Ok(value)
    }
}