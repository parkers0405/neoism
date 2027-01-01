use super::*;
use std::collections::BTreeSet;

// Instance -> (source declaration, lexical environment of that declaration).
pub(super) type Instances = BTreeMap<usize, (usize, usize)>;

fn resolved_key<'a>(scopes: &'a [Env], mut env: usize, slot: &str) -> Option<&'a str> {
    loop {
        let scope = scopes.get(env)?;
        if let Some((V::Str(k), true)) = scope.vars.get(slot) {
            return Some(k.as_str());
        }
        env = scope.parent.filter(|p| *p < env)?;
    }
}

// Reconstruct computed descriptor names and both halves from reparsed definitions
// and their lexical bindings. A snapshot cannot select the callback by name alone.
pub(super) fn valid_holder(
    class: &lower::ClassDef,
    env: usize,
    scopes: &[Env],
    obj: &BTreeMap<String, V>,
    is_static: bool,
    ids: usize,
) -> bool {
    let lookup = |key: &str| {
        let mut i = env;
        loop {
            let e = scopes.get(i)?;
            if let Some((v, true)) = e.vars.get(key) {
                return Some((i, v));
            }
            i = e.parent.filter(|p| *p < i)?;
        }
    };
    let table = if is_static { &class.static_accessors } else { &class.accessors };
    let eq = |a: &Arc<Function>, b: &Arc<Function>| {
        bounded_json(a, MAX_CHECKPOINT_BYTES).ok().is_some_and(|x| bounded_json(b, x.len()) == Ok(x))
    };
    let mut plan = BTreeMap::new();
    let mut names = BTreeSet::new();
    for (k, pair) in table {
        let key = if k.starts_with("#key:") {
            let Some((_, V::Str(value))) = lookup(k) else {
                return false;
            };
            value.as_str()
        } else {
            k
        };
        if blocked(key) {
            return false;
        }
        names.insert(key);
        for (index, (slot, f)) in pair.iter().enumerate() {
            let Some((home, V::Function(g, e, n))) = lookup(slot) else {
                return false;
            };
            if home != *e || *n >= ids || !eq(g, f) {
                return false;
            }
            let Some(pos) = slot.strip_prefix("#accessor:").and_then(|s| s.parse::<usize>().ok()) else {
                return false;
            };
            let tuple = if is_static { (pos, env, None, &class.adapters[k][index]) } else { (pos, home, Some(*n), f) };
            let entry = plan.entry((key, f.params.len() == 2)).or_insert(tuple);
            if entry.0 < pos {
                *entry = tuple;
            }
        }
    }
    if !is_static && obj.len() != names.len() {
        return false;
    }
    names.iter().all(|key| {
        obj.get(*key).is_some_and(|slot| {
            [false, true].into_iter().all(|write| match (plan.get(&(*key, write)), getters::callback(slot, write)) {
                (None, None) => true,
                (Some((_, home, id, f)), Some((g, e, n))) => *home == e && id.is_none_or(|id| id == n) && n < ids && eq(f, g),
                _ => false,
            })
        })
    })
}

pub(super) fn method(f: &Function) -> bool {
    matches!(f.body.first().map(|s| &s.kind), Some(S::Bind(bindings)) if matches!(bindings.as_slice(), [(slot, true, None)] if slot == "#method"))
}

impl Engine {
    pub(super) fn hide_accessors(&self, v: V) -> R<V> {
        let V::GetterRecord(id) = v else {
            return Err(fault("checkpoint", "Invalid class descriptor holder", 0, true));
        };
        let mut s = self.state.lock().unwrap();
        let keys = s.getters.get(&id).ok_or_else(|| fault("checkpoint", "Missing class accessors", 0, true))?;
        let cost = keys.iter().map(|k| k.len() + 256).sum();
        self.admit(&mut s, cost)?;
        for key in s.getters[&id].clone() {
            s.hide_accessor(id, key);
        }
        Ok(v)
    }
    pub(super) fn class_site(&self, s: &State, v: &V) -> Option<(usize, usize)> {
        let V::Function(f, env, id) = v else { return None };
        let site = f.body.first()?.at;
        let (V::Function(_, owner, n), true) = s.envs.get(*env)?.vars.get(&format!("#decl:{site}"))? else { return None };
        (*owner == *env && n == id && self.class_defs.contains_key(&site)).then_some((site, *env))
    }

