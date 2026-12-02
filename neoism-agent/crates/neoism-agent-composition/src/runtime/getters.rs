use super::*;
use std::collections::BTreeSet;

pub(super) type Descriptors = BTreeMap<usize, BTreeSet<String>>;
pub(super) type Closure = (Arc<Function>, usize, usize);

// Track typed handles even inside nested operands and jobs. Never interpret a
// similarly named key inside host JSON as a VM handle.
#[derive(Default)]
pub(super) struct Links { plain: BTreeSet<usize>, records: BTreeSet<usize>, slots: usize }
thread_local! { static LINKS: std::cell::RefCell<Option<Links>> = const { std::cell::RefCell::new(None) }; }
impl Links {
    pub(super) fn valid(&self, keys: &Descriptors, objects: &[BTreeMap<String,V>]) -> bool {
        // Every decoded SetterSlot must live directly in a marked own property,
        // never among script operands, host results, captured variables or jobs.
        let count = keys.iter().map(|(id,names)| names.iter().filter(|key| matches!(objects.get(*id).and_then(|obj| obj.get(*key)),Some(V::SetterSlot { .. }))).count()).sum::<usize>();
        if self.slots != count { return false; }
        self.records.iter().all(|id| keys.contains_key(id)) && keys.keys().all(|id| !self.plain.contains(id))
    }
}
pub(super) fn saved_setter<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Closure,D::Error> {
    let closure = Closure::deserialize(d)?;
    LINKS.with_borrow_mut(|links| if let Some(links) = links { links.slots += 1; });
    Ok(closure)
}
pub(super) fn track<T>(decode: impl FnOnce() -> T) -> (T, Links) {
    struct Restore(Option<Links>);
    impl Drop for Restore { fn drop(&mut self) { LINKS.replace(self.0.take()); } }
    let _restore = Restore(LINKS.replace(Some(Links::default())));
    (decode(), LINKS.take().expect("getter decode scope"))
}
pub(super) fn plain<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = usize::deserialize(d)?;
    LINKS.with_borrow_mut(|links| if let Some(links) = links { links.plain.insert(id); });
    Ok(id)
}
pub(super) fn record<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = usize::deserialize(d)?;
    LINKS.with_borrow_mut(|links| if let Some(links) = links { links.records.insert(id); });
    Ok(id)
}

pub(super) fn unsupported() -> Fault {
    fault("unsupported", "This operation does not support own script getters", usize::MAX, false)
}

pub(super) fn script(f: &Function) -> bool {
    !f.asynchronous && !f.generator && f.parameter_patterns.is_none() && f.params == ["this"]
}

pub(super) fn setter(f: &Function) -> bool {
    !f.asynchronous && !f.generator && f.parameter_patterns.is_none() && matches!(f.params.as_slice(), [receiver, _] if receiver == "this")
}

pub(super) fn callback(slot: &V, write: bool) -> Option<(&Arc<Function>, usize, usize)> {
    match slot {
        V::Function(f, env, n) if !write && script(f) => Some((f, *env, *n)),
        V::SetterSlot { set: (f, env, n), .. } if write && setter(f) => Some((f, *env, *n)),
        V::SetterSlot { get: Some((f, env, n)), .. } if !write && script(f) => Some((f, *env, *n)),
        _ => None,
    }
}

