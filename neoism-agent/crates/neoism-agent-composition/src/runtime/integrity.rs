//! Integrity belongs to a heap identity, never to a copy of a value or its contents.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum Level { Closed, Sealed, Frozen }
use Level::*;
pub(super) type Heap = BTreeMap<String, BTreeMap<usize, Level>>;
pub(super) const ENTRY: usize = 192;

fn key(v: &V) -> Option<(&str, usize)> {
    use web_url::ParamsId::*;
    Some(match v {
        V::Object(i) | V::GetterRecord(i) => ("object", *i), V::Array(i) => ("array", *i),
        V::Date(d) => ("date", d.identity()), V::RegExp(i) => ("regexp", *i),
        V::Collection(i) => ("collection", *i), V::CollectionIterator(i) => ("cursor", *i),
        V::Promise(i) => ("promise", *i), V::Generator(i) => ("generator", *i),
        V::Function(_, _, i) => ("closure", *i), V::ScriptError(i) => ("error", *i),
        V::ByteCodec(i) => ("codec", *i), V::ArrayBuffer(i) => ("buffer", *i), V::Url(i) => ("url", *i),
        V::SearchParams(Owned(i)) => ("params", *i), V::SearchParams(Linked(i)) => ("linked", *i), V::SearchParams(Headers(i)) => ("headers", *i),
        V::Resolver {slot, reject} => (if *reject {"reject"} else {"resolve"}, *slot),
        V::Builtin(name) if builtin(name) => (name, 0),
        _ => return None,
    })
}

pub(super) fn builtin(name: &str) -> bool {
    matches!(name,"Object"|"Array"|"JSON"|"Math"|"console"|"Number"|"String"|"Boolean"|"BigInt"|"Map"|"Set"|"WeakMap"|"WeakSet"|"Symbol"|"Promise"|"RegExp"|"Date"|"ArrayBuffer"|"Uint8Array"|"Buffer"|"URL"|"URLSearchParams"|"Headers"|"TextEncoder"|"TextDecoder") || crate::members::error_constructor(name) || crate::members::Wide::named(name).is_some() || native_function(name)
}
fn native_function(name: &str) -> bool {
    matches!(name,"structuredClone"|"isNaN"|"isFinite"|"encodeURI"|"decodeURI"|"encodeURIComponent"|"decodeURIComponent"|"atob"|"btoa"|"require") || name.split_once('.').is_some_and(|(base, member)| member != "BYTES_PER_ELEMENT" && crate::members::builtin_member(base,member))
}

impl State {
    pub(super) fn level(&self, kind: &str, id: usize) -> Option<Level> { self.integrity.get(kind)?.get(&id).copied() }
    pub(super) fn check_write(&self, kind: &str, id: usize, key: &str, present: bool) -> R<()> {
        if kind == "object" && present && !self.attrs(id,key).writable { return Err(readonly(key)); }
        match self.level(kind,id) {
            Some(Frozen) if present => Err(readonly(key)),
            Some(_) if !present => Err(closed(key)),
            _ => Ok(()),
        }
    }
    pub(super) fn check_delete(&self, kind: &str, id: usize, key: &str) -> R<()> {
        if self.level(kind,id) >= Some(Sealed) { Err(denied(format!("Cannot delete property '{key}'."))) } else { Ok(()) }
    }
    pub(super) fn delete_property(&mut self, id: usize, key: &str) -> R<()> {
        if self.objects[id].contains_key(key) {
            if !self.attrs(id,key).configurable { return Err(denied(format!("Cannot delete property '{key}'."))); }
            self.check_delete("object", id, key)?;
            self.clear_attrs(id,key);
            self.objects[id].remove(key);
            if let Some(order)=self.literal_order.get_mut(&id){order.retain(|k|k!=key);}
            if let Some(names) = self.getters.get_mut(&id) { names.remove(key); }
        }
        Ok(())
    }
    // PsychoScript's native array methods check net growth, not individual moved slots.
    pub(super) fn check_array_method(&self, id: usize, growth: Option<i64>) -> R<()> {
        let Some(level) = self.level("array",id) else { return Ok(()) };
        let n = self.arrays[id].len();
        if growth.unwrap_or(0) > 0 { return Err(closed(&n.to_string())); }
        if growth.unwrap_or(0) < 0 && n > 0 { self.check_delete("array",id,&(n-1).to_string())?; }
        if level == Frozen && (n > 0 || growth.is_some()) { return Err(readonly(if n>0 {"0"} else {"length"})); }
        Ok(())
    }
}
fn denied(message: String) -> Fault { fault("type", message, usize::MAX, false) }
fn readonly(key: &str) -> Fault { denied(format!("Cannot assign to read only property '{key}'.")) }
fn closed(key: &str) -> Fault { denied(format!("Cannot add property {key}, object is not extensible.")) }

impl Engine {
    pub(super) fn integrity(&self, op: &str, v: V) -> R<V> {
        let query = op.starts_with("Object.is");
        // Class statics commit through a record reference, including references
        // captured before a pause. Use that same identity for the constructor.
        let store = if matches!(v,V::Function(..)) { self.static_store(&v) } else { None };
        let Some((kind,id)) = store.map(|id| ("object",id)).or_else(|| key(&v)) else {
            // Host namespace references (including callable leaves) are not ordinary objects.
            if matches!(v,V::Method(..) | V::Builtin(_)) { return Err(fault("unsupported","Integrity is unavailable on this callable",usize::MAX,false)); }
            return Ok(if query { V::Bool(op != "Object.isExtensible") } else { v });
        };
        let mut s = self.state.lock().unwrap();
        let old = s.level(kind,id);
        if !query {
            let level = match op { "Object.freeze"=>Frozen, "Object.seal"=>Sealed, _=>Closed };
            if old < Some(level) {
                if old.is_none() { self.admit(&mut s,ENTRY+kind.len())?; }
                s.integrity.entry(kind.to_owned()).or_default().insert(id,level);
            }
            return Ok(v);
        }
        if op == "Object.isExtensible" { return Ok(V::Bool(old.is_none())); }
        let Some(level) = old else { return Ok(V::Bool(false)) };
        let frozen = op == "Object.isFrozen";
        if level == Frozen || (!frozen && level == Sealed) { return Ok(V::Bool(true)); }
        // Test remaining configurable / writable own slots without reading getters.
        let result = match v {
            V::Object(_) | V::GetterRecord(_) => {
                let fields = s.objects[id].len();
                let symbols = s.iterator_methods.contains_key(&id) || s.async_iterator_methods.contains_key(&id) || s.symbol_records.contains_key(&id);
                self.charge_steps(&mut s,0,0,fields as u64)?;
                !symbols && s.objects[id].keys().all(|k| { let a=s.attrs(id,k); !a.configurable && (!frozen || !a.writable || s.getters.get(&id).is_some_and(|g| g.contains(k))) })
            }
            V::Array(_) if frozen => false, // length remains writable
            V::Array(_) => if s.holes.contains_key(&id) {
                let len = s.arrays[id].len(); self.charge_steps(&mut s,0,0,len as u64)?;
                s.holes[&id].iter().all(|hole| *hole)
            } else { s.arrays[id].is_empty() },
            V::ByteCodec(_) => s.byte_codecs.elements(id).unwrap_or(0) == 0,
            V::ScriptError(_) => false,
            V::Function(..) if store.is_some() => level == Sealed && s.objects[id].is_empty(),
            V::Function(..) | V::Resolver {..} => level == Sealed,
            V::Builtin(name) => level == Sealed && native_function(&name),
            _ => true, // internal slots aren't own writable properties
        };
        Ok(V::Bool(result))
    }
}