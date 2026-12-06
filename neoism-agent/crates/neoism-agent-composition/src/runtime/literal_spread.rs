use super::*;
use crate::lower::ObjectOperand;

// The draft owns the shallow copy, not a reference back to each spread source.
// It stays out of the arena until a literal is complete; a call consumes the
// argument vector directly. Both are checkpointable between source operands.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Draft {
    next: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    holes: Vec<bool>,
    data: Data,
    // A computed value can suspend after the key has already been converted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_iterator: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    iterator: Option<ScriptSlot>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_async: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    async_iterator: Option<ScriptSlot>,
}

// A symbol slot is separate from all script/JSON string properties. A saved
// method identifies a script expression in the parsed source, never a host path.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScriptSlot { pub(super) at: usize, pub(super) env: usize, pub(super) id: usize }

impl ScriptSlot {
    pub(super) fn valid(&self, defs: &BTreeMap<usize, Arc<Function>>, envs: usize, ids: usize) -> bool {
        self.env < envs && self.id < ids && defs.contains_key(&self.at)
    }
}

impl Engine {
    pub(super) fn iterator_member(&self, receiver: &V, callee: bool, symbol: getters::Symbol) -> R<V> {
        if !matches!(receiver,V::Object(_) | V::GetterRecord(_)) {
            if let Some(v)=self.well_known_member(receiver,&getters::symbol_value(symbol),callee)? { return Ok(v); }
        }
        let asynchronous=symbol==getters::Symbol::AsyncIterator;
        if matches!(receiver,V::CollectionIterator(_) | V::Generator(_)) {
            let is_async = matches!(receiver,V::Generator(id) if self.state.lock().unwrap().generators.get(*id).is_some_and(|g|g.is_async()));
            if is_async != asynchronous { return Ok(V::Undefined); }
            self.reserve(64)?;
            return Ok(if callee { V::Method(Box::new(receiver.clone()),realm_surface::SELF.into()) } else { V::Builtin(realm_surface::SELF.into()) });
        }
        if matches!(receiver, V::SearchParams(web_url::ParamsId::Headers(_))) && !asynchronous {
            return self.member(receiver.clone(), "entries".into());
        }
        if let V::ByteCodec(id) = receiver {
            // Only typed views have a sync iterator. Reuse their budgeted live
            // values cursor or its shared unbound function when extracted.
            if asynchronous || self.state.lock().unwrap().byte_codecs.elements(*id).is_none() {
                return Ok(V::Undefined);
            }
            return self.class_member(receiver.clone(), "values".into(), callee);
        }
        let (V::Object(id)|V::GetterRecord(id)) = receiver else { return Err(fault("unsupported", "Symbol lookup requires an ordinary record", usize::MAX, false)); };
        if let Some(h)=self.symbol_holder(receiver,symbol) {
            let k=getters::symbol_name(symbol);
            let (V::Object(i)|V::GetterRecord(i))=h else{unreachable!()};
            if self.is_accessor(i,k){return Ok(V::Undefined);}
            return Ok(self.state.lock().unwrap().objects[i].get(k).cloned().unwrap_or(V::Undefined));
        }
        let state = self.state.lock().unwrap();
        let slots = match symbol {getters::Symbol::Iterator=>&state.iterator_methods,getters::Symbol::AsyncIterator=>&state.async_iterator_methods,_=>return Ok(V::Undefined)};
        let Some(slot) = prototype::chain(&state.prototypes,*id).find_map(|i| slots.get(&i)) else { return Ok(V::Undefined); };
        if !slot.valid(&self.computed_methods.slots, state.envs.len(), state.function_ids) { return Err(fault("checkpoint", "Invalid script method slot", usize::MAX, true)); }
        let (f,env,id)=(self.computed_methods.slots[&slot.at].clone(),slot.env,slot.id);
        drop(state);
        let env = if callee && classes::method(&f) { self.receiver_env(env,receiver.clone())? } else { env };
        Ok(V::Function(f,env,id))
    }
}

#[derive(Clone, Serialize, Deserialize)]
enum Data {
    Array(Vec<V>),
    Object(BTreeMap<String, V>),
}

// Most values clone only a scalar or a shared handle. Account separately for
// capability paths and bound methods, whose V::clone also allocates owned data.
pub(super) fn owned_clone_bytes(value: &V) -> usize {
    match value {
        V::Builtin(name) | V::Tool(name) | V::ToolNamespace(name) => name.len(),
        V::Method(receiver, name) => name
            .len()
            .saturating_add(std::mem::size_of::<V>())
            .saturating_add(owned_clone_bytes(receiver)),
        _ => 0,
    }
}

