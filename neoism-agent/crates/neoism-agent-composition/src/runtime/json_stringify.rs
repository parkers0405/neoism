//! Native stringify options and the root-first script replacer cursor.
use super::*;

pub(super) enum Stringify {
    Value(V),
    Replace(Iteration),
}

pub(super) fn prepare(engine: &Engine, input: V, replacer: Option<&V>, space: Option<&V>, depth: usize) -> R<Stringify> {
    let indent = match space {
        Some(V::Num(width)) => &"          "[..width.trunc().clamp(0.0, 10.0) as usize],
        Some(V::Str(text)) => {
            let mut units = 0;
            let mut end = 0;
            for (offset, ch) in text.char_indices() {
                units += ch.len_utf16();
                if units > 10 { break; }
                end = offset + ch.len_utf8();
            }
            &text[..end]
        }
        _ => "",
    };
    let keys = match replacer {
        None | Some(V::Undefined | V::Null) => None,
        Some(V::Array(id)) => Some(json_allowlist::Keys::new(engine, *id, depth + 1)?),
        Some(callback @ V::Function(function, ..)) if !function.asynchronous && !function.generator => {
            engine.reserve(std::mem::size_of::<Iteration>().saturating_add(indent.len()))?;
            return Ok(Stringify::Replace(Iteration { callback: callback.clone(), indent: indent.to_owned(), root: Some(input), stack: vec![] }));
        }
        _ => return Err(fault("unsupported", "JSON.stringify requires a synchronous script closure, an array allowlist, or no replacer", usize::MAX, false)),
    };
    if matches!(input, V::Undefined) {
        return Ok(Stringify::Value(V::Undefined));
    }
    let value = engine.json_filtered(&input, depth + 1, true, keys.as_ref())?;
    engine.charge_json_clone(&value, depth + 1)?;
    render(engine, &json_allowlist::Ordered { value: &value, keys: keys.as_ref() }, indent).map(Stringify::Value)
}

fn render(engine: &Engine, value: &impl Serialize, indent: &str) -> R<V> {
    // Intermediate strings are interpreter data, not retained console/result output.
    let bytes = bounded_json_indent(value, engine.limits.allocation_limit(), indent)
        .map_err(|_| fault("limit", "JSON allocation limit exceeded; stringify a smaller value", usize::MAX, true))?;
    engine.string(String::from_utf8(bytes).unwrap())
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Iteration {
    pub(super) callback: V,
    indent: String,
    // Consumed on dispatch, not on return. An empty stack after dispatch is
    // only checkpointable with the root callback's in-flight frames.
    root: Option<V>,
    stack: Vec<Node>,
}

// Covers the detached value and amortized vector storage; object entries also
// account for map storage and their owned key.
const VALUE_BYTES: usize = 64;
const ENTRY_BYTES: usize = 128;

#[derive(Clone, Serialize, Deserialize)]
enum Node {
    Array { id: usize, len: usize, emitted: Vec<Output> },
    Object { id: usize, keys: Vec<String>, next: usize, emitted: BTreeMap<String, Output> },
}

// No arena references in the emitted tree: later callbacks can mutate aliases
// but cannot change already serialized values. Save Number bits just like V.
#[derive(Clone, Serialize, Deserialize)]
enum Output {
    Null,
    Bool(bool),
    Number(#[serde(with = "checkpoint::number")] f64),
    String(String),
    Array(Vec<Output>),
    Object(BTreeMap<String, Output>),
}

struct Json<'a>(&'a Output);

impl Serialize for Json<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};
        match self.0 {
            Output::Null => serializer.serialize_unit(),
            Output::Bool(value) => serializer.serialize_bool(*value),
            Output::Number(value) if value.fract() == 0.0 => serializer.serialize_i64(*value as i64),
            Output::Number(value) => serializer.serialize_f64(*value),
            Output::String(value) => serializer.serialize_str(value),
            Output::Array(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values { seq.serialize_element(&Json(value))?; }
                seq.end()
            }
            Output::Object(values) => {
                let mut map = serializer.serialize_map(Some(values.len()))?;
                for (key, value) in values { map.serialize_entry(key, &Json(value))?; }
                map.end()
            }
        }
    }
}

fn take_budget(bytes: &mut usize, cost: usize) -> bool {
    let Some(remaining) = bytes.checked_sub(cost) else { return false; };
    *bytes = remaining;
    true
}

