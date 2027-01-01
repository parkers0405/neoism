//! Shared native JSON parser and postorder reviver cursor.
use super::*;
use serde_json::value::RawValue;

// RawValue skips nested tokens iteratively. Only deserialize one layer per
// frame; serde's default recursion guard remains intact everywhere else.
pub(super) fn parse_tree(text: &str, engine: Option<&Engine>) -> R<Value> {
    enum Frame<'a> { Enter(&'a RawValue, usize), Array(usize), Object(Vec<String>) }
    let malformed = |e: serde_json::Error| fault("json", e.to_string(), usize::MAX, false);
    let mut work = vec![Frame::Enter(serde_json::from_str(text).map_err(malformed)?, 0)];
    let mut values = Vec::new();
    let mut remaining = engine.map_or(MAX_CHECKPOINT_BYTES, |e| e.limits.allocation_limit());
    while let Some(frame) = work.pop() {
        let value = match frame {
            Frame::Enter(raw, depth) => {
                let text = raw.get();
                if let Some(e) = engine { e.step(0, 0)?; }
                remaining = remaining.checked_sub(64).ok_or_else(|| fault("limit", "JSON tree allocation exceeded", 0, true))?;
                let first = text.as_bytes()[0];
                if depth >= crate::VALUE_DEPTH && matches!(first, b'[' | b'{') {
                    return Err(fault("range", "JSON value exceeds 256 container levels", usize::MAX, false));
                }
                match first {
                    b'[' => {
                        let children: Vec<&RawValue> = serde_json::from_str(text).map_err(malformed)?;
                        work.push(Frame::Array(children.len()));
                        work.extend(children.into_iter().rev().map(|v| Frame::Enter(v, depth + 1)));
                        continue;
                    }
                    b'{' => {
                        let fields: BTreeMap<String, &RawValue> = serde_json::from_str(text).map_err(malformed)?;
                        let (keys, children): (_, Vec<_>) = fields.into_iter().unzip();
                        work.push(Frame::Object(keys));
                        work.extend(children.into_iter().rev().map(|v| Frame::Enter(v, depth + 1)));
                        continue;
                    }
                    _ => serde_json::from_str(text).map_err(malformed)?,
                }
            }
            Frame::Array(len) => Value::Array(values.split_off(values.len() - len)),
            Frame::Object(names) => {
                let children = values.split_off(values.len() - names.len());
                Value::Object(names.into_iter().zip(children).collect())
            }
        };
        values.push(value);
    }
    Ok(values.pop().expect("one JSON root"))
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "Arc<String>", into = "Arc<String>")]
struct Source {
    text: Arc<String>,
    tree: Arc<Span>,
    work: u64,
}

enum Span {
    Leaf(usize, usize),
    Array(Vec<Span>),
    Object(BTreeMap<String, Span>),
}

impl TryFrom<Arc<String>> for Source {
    type Error = &'static str;

    fn try_from(text: Arc<String>) -> Result<Self, Self::Error> {
        // Checkpoint decoding has no live Engine to account for the span tree.
        if Self::retained_bytes(&text) > MAX_CHECKPOINT_BYTES {
            return Err("JSON reviver tree exceeds checkpoint budget");
        }
        Self::parse(text)
    }
}

