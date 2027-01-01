//! Copy one consistent arena snapshot. Only inspect inert slots; no property
//! lookup, coercion, iterator dispatch, JSON boundary, or host invocation.
use super::*;
use std::collections::HashMap;

#[derive(Hash, PartialEq, Eq)]
enum Id { Array(usize), Object(usize), Date(date::Date), Regex(usize), Collection(usize), Bytes(usize), Buffer(usize), Error(usize) }

pub(super) fn unsupported() -> Fault {
    fault("type", "DataCloneError: value could not be cloned", usize::MAX, false)
}

fn identity(v: &V) -> R<Option<Id>> {
    Ok(Some(match v {
        V::Array(i) => Id::Array(*i), V::Object(i) => Id::Object(*i), V::RegExp(i) => Id::Regex(*i),
        V::Collection(i) => Id::Collection(*i), V::Date(d) => Id::Date(*d), V::ByteCodec(i) => Id::Bytes(*i),
        V::ArrayBuffer(i) => Id::Buffer(*i), V::ScriptError(i) => Id::Error(*i),
        V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) | V::Str(_) | V::Str16(_) => return Ok(None),
        _ => return Err(unsupported()),
    }))
}

impl Engine {
    pub(super) fn structured_clone(&self, value: Option<&V>, depth: usize) -> R<V> {
        let value = value.ok_or_else(|| fault("type", "structuredClone requires 1 argument", usize::MAX, false))?;
        self.copy_node(&mut self.state.lock().unwrap(), &mut HashMap::new(), value, depth)
    }

    fn copy_node(&self, s: &mut State, memo: &mut HashMap<Id,V>, v: &V, depth: usize) -> R<V> {
        self.charge_steps(s, 0, depth, 1)?;
        if self.external.load(Ordering::Relaxed) || self.local.load(Ordering::Relaxed) { return Err(fault("cancelled", "Execution cancelled", 0, true)); }
        if self.deadline.is_some_and(|end| Instant::now() >= end) { return Err(fault("timeout", "Execution wall-clock limit exceeded", 0, true)); }
        let Some(key) = identity(v)? else { return Ok(v.clone()) };
        if let Some(copy) = memo.get(&key) { return Ok(copy.clone()) }
        self.admit(s, 256)?; // memo entry, arena header and growth
        let allocation = |_| fault("limit", "structuredClone allocation failed", 0, true);
        memo.try_reserve(1).map_err(allocation)?;
        let copy = match key {
            Id::Array(i) => {
                let n = s.arrays[i].len();
                self.admit(s, n.saturating_mul(std::mem::size_of::<V>().max(64)))?;
                let id = s.arrays.len();
                let mut array = Vec::new();
                array.try_reserve_exact(n).map_err(allocation)?;
                s.arrays.push(array);
                if let Some(mask) = s.holes.get(&i).cloned() { s.holes.insert(id, mask); }
                memo.insert(key, V::Array(id));
                for index in 0..n {
                    let child = &s.arrays[i][index]; identity(child)?;
                    let child = self.copy_node(s, memo, &child.clone(), depth+1)?;
                    s.arrays[id].push(child);
                }
                return Ok(V::Array(id));
            }
            Id::Object(i) => {
                if s.iterator_methods.contains_key(&i) || s.async_iterator_methods.contains_key(&i) || s.symbol_records.contains_key(&i) { return Err(unsupported()); }
                let n = s.objects[i].len();
                self.charge_steps(s, 0, depth, n as u64)?;
                let bytes = s.objects[i].keys().fold(n.saturating_mul(256), |a,k| a.saturating_add(k.len()));
                self.admit(s, bytes)?;
                let mut fields = BTreeMap::new();
                for (name, child) in &s.objects[i] { if s.enumerable(i,name) { identity(child)?; fields.insert(name.clone(), child.clone()); } }
                let id = s.objects.len(); s.objects.push(BTreeMap::new());
                memo.insert(key, V::Object(id));
                for child in fields.values_mut() { *child = self.copy_node(s, memo, child, depth+1)?; }
                s.objects[id] = fields;
                return Ok(V::Object(id));
            }
            Id::Collection(i) => {
                let (copy, entries) = collection::Heap::clone_table(self, s, i, depth)?;
                let V::Collection(id) = copy else { unreachable!() };
                memo.insert(key, copy.clone());
                for (k,v) in entries {
                    let k = self.copy_node(s, memo, &k, depth+1)?;
                    let v = self.copy_node(s, memo, &v, depth+1)?;
                    collection::Heap::append_cloned(self, s, id, k, v)?;
                }
                return Ok(copy);
            }
            Id::Error(i) => {
                let e = &s.script_errors[i];
                if e.errors.is_some() { return Err(unsupported()); }
                if let Some(c) = &e.cause { identity(c)?; }
                self.admit(s, 256 + e.message.as_ref().map_or(0, |m| m.len()))?;
                let mut entry = s.script_errors[i].clone(); let cause = entry.cause.take();
                let id = s.script_errors.len(); s.script_errors.push(entry);
                memo.insert(key, V::ScriptError(id));
                if let Some(c) = cause { s.script_errors[id].cause = Some(self.copy_node(s, memo, &c, depth+1)?); }
                return Ok(V::ScriptError(id));
            }
            Id::Date(d) => V::Date(d.clone_in(s)?),
            Id::Regex(i) => regex::Heap::clone_handle(s, self, i)?,
            Id::Bytes(i) => self.clone_bytes(s, i, depth, false)?,
            Id::Buffer(i) => self.clone_bytes(s, i, depth, true)?,
        };
        memo.insert(key, copy.clone());
        Ok(copy)
    }
}