impl Output {
    fn valid(&self, levels: usize, bytes: &mut usize) -> bool {
        levels > 0 && take_budget(bytes, VALUE_BYTES) && match self {
            Self::Number(n) => n.is_finite() && (n.fract() != 0.0 || n.abs() <= MAX_SAFE_INTEGER),
            Self::String(s) => take_budget(bytes, s.len()),
            Self::Array(values) => values.iter().all(|v| v.valid(levels - 1, bytes)),
            Self::Object(values) => values.iter().all(|(k, v)| !blocked(k) && take_budget(bytes, ENTRY_BYTES.saturating_add(k.len())) && v.valid(levels - 1, bytes)),
            _ => true,
        }
    }
}

impl Node {
    fn new(engine: &Engine, value: &V, depth: usize) -> R<Option<Self>> {
        let mut state = engine.state.lock().unwrap();
        let invalid = || fault("checkpoint", "Invalid SillyScript stringify container", 0, true);
        let node = match value {
            V::Array(id) => {
                let len = state.arrays.get(*id).ok_or_else(invalid)?.len();
                if len == 0 { return Ok(None); }
                engine.admit(&mut state, 2 * std::mem::size_of::<Self>())?;
                Self::Array { id: *id, len, emitted: vec![] }
            }
            V::Object(id) => {
                let object = state.objects.get(*id).ok_or_else(invalid)?;
                if object.is_empty() { return Ok(None); }
                let len = object.len();
                let bytes = object.keys().fold(2 * std::mem::size_of::<Self>(), |sum, key| {
                    sum.saturating_add(std::mem::size_of::<String>()).saturating_add(key.len())
                });
                engine.charge_steps(&mut state, 0, depth, len as u64)?;
                engine.admit(&mut state, bytes)?;
                Self::Object { id: *id, keys: state.objects[*id].keys().filter(|k| state.enumerable(*id,k)).cloned().collect(), next: 0, emitted: BTreeMap::new() }
            }
            _ => unreachable!(),
        };
        Ok(Some(node))
    }

    fn source(&self) -> (bool, usize) {
        match self {
            Self::Array { id, .. } => (false, *id),
            Self::Object { id, .. } => (true, *id),
        }
    }

    fn slot<'a>(&self, state: &'a State) -> &'a V {
        match self {
            Self::Array { id, emitted, .. } => state.arrays[*id].get(emitted.len()),
            Self::Object { id, keys, next, .. } => state.objects[*id].get(&keys[*next]),
        }.unwrap_or(&V::Undefined)
    }

    fn next_args(&self, engine: &Engine) -> R<Vec<V>> {
        let mut state = engine.state.lock().unwrap();
        let value = self.slot(&state);
        if !continuation::valid_saved_value(value, &state, engine.limits.max_depth) {
            return Err(fault("checkpoint", "Invalid SillyScript stringify slot", 0, true));
        }
        let owned = literal_spread::owned_clone_bytes(value);
        let key = match self {
            Self::Array { emitted, .. } => {
                engine.admit(&mut state, owned.saturating_add(32 + 20))?;
                emitted.len().to_string()
            }
            Self::Object { keys, next, .. } => {
                let key = &keys[*next];
                engine.admit(&mut state, owned.saturating_add(32).saturating_add(key.len()))?;
                key.clone()
            }
        };
        Ok(vec![V::Str(Arc::new(key)), self.slot(&state).clone()])
    }

    fn append(&mut self, engine: &Engine, value: Option<Output>) -> R<bool> {
        match self {
            Self::Array { len, emitted, .. } => {
                if value.is_none() { engine.reserve(VALUE_BYTES)?; }
                emitted.push(value.unwrap_or(Output::Null));
                Ok(emitted.len() == *len)
            }
            Self::Object { keys, next, emitted, .. } => {
                if let Some(value) = value {
                    let key = &keys[*next];
                    engine.reserve(ENTRY_BYTES.saturating_add(key.len()))?;
                    emitted.insert(key.clone(), value);
                }
                *next += 1;
                Ok(*next == keys.len())
            }
        }
    }

    fn finish(self) -> Output {
        match self {
            Self::Array { emitted, .. } => Output::Array(emitted),
            Self::Object { emitted, .. } => Output::Object(emitted),
        }
    }
}

impl Iteration {
    pub(super) fn next_args(&mut self, engine: &Engine, depth: usize) -> R<Vec<V>> {
        engine.step(0, depth + 1)?;
        match self.stack.last() {
            Some(node) => node.next_args(engine),
            None => Ok(vec![engine.string(String::new())?, self.root.take().unwrap()]),
        }
    }