impl Source {
    fn parse(text: Arc<String>) -> Result<Self, &'static str> {
        let raw: &RawValue = serde_json::from_str(&text).map_err(|_| "Invalid JSON reviver source")?;
        let mut work = text.len() as u64;
        let mut root = Span::Leaf(0, 0);
        let mut pending = vec![(raw, &mut root, 0)];
        while let Some((raw, slot, depth)) = pending.pop() {
            let token = raw.get();
            work += token.len() as u64;
            let invalid = |_| "Invalid JSON reviver source";
            match token.as_bytes()[0] {
                b'[' | b'{' if depth >= crate::VALUE_DEPTH => return Err("JSON reviver exceeds 256 levels"),
                b'[' => {
                    let items: Vec<&RawValue> = serde_json::from_str(token).map_err(invalid)?;
                    *slot = Span::Array(items.iter().map(|_| Span::Leaf(0, 0)).collect());
                    let Span::Array(children) = slot else { unreachable!() };
                    pending.extend(items.into_iter().zip(children).map(|(v,s)| (v,s,depth + 1)));
                }
                b'{' => {
                    let fields: BTreeMap<String, &RawValue> = serde_json::from_str(token).map_err(invalid)?;
                    *slot = Span::Object(fields.keys().map(|k| (k.clone(), Span::Leaf(0, 0))).collect());
                    let Span::Object(children) = slot else { unreachable!() };
                    pending.extend(fields.into_values().zip(children.values_mut()).map(|(v,s)| (v,s,depth + 1)));
                }
                _ => {
                    let start = (token.as_ptr() as usize).checked_sub(text.as_ptr() as usize)
                        .filter(|start| *start <= text.len().saturating_sub(token.len()))
                        .ok_or("Invalid JSON reviver token span")?;
                    *slot = Span::Leaf(start, start + token.len());
                }
            }
        }
        let tree = Arc::new(root);
        Ok(Self { text, tree, work })
    }
}

impl From<Source> for Arc<String> {
    fn from(source: Source) -> Self { source.text }
}

impl Source {
    fn retained_bytes(text: &str) -> usize {
        // Budget a span per value, not per byte of string content. Count structural
        // separators before allocating the index, including on checkpoint restore.
        let mut spans = 1usize;
        let mut quoted = false;
        let mut bytes = text.bytes();
        while let Some(b) = bytes.next() {
            match b {
                b'\\' if quoted => { bytes.next(); }
                b'"' => quoted = !quoted,
                b'[' | b'{' | b',' if !quoted => spans += 1,
                _ => {}
            }
        }
        // Account for source bytes and any copied object keys.
        text.len().saturating_mul(2).saturating_add(spans.saturating_mul(128))
    }

    fn current<'a>(&'a self, stack: &[Node]) -> Option<&'a Span> {
        let mut span = self.tree.as_ref();
        for node in stack.iter().take(stack.len().checked_sub(1)?) {
            let index = node.next.checked_sub(1)?;
            span = match (&node.children, span) {
                (Children::Array(_), Span::Array(items)) => items.get(index)?,
                (Children::Object(keys), Span::Object(fields)) => fields.get(keys.get(index)?)?,
                _ => return None,
            };
        }
        Some(span)
    }
}

pub(super) enum Parse {
    Value(V),
    Revive(Iteration),
}