impl Engine {
    pub(super) fn keyed_getter_record(&self, mut values: std::vec::IntoIter<V>) -> R<V> {
        let invalid = || fault("checkpoint", "Invalid computed accessor operands", usize::MAX, true);
        self.reserve(values.len().saturating_mul(64))?;
        let mut entries = Vec::with_capacity(values.len()/2);
        while let Some(key) = values.next() {
            let V::Str(key) = key else { return Err(invalid()); };
            if blocked(&key) { return Err(invalid()); }
            self.reserve(key.len())?;
            entries.push(((*key).clone(), values.next().ok_or_else(invalid)?));
        }
        self.getter_record(entries)
    }
    pub(super) fn getter_record(&self, entries: impl IntoIterator<Item=(String, V)>) -> R<V> {
        let mut fields = BTreeMap::new();
        for (key, value) in entries {
            let previous = fields.remove(&key);
            let slot = match (value, previous) {
                (V::Function(f, e, n), prev) if setter(&f) => V::SetterSlot {
                    get: match prev { Some(V::Function(f,e,n)) if script(&f) => Some((f,e,n)), Some(V::SetterSlot { get, .. }) => get, _ => None },
                    set: (f,e,n),
                },
                (V::Function(f,e,n), Some(V::SetterSlot { set, .. })) if script(&f) => V::SetterSlot { get: Some((f,e,n)), set },
                (value, _) => value,
            };
            fields.insert(key, slot);
        }
        let mut keys = BTreeSet::new();
        for (key, value) in &fields {
            if callback(value, false).is_some() || callback(value, true).is_some() {
                self.reserve(128usize.saturating_add(key.len()))?;
                keys.insert(key.clone());
            }
        }
        let record = self.object(fields)?;
        if keys.is_empty() { return Ok(record); }
        let V::Object(id) = record else { unreachable!() };
        self.state.lock().unwrap().getters.insert(id, keys);
        Ok(V::GetterRecord(id))
    }

    pub(super) fn is_accessor(&self, id: usize, key: &str) -> bool {
        let s = self.state.lock().unwrap();
        prototype::owner(&s.prototypes,&s.objects,id,key).and_then(|i| s.getters.get(&i)).is_some_and(|keys| keys.contains(key))
    }

    pub(super) fn accessor_target<'a>(&self, reference: &'a Reference) -> Option<(V, &'a str)> {
        match reference {
            Reference::Object(id, key) if self.is_accessor(*id, key) => Some((self.state.lock().unwrap().record_handle(*id), key)),
            _ => None,
        }
    }

    pub(super) async fn read_for_write(&self, reference: &Reference, depth: usize) -> R<V> {
        let Some((receiver, key)) = self.accessor_target(reference) else { return self.read_reference(reference); };
        match self.own_getter(&receiver, key)? {
            Some(f) => self.call(f, vec![receiver], depth).await,
            None => Ok(V::Undefined),
        }
    }

    pub(super) async fn write_result(&self, reference: Reference, value: V, depth: usize) -> R<()> {
        if let Some((setter, receiver)) = self.setter_for(&reference)? {
            self.call(setter, vec![receiver, value], depth).await?;
            Ok(())
        } else { self.put_reference(reference, value) }
    }

    pub(super) fn setter_for(&self, reference: &Reference) -> R<Option<(V,V)>> {
        let Reference::Object(id, key) = reference else { return Ok(None); };
        let state = self.state.lock().unwrap();
        let Some(holder) = prototype::owner(&state.prototypes,&state.objects,*id,key) else { return Ok(None); };
        if !state.getters.get(&holder).is_some_and(|keys| keys.contains(key)) {
            if holder != *id { state.check_write("object",holder,key,true)?; }
            return Ok(None);
        }
        let (f,e,n) = state.objects[holder].get(key).and_then(|v| callback(v,true)).ok_or_else(|| fault("type", "Property has no setter", usize::MAX, false))?;
        Ok(Some((V::Function(f.clone(),e,n), state.record_handle(*id))))
    }

    pub(super) fn own_getter(&self, base: &V, key: &str) -> R<Option<V>> {
        let (V::GetterRecord(id) | V::Object(id)) = base else { return Ok(None); };
        if blocked(key) { return Err(fault("security", "Prototype access is forbidden", usize::MAX, false)); }
        let state = self.state.lock().unwrap();
        let invalid = || fault("checkpoint", "Invalid script getter descriptor", usize::MAX, true);
        let Some(id) = prototype::owner(&state.prototypes,&state.objects,*id,key) else { return Ok(None); };
        let object = state.objects.get(id).ok_or_else(invalid)?;
        if !state.getters.get(&id).is_some_and(|names| names.contains(key)) { return Ok(None); }
        let slot = object.get(key).ok_or_else(invalid)?;
        match callback(slot,false) {
            Some((f, env, n)) if env < state.envs.len() && n < state.function_ids => Ok(Some(V::Function(f.clone(),env,n))),
            None if matches!(slot, V::SetterSlot { get: None, .. }) => Ok(None),
            _ => Err(invalid()),
        }
    }
}