    pub(super) fn accept(&mut self, engine: &Engine, value: V, depth: usize) -> R<Option<V>> {
        let depth = depth + 1;
        engine.step(0, depth)?;
        let mut output = if matches!(value, V::Undefined) {
            None
        } else {
            engine.reserve(VALUE_BYTES)?;
            let source = match value {
                V::Array(id) => Some((false, id)),
                V::Object(id) => Some((true, id)),
                _ => None,
            };
            if let Some(source) = source {
                if self.stack.len() >= engine.limits.value_depth() {
                    return Err(fault("range", "JSON.stringify replacer exceeded the value depth limit", usize::MAX, false));
                }
                if self.stack.iter().any(|node| node.source() == source) {
                    return Err(fault("type", "JSON.stringify replacer returned an active ancestor", usize::MAX, false));
                }
                if let Some(node) = Node::new(engine, &value, depth)? {
                    self.stack.push(node);
                    return Ok(None);
                }
                Some(if source.0 { Output::Object(BTreeMap::new()) } else { Output::Array(vec![]) })
            } else {
                // The callback sees the original value, including native Dates
                // and URLs. Only its result undergoes script JSON conversion.
                Some(match engine.json_mode(&value, depth, true)? {
                    Value::Null => Output::Null,
                    Value::Bool(b) => Output::Bool(b),
                    Value::Number(n) => Output::Number(n.as_f64().unwrap()),
                    Value::String(s) => { engine.reserve(s.len())?; Output::String(s) }
                    Value::Object(entries) if matches!(value, V::ScriptError(_)) => {
                        Output::Object(entries.into_iter().map(|(k, v)| match v {
                            Value::String(s) => (k, Output::String(s)), _ => unreachable!("Error projection contains only text"),
                        }).collect())
                    }
                    Value::Object(entries) if entries.is_empty() => Output::Object(BTreeMap::new()),
                    _ => unreachable!(),
                })
            }
        };
        while let Some(parent) = self.stack.last_mut() {
            if !parent.append(engine, output)? { return Ok(None); }
            output = Some(self.stack.pop().unwrap().finish());
        }
        match output {
            None => Ok(Some(V::Undefined)),
            Some(output) => render(engine, &Json(&output), &self.indent).map(Some),
        }
    }

    pub(super) fn valid(&self, arrays: &[Vec<V>], objects: &[BTreeMap<String, V>], max_depth: usize, allocated: usize, in_callback: bool, valid_value: &dyn Fn(&V) -> bool) -> bool {
        let max_depth = if max_depth < 64 { max_depth } else { 256 } + 1;
        if self.stack.len() >= max_depth || self.indent.len() > 30 || self.indent.encode_utf16().count() > 10 {
            return false;
        }
        let mut bytes = allocated;
        if !take_budget(&mut bytes, std::mem::size_of::<Iteration>().saturating_add(self.indent.len())) { return false; }
        if self.stack.is_empty() {
            return match &self.root {
                Some(root) => !in_callback && valid_value(root),
                None => in_callback,
            };
        }
        if self.root.is_some() { return false; }
        for (level, node) in self.stack.iter().enumerate() {
            if !take_budget(&mut bytes, 2 * std::mem::size_of::<Node>() + VALUE_BYTES)
                || self.stack[..level].iter().any(|parent| parent.source() == node.source()) {
                return false;
            }
            // Snapshot bounds must not depend on current keys or length. A
            // callback (or another durable job) can replace or remove slots.
            match node {
                Node::Array { id, len, emitted } => {
                    if *id >= arrays.len() || *len > allocated / std::mem::size_of::<V>() || emitted.len() >= *len
                        || !emitted.iter().all(|v| v.valid(max_depth - level - 1, &mut bytes)) {
                        return false;
                    }
                }
                Node::Object { id, keys, next, emitted } => {
                    if *id >= objects.len() || *next >= keys.len() || keys.windows(2).any(|pair| pair[0] >= pair[1])
                        || !keys.iter().all(|key| !blocked(key) && take_budget(&mut bytes, std::mem::size_of::<String>().saturating_add(key.len())))
                        || !emitted.iter().all(|(key, v)| keys[..*next].binary_search(key).is_ok()
                            && take_budget(&mut bytes, ENTRY_BYTES.saturating_add(key.len())) && v.valid(max_depth - level - 1, &mut bytes)) {
                        return false;
                    }
                }
            }
        }
        true
    }
}