impl Draft {
    pub(super) fn new(kind: &E) -> Option<Self> {
        let data = match kind {
            E::SpreadArray(_) | E::SpreadCall(..) | E::SpreadConstruct(..) => Data::Array(Vec::new()),
            E::SpreadObject(_) | E::ComputedObject(_) => Data::Object(BTreeMap::new()),
            _ => return None,
        };
        Some(Self { next: 0, data, holes: vec![], pending_key: None, pending_iterator: false, iterator: None, pending_async: false, async_iterator: None })
    }

    pub(super) fn next(&self) -> usize {
        self.next
    }

    pub(super) fn valid(&self, kind: &E, state: &State) -> bool {
        kind.draft_child(self.next).is_some()
            && match (&self.data, kind) {
                (Data::Array(out), E::SpreadArray(items)) => {
                    let completed = &items[..self.next];
                    let holes = completed.iter().filter(|(_, e)| matches!(e.kind, E::Elision)).count();
                    self.holes.iter().filter(|h| **h).count() == holes
                        && (self.holes.is_empty() || sparse::valid_mask(&self.holes, out))
                        && (completed.iter().any(|(spread, _)| *spread) || completed.iter().enumerate().all(|(i, (_, e))| {
                            self.holes.get(i).copied().unwrap_or(false) == matches!(e.kind, E::Elision)
                        }))
                }
                _ => self.holes.is_empty(),
            }
            && (!self.pending_async || self.pending_iterator)
            && self.iterator.iter().chain(&self.async_iterator).all(|slot| {
                slot.env < state.envs.len() && slot.id < state.function_ids
                    && matches!(kind, E::ComputedObject(items) if items[..self.next].iter().any(|item|
                        matches!(item, ObjectOperand::Value(expr) if expr.at == slot.at && matches!(&expr.kind, E::Function(f) if !f.asynchronous && !f.generator))))
            })
            && match (&self.pending_key, kind) {
                (key, E::ComputedObject(items)) if matches!(items.get(self.next), Some(ObjectOperand::Value(_))) => {
                    if self.pending_iterator { key.is_none() } else { key.as_ref().is_some_and(|key| !blocked(key)) }
                }
                (key, _) => key.is_none() && !self.pending_iterator,
            }
            && match (&self.data, kind) {
                (Data::Array(_), E::SpreadArray(_) | E::SpreadCall(..) | E::SpreadConstruct(..)) => true,
                (Data::Object(values), E::SpreadObject(_) | E::ComputedObject(_)) => !values.keys().any(|k| blocked(k)),
                _ => false,
            }
    }

