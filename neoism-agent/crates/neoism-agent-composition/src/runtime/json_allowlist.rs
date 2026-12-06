use super::{Engine, R, V};
use serde::{ser::{SerializeMap, SerializeSeq}, Serialize, Serializer};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) struct Keys {
    order: Vec<String>,
    lookup_steps: u64,
}

impl Keys {
    pub(super) fn new(engine: &Engine, id: usize, depth: usize) -> R<Self> {
        let mut result = Self { order: Vec::new(), lookup_steps: 0 };
        let mut seen = BTreeSet::new();
        for item in engine.array_snapshot(id)? {
            engine.step(0, depth)?;
            let key = match item {
                V::Str(text) => {
                    engine.reserve(text.len())?;
                    text.as_ref().clone()
                }
                V::Num(number) => {
                    let V::Str(text) = engine.number_to_string(number, &V::Undefined, depth)? else { unreachable!() };
                    engine.reserve(text.len())?;
                    text.as_ref().clone()
                }
                _ => continue,
            };
            if !seen.contains(&key) {
                engine.reserve(key.len().saturating_add(128))?;
                seen.insert(key.clone());
                result.lookup_steps = result.lookup_steps.saturating_add(1 + (key.len() as u64).div_ceil(16));
                result.order.push(key);
            }
        }
        Ok(result)
    }

    pub(super) fn snapshot(&self, engine: &Engine, id: usize, depth: usize) -> R<Vec<(&str, V)>> {
        let mut state = engine.state.lock().unwrap();
        // Account for lookups in both the arena and the ordered JSON writer.
        engine.charge_steps(&mut state, 0, depth, self.lookup_steps.saturating_mul(2))?;
        let mut selected = Vec::new();
        for key in &self.order {
            let bytes = match state.objects[id].get(key) {
                Some(V::Undefined) | None => continue,
                Some(value) => super::literal_spread::owned_clone_bytes(value),
            };
            engine.admit(&mut state, 128usize.saturating_add(bytes).saturating_add(key.len()))?;
            selected.push((key.as_str(), state.objects[id][key].clone()));
        }
        Ok(selected)
    }
}

pub(super) struct Ordered<'a> {
    pub(super) value: &'a Value,
    pub(super) keys: Option<&'a Keys>,
}

impl Serialize for Ordered<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match (self.value, self.keys) {
            (Value::Object(object), Some(keys)) => {
                let mut map = serializer.serialize_map(Some(object.len()))?;
                for key in &keys.order {
                    if let Some(value) = object.get(key) {
                        map.serialize_entry(key, &Self { value, keys: self.keys })?;
                    }
                }
                map.end()
            }
            (Value::Array(array), Some(_)) => {
                let mut seq = serializer.serialize_seq(Some(array.len()))?;
                for value in array { seq.serialize_element(&Self { value, keys: self.keys })?; }
                seq.end()
            }
            _ => self.value.serialize(serializer),
        }
    }
}