    pub(super) fn class_factory(&self, v: &V) -> Option<V> {
        let s = self.state.lock().unwrap();
        let (site, env) = self.class_site(&s, v)?;
        let (factory @ V::Function(_, _, _), true) = s.envs[env].vars.get(&format!("#new:{}", self.class_defs[&site].name))?
        else {
            return None;
        };
        Some(factory.clone())
    }
    // Parent sites are immutable source metadata; only the script declaration
    // environment varies between executions of a declaration (e.g. a factory).
    fn class_chain<'a>(&'a self, s: &'a State, mut link: Option<(usize, usize)>) -> impl Iterator<Item = (usize, usize)> + 'a {
        std::iter::from_fn(move || {
            let (site, env) = link.take()?;
            let class = self.class_defs.get(&site)?;
            if let Some(parent) = class.parent {
                if let Some((V::Function(_, home, _), true)) = s.envs.get(env)?.vars.get(&format!("#parent:{site}")) {
                    link = Some((parent, *home));
                }
            }
            Some((site, env))
        })
    }

    pub(super) fn inherited(&self, s: &State, id: usize, key: &str) -> Option<V> {
        self.lookup_chain(s, s.instances.get(&id).copied(), key)
    }

    fn lookup_chain(&self, s: &State, link: Option<(usize, usize)>, key: &str) -> Option<V> {
        self.class_chain(s, link).find_map(|(site, env)| {
            let def = self.class_defs.get(&site)?;
            let (slot, _) = self.method_slot(s, env, def, &def.methods, key)?;
            s.envs.get(env)?.vars.get(slot).map(|(v, _)| v.clone())
        })
    }