    pub(super) fn accept(
        &mut self,
        engine: &Engine,
        kind: &E,
        value: V,
        at: usize,
        depth: usize,
    ) -> R<()> {
        engine.step(at, depth)?;
        match (&mut self.data, kind) {
            (Data::Array(out), E::SpreadArray(items) | E::SpreadCall(_, items, _) | E::SpreadConstruct(_, items)) => {
                if items[self.next].0 {
                    let V::Array(id) = value else {
                        if matches!(value,V::Null|V::Undefined|V::Bool(_)|V::Num(_)|V::BigInt(_)) {
                            return engine.function_type_error("Spread requires a synchronous iterable.");
                        }
                        return Err(fault("type", "Array spread requires an array", at, false));
                    };
                    // Check and copy under one lock so concurrent source mutation
                    // cannot change which entries this operand contributes.
                    let mut state = engine.state.lock().unwrap();
                    let len = state.arrays[id].len();
                    engine.charge_steps(&mut state, at, depth, len as u64)?;
                    engine.admit(&mut state, len.saturating_mul(64))?;
                    let bytes = state.arrays[id].iter().fold(0usize, |bytes, value| {
                        bytes.saturating_add(owned_clone_bytes(value))
                    });
                    engine.admit(&mut state, bytes)?;
                    out.extend(state.arrays[id].iter().cloned());
                    if !self.holes.is_empty() { self.holes.resize(out.len(), false); }
                } else {
                    engine.reserve(64)?;
                    out.push(value);
                    if matches!(items[self.next].1.kind, E::Elision) {
                        self.holes.resize(out.len()-1, false);
                        self.holes.push(true);
                    } else if !self.holes.is_empty() { self.holes.push(false); }
                }
            }
            (Data::Object(out), E::SpreadObject(items)) => {
                if let Some(key) = &items[self.next].0 {
                    insert_static(engine, out, key, value, at)?;
                } else {
                    copy_object(engine, out, value, at, depth)?;
                }
            }
            (Data::Object(out), E::ComputedObject(items)) => {
                match &items[self.next] {
                    ObjectOperand::Key(_) if matches!(value, V::IteratorSymbol | V::AsyncIteratorSymbol) => {
                        engine.reserve(128)?;
                        self.pending_async = matches!(value, V::AsyncIteratorSymbol);
                        self.pending_iterator = true;
                    }
                    ObjectOperand::Value(expr) if self.pending_iterator => {
                        let V::Function(f, env, id) = value else { return Err(fault("type", "Iterator slot requires an own script method literal", at, false)); };
                        if !engine.computed_methods.slots.contains_key(&expr.at) || f.asynchronous || f.generator {
                            return Err(fault("unsupported", "Iterator slot requires a synchronous script method literal", at, false));
                        }
                        let dest = if self.pending_async { &mut self.async_iterator } else { &mut self.iterator };
                        *dest = Some(ScriptSlot { at: expr.at, env, id });
                        self.pending_async = false;
                        self.pending_iterator = false;
                    }
                    ObjectOperand::Static(key, _) => insert_static(engine, out, key, value, at)?,
                    ObjectOperand::Spread(_) => copy_object(engine, out, value, at, depth)?,
                    ObjectOperand::Key(_) => {
                        let key = engine.text(&value).map_err(|mut error| {
                            error.at.get_or_insert(at);
                            error
                        })?;
                        check_key(&key, at)?;
                        // Charge the map entry before evaluating the value. The
                        // owned key (charged by text) moves into it without a copy.
                        engine.reserve(128)?;
                        self.pending_key = Some(key);
                    }
                    ObjectOperand::Value(_) => {
                        let key = self.pending_key.take().ok_or_else(|| {
                            fault("checkpoint", "Missing computed object key", at, true)
                        })?;
                        out.insert(key, value);
                    }
                }
            }
            _ => return Err(fault("checkpoint", "Invalid SillyScript literal or spread call frame", at, true)),
        }
        self.next += 1;
        Ok(())
    }

    pub(super) fn finish(self, engine: &Engine) -> R<V> {
        match self.data {
            Data::Array(values) => engine.masked_array(values, self.holes),
            Data::Object(values) => {
                let object = engine.object(values)?;
                for (asynchronous,slot) in [(false,self.iterator),(true,self.async_iterator)] {
                    let Some(slot) = slot else { continue; };
                    let V::Object(id) = object else { unreachable!() };
                    let mut state = engine.state.lock().unwrap();
                    if !slot.valid(&engine.computed_methods.slots, state.envs.len(), state.function_ids) { return Err(fault("checkpoint", "Invalid computed method", usize::MAX, true)); }
                    (if asynchronous { &mut state.async_iterator_methods } else { &mut state.iterator_methods }).insert(id,slot);
                }
                Ok(object)
            }
        }
    }

    pub(super) fn finish_arguments(self) -> Vec<V> {
        let Data::Array(values) = self.data else { unreachable!("call argument draft") };
        values
    }
}

fn check_key(key: &str, at: usize) -> R<()> {
    if blocked(key) {
        Err(fault("security", "Prototype keys are forbidden", at, false))
    } else {
        Ok(())
    }
}

fn insert_static(engine: &Engine, out: &mut BTreeMap<String, V>, key: &str, value: V, at: usize) -> R<()> {
    check_key(key, at)?;
    engine.reserve(key.len().saturating_add(128))?;
    out.insert(key.to_owned(), value);
    Ok(())
}

fn copy_object(engine: &Engine, out: &mut BTreeMap<String, V>, value: V, at: usize, depth: usize) -> R<()> {
    let V::Object(id) = value else {
        return Err(fault("type", "Object spread requires an object", at, false));
    };
    let mut state = engine.state.lock().unwrap();
    let len = state.objects[id].len();
    engine.charge_steps(&mut state, at, depth, len as u64)?;
    let mut bytes = len.saturating_mul(128);
    for (key, value) in &state.objects[id] {
        check_key(key, at)?;
        bytes = bytes
            .saturating_add(key.len())
            .saturating_add(owned_clone_bytes(value));
    }
    engine.admit(&mut state, bytes)?;
    for (key, value) in &state.objects[id] {
        if !state.enumerable(id,key) {continue;}
        out.insert(key.clone(), value.clone());
    }
    Ok(())
}