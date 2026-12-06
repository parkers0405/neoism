//! Callable defaults without exposing or installing native prototype objects.
use super::*;

pub(super) const SELF: &str = "#iterator-self";

pub(super) fn symbol_name(v: &V) -> Option<&'static str> {
    Some(match v {
        V::IteratorSymbol => "Symbol.iterator",
        V::AsyncIteratorSymbol => "Symbol.asyncIterator",
        V::ToPrimitiveSymbol => "Symbol.toPrimitive",
        V::ToStringTagSymbol => "Symbol.toStringTag",
        _ => return None,
    })
}

pub(super) fn record_method(k: &str) -> bool {
    matches!(k, "hasOwnProperty" | "isPrototypeOf" | "propertyIsEnumerable" | "toLocaleString" | "toString" | "valueOf")
}

impl State {
    pub(super) fn default_record_method(&self, id: usize, key: &str) -> bool {
        record_method(key) && !self.caught_errors.contains(&id) && !self.instances.contains_key(&id)
            && !prototype::chain(&self.prototypes,id).any(|p| self.null_prototypes.contains(&p))
    }
}

impl Engine {
    /// Only native receivers use these defaults. Script records consult typed slots.
    pub(super) fn well_known_member(&self, receiver: &V, key: &V, callee: bool) -> R<Option<V>> {
        if !matches!(key, V::ToPrimitiveSymbol | V::ToStringTagSymbol) { return Ok(None); }
        if matches!(receiver,V::Object(_) | V::GetterRecord(_)) {return Ok(None);}
        Ok(Some(if symbol_name(receiver).is_none() { V::Undefined }
            else if matches!(key, V::ToStringTagSymbol) { self.string("Symbol".into())? }
            else if callee { self.reserve(64)?; V::Method(Box::new(receiver.clone()),"valueOf".into()) }
            else { V::Builtin("#unbound-symbol-primitive".into()) }))
    }

    pub(super) fn record_intrinsic(&self, id: usize, key: &str, arg: &V) -> R<V> {
        match key {
            "toString" => self.string("[object Object]".into()),
            "valueOf" => Ok(self.state.lock().unwrap().record_handle(id)),
            "isPrototypeOf" => {
                let (V::Object(child) | V::GetterRecord(child)) = arg else { return Ok(V::Bool(false)); };
                let s = self.state.lock().unwrap();
                let found=prototype::chain(&s.prototypes,*child).skip(1).any(|p| p==id);
                Ok(V::Bool(found))
            }
            "hasOwnProperty" | "propertyIsEnumerable" => {
                let own = key=="hasOwnProperty";
                if let Some(sym) = getters::symbol(arg) {
                    let s=self.state.lock().unwrap();
                    let k=getters::symbol_name(sym);
                    let stored=s.symbol_records.get(&id).is_some_and(|p| s.objects[*p].contains_key(k) && (own || s.enumerable(*p,k)));
                    let slot=match sym {getters::Symbol::Iterator=>s.iterator_methods.get(&id),getters::Symbol::AsyncIterator=>s.async_iterator_methods.get(&id),_=>None};
                    return Ok(V::Bool(stored || slot.is_some_and(|slot|own || slot.at!=lower::ARGUMENTS_FACTORY)));
                }
                if symbol_name(arg).is_some() { return Ok(V::Bool(false)); }
                let k=self.text(arg)?;
                let s=self.state.lock().unwrap();
                Ok(V::Bool(s.objects[id].contains_key(&k) && (own || s.enumerable(id,&k))))
            }
            _ => Err(fault("type","Invalid record intrinsic",0,false)),
        }
    }
}