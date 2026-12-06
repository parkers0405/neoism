//! Sync generator integration uses its existing next/return operations; no second
//! generator cursor, producer ownership or checkpoint format is introduced here.
use super::*;

impl Engine {
    pub(super) fn is_iterator_instance(&self, value: &V) -> bool {
        match value {
            V::CollectionIterator(_) => true,
            V::Generator(id) => self.state.lock().unwrap().generators.get(*id).is_some_and(|g| !g.is_async()),
            V::Object(id) => self.state.lock().unwrap().iterator_methods.get(id)
                .is_some_and(|s| lower::iterator_library().1.slots.contains_key(&s.at)),
            _ => false,
        }
    }

    pub(super) fn iterator_function(&self, receiver: V, op: &str) -> R<V> {
        if op == "from" {
            if let Some((f,_)) = self.state.lock().unwrap().envs[0].vars.get("#Iterator.from") { return Ok(f.clone()); }
        }
        let env = self.env(0)?;
        self.bind(env, "receiver", receiver, true)?;
        self.bind(env, "op", V::Str(Arc::new(op.into())), true)?;
        for name in ["alreadyIterator", "hasFactory", "openNative", "noReturn", "bindReceiver"] {
            self.bind(env, name, V::Builtin(format!("#iterator:{name}")), true)?;
        }
        for name in ["Iterator", "RangeError", "Symbol", "TypeError"] {
            self.bind(env, name, V::Builtin(name.into()), true)?;
        }
        self.reserve(64)?;
        let mut state = self.state.lock().unwrap();
        let id = state.function_ids;
        state.function_ids += 1;
        let f = V::Function(lower::iterator_library().0.clone(), env, id);
        if op == "from" {
            self.admit(&mut state, 128)?;
            state.envs[0].vars.insert("#Iterator.from".into(), (f.clone(), true));
        }
        Ok(f)
    }

    pub(super) fn iterator_primitive(&self, name: &str, first: V, second: Option<&V>, depth: usize) -> R<V> {
        use collection::Projection::{Entries, Values};
        match name {
            "#iterator:alreadyIterator" => Ok(V::Bool(self.is_iterator_instance(&first))),
            "#iterator:noReturn" => Ok(V::Bool(matches!(first, V::CollectionIterator(_)))),
            "#iterator:hasFactory" => Ok(V::Bool(self.script_factory(&first, false).is_some())),
            "#iterator:bindReceiver" => match first {
                V::Builtin(n) if matches!(n.as_str(), "#iterator:unbound:next" | "#iterator:unbound:return") => {
                    let receiver = second.cloned().unwrap_or(V::Undefined);
                    if !self.is_iterator_instance(&receiver) { return Err(fault("type", "Invalid iterator helper receiver", usize::MAX, false)); }
                    self.member(receiver, n.trim_start_matches("#iterator:unbound:").into())
                }
                V::Function(f, env, id) if classes::method(&f) => Ok(V::Function(f,
                    self.receiver_env(env, second.cloned().unwrap_or(V::Undefined))?, id)),
                _ => Ok(first),
            },
            "#iterator:openNative" => match first {
                V::Array(id) => self.array_iterator(id, Values, depth),
                V::ByteCodec(id) => self.bytes_iterator(id, Values, depth),
                V::SearchParams(id) => self.params_iterator(id, Entries, depth).map(V::CollectionIterator),
                V::Collection(id) => self.collection_default_iterator(id, depth).map(V::CollectionIterator),
                V::Object(_) | V::GetterRecord(_) | V::Generator(_) => Ok(V::Undefined),
                _ => Err(fault("type", "Iterator.from expects an iterable or iterator", usize::MAX, false)),
            },
            _ => Err(fault("type", "Invalid iterator operation", usize::MAX, false)),
        }
    }
}