pub(super) fn prepare(engine: &Engine, input: V, callback: Option<&V>, depth: usize) -> R<Parse> {
    let callback = match callback {
        None | Some(V::Undefined | V::Null) => None,
        Some(value @ V::Function(function, ..)) if !function.asynchronous && !function.generator => Some(value.clone()),
        _ => return Err(fault("unsupported", "JSON.parse requires a synchronous script closure or no reviver", usize::MAX, false)),
    };
    if matches!(input, V::Object(_) | V::Array(_)) {
        return Ok(Parse::Value(input));
    }
    let V::Str(text) = input else {
        return Err(fault("type", "JSON.parse requires a string, plain object, or array", usize::MAX, false));
    };
    engine.reserve(text.len().saturating_mul(2).saturating_add(64))?;
    let json = if text.bytes().filter(|b| matches!(b, b'[' | b'{')).take(48).count() == 48 {
        parse_tree(&text, Some(engine))?
    } else {
        let mut deserializer = serde_json::Deserializer::from_str(&text);
        serde::de::DeserializeSeed::deserialize(
            JsonSeed { engine, depth: 0, key: false }, &mut deserializer,
        ).map_err(|e| {
            if engine.local.load(Ordering::Relaxed) {
                engine.state.lock().unwrap().fatal.clone().unwrap_or_else(
                    || fault("limit", e.to_string(), usize::MAX, true),
                )
            } else {
                fault("json", e.to_string(), usize::MAX, false)
            }
        })?;
        deserializer.end().map_err(|e| fault("json", e.to_string(), usize::MAX, false))?;
        drop(deserializer);
        engine.reserve(text.len().saturating_mul(2).saturating_add(64))?;
        serde_json::from_str(&text).map_err(|e| fault("json", e.to_string(), usize::MAX, false))?
    };
    let value = engine.import_host_tree(&json)?;
    match callback {
        None => Ok(Parse::Value(value)),
        Some(callback) => {
            engine.reserve(Source::retained_bytes(&text))?;
            let source = Source::parse(text).map_err(|message| fault("limit", message, usize::MAX, true))?;
            engine.charge_steps(&mut engine.state.lock().unwrap(), 0, depth, source.work)?;
            Ok(Parse::Revive(Iteration { callback, stack: vec![Node::new(engine, value, depth + 1)?], source: Some(source) }))
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Iteration {
    pub(super) callback: V,
    // Only original JSON children are visited. A value returned by a callback
    // is committed to the parent slot, never added to the walk.
    stack: Vec<Node>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<Source>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Node {
    value: V,
    children: Children,
    next: usize,
}

#[derive(Clone, Serialize, Deserialize)]
enum Children {
    Leaf,
    Array(usize),
    Object(Vec<String>),
}

impl Node {
    fn new(engine: &Engine, value: V, depth: usize) -> R<Self> {
        engine.step(0, depth)?;
        // Charge amortized stack capacity before allocating, and object key snapshots before cloning.
        engine.reserve(2 * std::mem::size_of::<Node>())?;
        let mut state = engine.state.lock().unwrap();
        let children = match value {
            V::Array(id) => Children::Array(state.arrays[id].len()),
            V::Object(id) => {
                let len = state.objects[id].len();
                engine.charge_steps(&mut state, 0, depth, len as u64)?;
                let bytes = state.objects[id].keys().fold(0usize, |bytes, key| {
                    bytes.saturating_add(std::mem::size_of::<String>()).saturating_add(key.len())
                });
                engine.admit(&mut state, bytes)?;
                Children::Object(state.objects[id].keys().filter(|k| state.enumerable(id,k)).cloned().collect())
            }
            _ => Children::Leaf,
        };
        Ok(Self { value, children, next: 0 })
    }

    fn len(&self) -> usize {
        match &self.children {
            Children::Leaf => 0,
            Children::Array(len) => *len,
            Children::Object(keys) => keys.len(),
        }
    }

    fn child<'a>(&self, index: usize, arrays: &'a [Vec<V>], objects: &'a [BTreeMap<String, V>]) -> Option<&'a V> {
        match (&self.value, &self.children) {
            (V::Array(id), Children::Array(_)) => arrays.get(*id)?.get(index),
            (V::Object(id), Children::Object(keys)) => objects.get(*id)?.get(keys.get(index)?),
            _ => None,
        }
    }
}

impl Iteration {
    pub(super) fn next_args(&mut self, engine: &Engine, depth: usize) -> R<Vec<V>> {
        loop {
            let current = self.stack.last_mut().unwrap();
            if current.next == current.len() {
                break;
            }
            let child = {
                let state = engine.state.lock().unwrap();
                // A container is not exposed to the closure until its own turn,
                // so neither its unvisited slots nor the active child slot can move.
                current.child(current.next, &state.arrays, &state.objects).unwrap().clone()
            };
            current.next += 1;
            self.stack.push(Node::new(engine, child, depth + 1)?);
        }
        let key = match self.stack.iter().rev().nth(1) {
            Some(parent) => match &parent.children {
                Children::Array(_) => engine.string((parent.next - 1).to_string())?,
                Children::Object(keys) => {
                    let key = &keys[parent.next - 1];
                    engine.reserve(key.len().saturating_add(32))?;
                    V::Str(Arc::new(key.clone()))
                }
                Children::Leaf => unreachable!(),
            },
            None => engine.string(String::new())?,
        };
        let mut context = BTreeMap::new();
        if let Some(source) = &self.source {
            if let Some(Span::Leaf(start, end)) = source.current(&self.stack) {
                engine.reserve(end - start)?;
                context.insert("source".into(), engine.string(source.text[*start..*end].to_owned())?);
            }
        }
        let mut args = vec![key, self.stack.last().unwrap().value.clone()];
        if self.source.is_some() { args.push(engine.object(context)?); }
        Ok(args)
    }

    pub(super) fn accept(&mut self, engine: &Engine, value: V) -> R<Option<V>> {
        let current = self.stack.pop().unwrap();
        let Some(parent) = self.stack.last() else { return Ok(Some(value)); };
        // An unchanged value (including container identity) is already in its slot.
        let unchanged = match (&current.value, &value) {
            (V::Num(before), V::Num(after)) => before.to_bits() == after.to_bits(),
            (before, after) => equal(before, after),
        };
        if unchanged { return Ok(None); }
        let index = parent.next - 1;
        match (&parent.value, &parent.children) {
            (V::Array(id), Children::Array(_)) if matches!(value, V::Undefined) => engine.delete_index(*id, index)?,
            (V::Array(id), Children::Array(_)) => engine.put_reference(Reference::Array(*id, index), value)?,
            (V::Object(id), Children::Object(keys)) if matches!(value, V::Undefined) => {
                engine.step(0, 0)?;
                engine.state.lock().unwrap().delete_property(*id, &keys[index])?;
            }
            (V::Object(id), Children::Object(keys)) => {
                engine.put_reference(Reference::Object(*id, keys[index].clone()), value)?;
            }
            _ => unreachable!(),
        }
        Ok(None)
    }

    pub(super) fn valid(&self, arrays: &[Vec<V>], objects: &[BTreeMap<String, V>], max_depth: usize, allocated: usize, in_callback: bool) -> bool {
        let levels = max_depth.min(crate::VALUE_DEPTH);
        if self.stack.is_empty() || self.stack.len() > levels + 1 {
            return false;
        }
        let mut bytes = self.source.as_ref().map_or(0, |source| Source::retained_bytes(&source.text));
        if let Some(source) = &self.source {
            let Some(node) = self.stack.last() else { return false; };
            let valid = match (source.current(&self.stack), &node.value) {
                (Some(Span::Array(_)), V::Array(_)) | (Some(Span::Object(_)), V::Object(_)) => true,
                (Some(Span::Leaf(start, end)), value) => {
                    match (serde_json::from_str::<Value>(&source.text[*start..*end]), value) {
                        (Ok(Value::Null), V::Null) => true,
                        (Ok(Value::Bool(a)), V::Bool(b)) => a == *b,
                        (Ok(Value::String(a)), V::Str(b)) => a == **b,
                        (Ok(Value::Number(a)), V::Num(b)) => a.as_f64().is_some_and(|a| a.to_bits() == b.to_bits()),
                        _ => false,
                    }
                }
                _ => false,
            };
            if !valid || bytes > allocated { return false; }
        }
        for (index, node) in self.stack.iter().enumerate() {
            let child = self.stack.get(index + 1);
            // The callback may mutate the value it received, even before suspending.
            let exposed = child.is_none() && in_callback;
            let len = node.len();
            if node.next > len || (exposed && node.next != len) {
                return false;
            }
            match (&node.value, &node.children) {
                (V::Array(id), Children::Array(_)) => {
                    if !arrays.get(*id).is_some_and(|array| exposed || array.len() == len) { return false; }
                }
                (V::Object(id), Children::Object(keys)) => {
                    let Some(object) = objects.get(*id) else { return false; };
                    if keys.windows(2).any(|pair| pair[0] >= pair[1]) { return false; }
                    for key in keys {
                        bytes = bytes.saturating_add(std::mem::size_of::<String>()).saturating_add(key.len());
                        if blocked(key) || bytes > allocated { return false; }
                    }
                    if !exposed && (object.keys().any(|key| keys.binary_search(key).is_err())
                        || keys[node.next..].iter().any(|key| !object.contains_key(key))) {
                        return false;
                    }
                }
                (V::Null | V::Bool(_) | V::Str(_), Children::Leaf) => {}
                (V::Num(n), Children::Leaf) if n.is_finite() && (n.fract() != 0.0 || n.abs() <= MAX_SAFE_INTEGER) => {}
                _ => return false,
            }
            if let Some(child) = child {
                if !node.next.checked_sub(1).and_then(|i| node.child(i, arrays, objects))
                    .is_some_and(|value| equal(value, &child.value)) {
                    return false;
                }
            }
        }
        true
    }
}