    fn method_slot<'a>(
        &self,
        s: &State,
        env: usize,
        def: &lower::ClassDef,
        methods: &'a BTreeMap<String, (String, Arc<Function>)>,
        key: &str,
    ) -> Option<&'a (String, Arc<Function>)> {
        if def.keys.is_empty() {
            return methods.get(key);
        }
        methods
            .iter()
            .filter(|(k, _)| {
                if def.keys.contains(*k) {
                    matches!(s.envs[env].vars.get(*k),Some((V::Str(actual),true)) if actual.as_str()==key)
                } else {
                    k.as_str() == key
                }
            })
            .map(|(_, v)| v)
            .max_by_key(|(_, f)| f.body.first().map(|s| s.at))
    }

    pub(super) fn static_store(&self, v: &V) -> Option<usize> {
        let s = self.state.lock().unwrap();
        let (site, env) = self.class_site(&s, v)?;
        match s.envs[env].vars.get(&format!("#static:{site}"))? {
            (V::Object(id) | V::GetterRecord(id), true) => Some(*id),
            _ => None,
        }
    }

    pub(super) fn accessor_base(&self, base: &V, key: &str) -> V {
        if let Some(id) = self.static_store(base) {
            if self.is_accessor(id, key) {
                return V::GetterRecord(id);
            }
        }
        base.clone()
    }

    pub(super) fn static_value(&self, receiver: &V, key: &str) -> Option<V> {
        let s = self.state.lock().unwrap();
        let link = self.class_site(&s, receiver)?;
        let value = self.class_chain(&s, Some(link)).find_map(|(site, env)| {
            let def = &self.class_defs[&site];
            if let Some((V::Object(id) | V::GetterRecord(id), true)) = s.envs[env].vars.get(&format!("#static:{site}")) {
                if let Some(v) = s.objects[*id].get(key) {
                    return Some(if s.getters.get(id).is_some_and(|ks| ks.contains(key)) { V::Undefined } else { v.clone() });
                }
            }
            let (slot, _) = self.method_slot(&s, env, def, &def.static_methods, key)?;
            s.envs[env].vars.get(slot).map(|(v, _)| v.clone())
        });
        Some(value.unwrap_or(V::Undefined))
    }

    pub(super) fn class_operator(&self, op: &str, a: V, b: V) -> R<V> {
        if op == "#bind-method" {
            return match a {
                V::Function(f, home, id) if method(&f) => Ok(V::Function(f, self.receiver_env(home, b)?, id)),
                v => Ok(v),
            };
        }
        let V::Function(f, env, id) = &b else {
            return Err(fault("type", "Expected script class", usize::MAX, false));
        };
        let Some(site) = f.body.first().map(|stmt| stmt.at) else {
            return Err(fault("type", "Expected script class", usize::MAX, false));
        };
        let s = self.state.lock().unwrap();
        if !self.class_defs.contains_key(&site)
            || !matches!(s.envs.get(*env).and_then(|e|e.vars.get(&format!("#decl:{site}"))),Some((V::Function(_,home,n),true)) if home==env && n==id)
        {
            return Err(fault("type", "Expected script class", usize::MAX, false));
        }
        if op == "#extends" {
            return if equal(&a, &b) {
                Ok(b)
            } else {
                Err(fault("type", "Base binding is not the declared script class", site, false))
            };
        }
        if let Some(kind) = op.strip_prefix("#lookup:") {
            let V::Str(key) = a else {
                return Err(fault("type", "Expected class key", site, false));
            };
            if blocked(&key) {
                return Err(fault("security", "Prototype access is forbidden", site, false));
            }
            let static_member = kind.starts_with("static:");
            let write = kind.ends_with(":set");
            if kind.ends_with(":value") {
                if !static_member {
                    return Ok(self.lookup_chain(&s, Some((site, *env)), &key).unwrap_or(V::Undefined));
                }
                drop(s);
                return Ok(self.static_value(&b, &key).unwrap_or(V::Undefined));
            }
            let class = &self.class_defs[&site];
            let table = if static_member { &class.static_accessors } else { &class.accessors };
            let mut best = None;
            for (k, pair) in table {
                let actual = if k.starts_with("#key:") { resolved_key(&s.envs, *env, k) } else { Some(k.as_str()) };
                if actual != Some(key.as_str()) {
                    continue;
                }
                for (slot, f) in pair {
                    if (f.params.len() == 2) != write {
                        continue;
                    }
                    let pos = slot[10..].parse::<usize>().unwrap();
                    if best.is_none_or(|(previous, _)| pos > previous) {
                        best = Some((pos, slot));
                    }
                }
            }
            let slot = best.map(|(_, k)| k);
            drop(s);
            return match slot {
                Some(k) => self.get(*env, k),
                None => Ok(V::Undefined),
            };
        }
        if let Some(key) = op.strip_prefix("#super-method:") {
            if blocked(key) {
                return Err(fault("security", "Prototype access is forbidden", site, false));
            }
            let value = self.lookup_chain(&s, Some((site, *env)), key);
            drop(s);
            // Undefined still evaluates call arguments before the normal non-callable error.
            let Some(V::Function(f, home, id)) = value else {
                return Ok(V::Undefined);
            };
            return Ok(V::Function(f, self.receiver_env(home, a)?, id));
        }
        let link = match a {
            V::Object(id) => s.instances.get(&id).copied(),
            _ => None,
        };
        let found = self.class_chain(&s, link).any(|class| class == (site, *env));
        Ok(V::Bool(found))
    }
    pub(super) fn class_instance(&self, site: usize, env: usize) -> R<V> {
        if !self.class_defs.contains_key(&site) {
            return Err(fault("checkpoint", "Invalid class site", site, true));
        }
        self.reserve(128)?;
        let V::Object(id) = self.object(BTreeMap::new())? else { unreachable!() };
        let mut state = self.state.lock().unwrap();
        let declaration = state.envs[env].parent.ok_or_else(|| fault("checkpoint", "Missing class scope", site, true))?;
        if !self.class_defs[&site].accessors.is_empty() {
            let Some((V::GetterRecord(holder), true)) = state.envs[declaration].vars.get(&format!("#holder:{site}")) else {
                return Err(fault("checkpoint", "Missing class descriptors", site, true));
            };
            let holder = *holder;
            self.admit(&mut state, 128)?;
            state.prototypes.insert(id, holder);
        }
        state.instances.insert(id, (site, declaration));
        state.envs[env].vars.insert("#instance".into(), (V::Object(id), true));
        Ok(V::Object(id))
    }

    pub(super) fn class_lookup(&self, id: usize, key: &str) -> R<V> {
        let s = self.state.lock().unwrap();
        if let Some(holder) = prototype::owner(&s.prototypes, &s.objects, id, key) {
            return Ok(s.objects[holder][key].clone());
        }
        let inherited = self.inherited(&s, id, key);
        if inherited.is_none() && s.default_record_method(id,key) {
            drop(s);
            self.reserve(key.len()+16)?;
            return Ok(V::Builtin(format!("#record:{key}")));
        }
        Ok(inherited.unwrap_or(V::Undefined))
    }
    pub(super) fn receiver_env(&self, captured: usize, receiver: V) -> R<usize> {
        let env = self.env(captured)?;
        self.bind(env, "#receiver", receiver, true)?;
        Ok(env)
    }

    // Resolve before arguments run; extracting the member returns the shared closure.
    pub(super) fn class_member(&self, receiver: V, key: String, callee: bool) -> R<V> {
        if callee && key == "values" {
            if let V::ByteCodec(id) = receiver {
                return self.codec_member(id, key, true);
            }
        }
        if !callee && crate::members::iterator_helper(&key) && self.is_iterator_instance(&receiver) {
            self.reserve(key.len() + 24)?;
            return Ok(V::Builtin(format!("#iterator:unbound:{key}")));
        }
        if !callee
            && matches!(key.as_str(), "next" | "return")
            && matches!(&receiver, V::Object(_))
            && self.is_iterator_instance(&receiver)
        {
            let f = self.member(receiver, key.clone())?;
            if matches!(&f,V::Function(f,..) if f.body.first().is_some_and(|s| s.at > crate::SOURCE_BYTES)) {
                self.reserve(key.len() + 24)?;
                return Ok(V::Builtin(format!("#iterator:unbound:{key}")));
            }
            return Ok(f);
        }
        if !callee
            && (crate::members::uint8_walk(&key) || crate::members::uint8_bulk(&key))
            && matches!(&receiver,V::ByteCodec(id) if self.state.lock().unwrap().byte_codecs.is_uint8(*id))
        {
            self.reserve(key.len() + 24)?;
            return Ok(V::Builtin(format!("#uint8:{key}")));
        }
        if !callee || !matches!(receiver, V::Object(_) | V::GetterRecord(_) | V::Function(..)) {
            return self.member(receiver, key);
        }
        let value = self.member(receiver.clone(), key.clone())?;
        if matches!(receiver,V::Object(_) | V::GetterRecord(_)) {
            if let V::Builtin(n)=&value {
                if let Some(k)=n.strip_prefix("#record:").filter(|k| realm_surface::record_method(k)) {
                    self.reserve(k.len()+64)?;
                    return Ok(V::Method(Box::new(receiver),k.to_owned()));
                }
            }
        }
        if matches!(receiver, V::Function(..)) && matches!(&value, V::Builtin(n) if n.starts_with("#fn:")) {
            self.reserve(64)?;
            return Ok(V::Method(Box::new(receiver), key));
        }
        if let V::Function(f, captured, id) = value {
            let env = if method(&f) && self.bound_prefix(captured).is_none() {
                self.receiver_env(captured, receiver)?
            } else {
                captured
            };
            return Ok(V::Function(f, env, id));
        }
        Ok(value)
    }
}