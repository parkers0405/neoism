use super::*;
use crate::lower::ObjectOperand;

// The draft owns the shallow copy, not a reference back to each spread source.
// It stays out of the arena until a literal is complete; a call consumes the
// argument vector directly. Both are checkpointable between source operands.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Draft {
    next: usize,
    data: Data,
    // A computed value can suspend after the key has already been converted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_key: Option<String>,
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
            E::SpreadArray(_) | E::SpreadCall(..) => Data::Array(Vec::new()),
            E::SpreadObject(_) | E::ComputedObject(_) => Data::Object(BTreeMap::new()),
            _ => return None,
        };
        Some(Self { next: 0, data, pending_key: None })
    }

    pub(super) fn next(&self) -> usize {
        self.next
    }

    pub(super) fn valid(&self, kind: &E) -> bool {
        kind.draft_child(self.next).is_some()
            && match (&self.pending_key, kind) {
                (key, E::ComputedObject(items)) if matches!(items.get(self.next), Some(ObjectOperand::Value(_))) => {
                    key.as_ref().is_some_and(|key| !blocked(key))
                }
                (key, _) => key.is_none(),
            }
            && match (&self.data, kind) {
                (Data::Array(_), E::SpreadArray(_) | E::SpreadCall(..)) => true,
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
            (Data::Array(out), E::SpreadArray(items) | E::SpreadCall(_, items, _)) => {
                if items[self.next].0 {
                    let V::Array(id) = value else {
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
                } else {
                    engine.reserve(64)?;
                    out.push(value);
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
            Data::Array(values) => engine.array(values),
            Data::Object(values) => engine.object(values),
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
        out.insert(key.clone(), value.clone());
    }
    Ok(())
}