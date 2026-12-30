//! Bounded, insertion-ordered Map/Set. Stable slot indices let native loops
//! continue across deletion, reinsertion, clear, and durable suspension.
//! Explicit iterators share a live cursor across aliases and native consumers.
//! No user-supplied iterator protocol or prototype is exposed.
use super::*;
use crate::members::{collection_method, Receiver};
use std::collections::HashSet;

const TABLE_BYTES: usize = 128;
const SLOT_BYTES: usize = 256;
const ITERATOR_BYTES: usize = 64;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) enum Projection {
    Keys,
    Values,
    Entries,
}

// Preserve the numeric target encoding of existing Map/Set checkpoints.
#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum Target {
    Collection(usize),
    Params(web_url::ParamsId),
    Bytes { bytes: usize },
    Array { array: usize },
    Regex { regex: regex::MatchCursor },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cursor {
    target: Target,
    projection: Projection,
    // Reaching the last slot isn't exhaustion until a pull observes no item.
    position: Option<usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) delegate_waits: BTreeMap<usize, DelegateWait>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DelegateWait {
    pub(super) pull: Option<usize>,
    pub(super) index: usize,
    pub(super) promise: usize,
}

impl Cursor {
    pub(super) fn has_advanced(&self) -> bool {
        self.position != Some(0)
    }

    pub(super) fn exhausted(&self) -> bool {
        self.position.is_none()
    }
}

pub(super) fn cursor_target(state: &State, id: usize) -> R<V> {
    Ok(match &state.collection_iterators.get(id).ok_or_else(bad_handle)?.target {
        Target::Collection(id) => V::Collection(*id),
        Target::Params(id) => V::SearchParams(*id),
        Target::Bytes { bytes } => V::ByteCodec(*bytes),
        Target::Array { array } => V::Array(*array),
        Target::Regex { .. } => V::Undefined, // A match cursor cannot contain a container.
    })
}

pub(super) fn cursor_bytes(count: usize) -> usize {
    count.saturating_mul(ITERATOR_BYTES)
}

pub(super) fn valid_cursors(cursors: &[Cursor], heap: Option<&Heap>, bytes: Option<&byte_codec::Heap>, regex: Option<&regex::Heap>, arrays: usize, steps: u64, allocated: usize) -> bool {
    let mut remaining = allocated;
    cursors.iter().all(|cursor| {
        let position = cursor.position.unwrap_or(0);
        match cursor.target {
            Target::Collection(id) => heap.is_some_and(|heap| heap.valid_position(id, position)),
            // Params use the current dense list, which may have shrunk since
            // the last pull. Validate against the maximum reachable position.
            Target::Params(id) => position <= id.max_position() && position as u64 <= steps,
            Target::Bytes { bytes: id } => bytes.and_then(|heap| heap.elements(id))
                .is_some_and(|len| position <= len && position as u64 <= steps),
            Target::Array { array } => array < arrays && position as u64 <= steps,
            Target::Regex { regex: ref target } => {
                remaining = match remaining.checked_sub(target.retained_bytes()) { Some(n) => n, None => return false };
                matches!(cursor.projection, Projection::Values) && target.valid(regex, cursor.position)
            }
        }
    })
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Kind {
    Map,
    Set,
    WeakMap,
    WeakSet,
}

impl Kind {
    fn weak(self) -> bool { matches!(self, Self::WeakMap | Self::WeakSet) }

    fn map(self) -> bool { matches!(self, Self::Map | Self::WeakMap) }

    fn default_projection(self) -> R<Projection> {
        match self {
            Self::Map => Ok(Projection::Entries),
            Self::Set => Ok(Projection::Values),
            _ => Err(fault("type", "Weak collections are not iterable", usize::MAX, false)),
        }
    }

    fn receiver(self) -> Receiver {
        match self {
            Self::Map => Receiver::Map,
            Self::Set => Receiver::Set,
            Self::WeakMap => Receiver::WeakMap,
            Self::WeakSet => Receiver::WeakSet,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Table {
    kind: Kind,
    slots: Vec<Option<(V, V)>>,
    len: usize,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Heap(Vec<Table>);

// Use the same canonical comparison in lookup and checkpoint validation. The
// key borrows string storage and object identity is an arena ID, not JSON.
#[derive(PartialEq, Eq, Hash)]
enum Key<'a> {
    Undefined,
    Null,
    Bool(bool),
    Num(u64),
    BigInt(&'a super::bigint::Big),
    Str(&'a str),
    Str16(&'a [u16]),
    Array(usize),
    Object(usize),
    Collection(usize),
    RegExp(usize),
    Date(super::date::Date),
    ScriptError(usize),
    ByteCodec(usize),
    ArrayBuffer(usize),
    Url(usize),
    SearchParams(web_url::ParamsId),
    Function(usize),
    Intrinsic(&'a str),
    Promise(usize),
    Generator(usize),
    Iterator(usize),
}

// A weak lookup never enumerates or returns its key. Host capabilities,
// primitives (including the iterator symbol), and bound native methods have
// no eligible script object identity. Do not widen the strong entry allowlist.
fn table_key(kind: Kind, v: &V) -> Option<Key<'_>> {
    if !kind.weak() { return key(v); }
    match v {
        V::Array(_) | V::Object(_) | V::Collection(_) | V::RegExp(_) | V::Date(_)
        | V::ScriptError(_) | V::ByteCodec(_) | V::ArrayBuffer(_) | V::Url(_) | V::SearchParams(_) => key(v),
        V::GetterRecord(id) => Some(Key::Object(*id)),
        V::Function(_, _, id) => Some(Key::Function(*id)),
        V::Builtin(name) if matches!(name.as_str(), "Map" | "Set" | "WeakMap" | "WeakSet" | "Array" | "Object"
            | "String" | "Boolean" | "BigInt" | "Number" | "Symbol" | "Promise" | "Math" | "JSON" | "RegExp"
            | "Date" | "URL" | "URLSearchParams" | "Headers" | "ArrayBuffer" | "Uint8Array" | "TextEncoder"
            | "TextDecoder" | "Buffer") || crate::members::error_constructor(name) => Some(Key::Intrinsic(name)),
        V::Promise(id) => Some(Key::Promise(*id)),
        V::Generator(id) => Some(Key::Generator(*id)),
        V::CollectionIterator(id) => Some(Key::Iterator(*id)),
        _ => None,
    }
}

fn key(value: &V) -> Option<Key<'_>> {
    Some(match value {
        V::Undefined => Key::Undefined,
        V::Null => Key::Null,
        V::Bool(value) => Key::Bool(*value),
        V::Num(n) if *n == 0.0 => Key::Num(0),
        V::Num(n) if n.is_nan() => Key::Num(f64::NAN.to_bits()),
        V::Num(n) => Key::Num(n.to_bits()),
        V::BigInt(n) => Key::BigInt(n),
        V::Str(s) => Key::Str(s),
        V::Str16(s) => Key::Str16(s),
        V::Array(id) => Key::Array(*id),
        V::Object(id) => Key::Object(*id),
        V::Collection(id) => Key::Collection(*id),
        V::RegExp(id) => Key::RegExp(*id),
        V::Date(date) => Key::Date(*date),
        V::ScriptError(id) => Key::ScriptError(*id),
        V::ByteCodec(id) => Key::ByteCodec(*id),
        V::ArrayBuffer(id) => Key::ArrayBuffer(*id),
        V::Url(id) => Key::Url(*id),
        V::SearchParams(id) => Key::SearchParams(*id),
        // Direct entries are data, not executable values or work/iterator handles.
        _ => return None,
    })
}

fn retained(value: &V) -> usize {
    match value {
        V::Str(s) => s.len(),
        V::Builtin(s) => s.len(),
        V::Str16(s) => s.len().saturating_mul(2),
        V::BigInt(n) => n.bits().div_ceil(8) as usize,
        _ => 0,
    }
}

fn keys(table: &Table) -> HashSet<Key<'_>> {
    table.slots.iter().flatten().map(|(key_value, _)| key(key_value).expect("valid collection key")).collect()
}

fn bad_handle() -> Fault {
    fault("checkpoint", "Invalid Map, Set, or collection iterator handle", usize::MAX, true)
}

impl Heap {
    pub(super) fn locale_tag(&self, id: usize) -> &'static str {
        match self.0[id].kind {
            Kind::Map => "[object Map]", Kind::Set => "[object Set]",
            Kind::WeakMap => "[object WeakMap]", Kind::WeakSet => "[object WeakSet]",
        }
    }

    pub(super) fn is_weak(&self, id: usize) -> bool {
        self.0.get(id).is_some_and(|table| table.kind.weak())
    }

    pub(super) fn instance_of(&self, id: usize, name: &str) -> bool {
        self.0.get(id).is_some_and(|table| matches!((table.kind, name),
            (Kind::Map, "Map") | (Kind::Set, "Set") | (Kind::WeakMap, "WeakMap") | (Kind::WeakSet, "WeakSet")))
    }

    pub(super) fn clone_table(engine: &Engine, state: &mut State, id: usize, depth: usize) -> R<(V, Vec<(V,V)>)> {
        let source = &state.collections.0[id];
        if source.kind.weak() { return Err(structured_clone::unsupported()); }
        let (kind, len, slots) = (source.kind, source.len, source.slots.len());
        engine.charge_steps(state, 0, depth, slots as u64)?;
        engine.admit(state, TABLE_BYTES.saturating_add(len.saturating_mul(2 * SLOT_BYTES)))?;
        let entries = state.collections.0[id].slots.iter().flatten().cloned().collect();
        let copy = state.collections.0.len();
        state.collections.0.push(Table { kind, slots: Vec::with_capacity(len), len: 0 });
        Ok((V::Collection(copy), entries))
    }

    pub(super) fn append_cloned(engine: &Engine, state: &mut State, id: usize, k: V, v: V) -> R<()> {
        engine.admit(state, retained(&k).saturating_add(retained(&v)))?;
        let table = &mut state.collections.0[id];
        table.slots.push(Some((k,v)));
        table.len += 1;
        Ok(())
    }
    pub(super) fn valid_entries(&self, valid: impl Fn(&V) -> bool) -> bool {
        self.0.iter().flat_map(|table| table.slots.iter().flatten())
            .all(|(key, value)| valid(key) && valid(value))
    }

    pub(super) fn valid_group_map(&self, id: usize, arrays: usize) -> bool {
        self.0.get(id).is_some_and(|table| matches!(table.kind, Kind::Map)
            && table.slots.iter().flatten().all(|(_, value)| matches!(value, V::Array(id) if *id < arrays)))
    }

    pub(super) fn valid_computed_key(&self, id: usize, value: &V) -> bool {
        self.0.get(id).is_some_and(|table| table.kind.map() && table_key(table.kind, value).is_some())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn contains(&self, id: usize) -> bool {
        id < self.0.len()
    }

    pub(super) fn valid_position(&self, id: usize, index: usize) -> bool {
        self.0.get(id).is_some_and(|table| !table.kind.weak() && index <= table.slots.len())
    }

    pub(super) fn visit_edges(&self, id: usize, mutation: Option<&Mutation>, mut visit: impl FnMut(Option<&V>) -> R<()>) -> R<()> {
        let table = self.0.get(id).ok_or_else(bad_handle)?;
        let replacement = match mutation {
            Some(Mutation::Collection(target, index, k, v)) if id == *target => Some((*index, k, v)),
            _ => None,
        };
        for (index, slot) in table.slots.iter().enumerate() {
            if let Some((k, v)) = slot {
                visit(Some(k))?;
                if table.kind.map() {
                    visit(Some(replacement.filter(|(i, _, _)| *i == index).map_or(v, |(_, _, v)| v)))?;
                }
            } else {
                // Tombstones cost work too, including during graph walks.
                visit(None)?;
            }
        }
        if let Some((index, k, v)) = replacement {
            if index == table.slots.len() {
                visit(Some(k))?;
                if table.kind.map() { visit(Some(v))?; }
            }
        }
        Ok(())
    }

    pub(super) fn valid(
        &self, allocated: usize, arrays: &[Vec<V>], objects: &[BTreeMap<String, V>],
        envs: &[Env], regex: Option<&regex::Heap>, max_depth: usize, iterators: &[Cursor],
        errors: &[script_error::Entry],
    ) -> bool {
        let mut bytes = self.0.len().saturating_mul(TABLE_BYTES)
            .saturating_add(cursor_bytes(iterators.len()));
        if bytes > allocated { return false; }
        for table in &self.0 {
            bytes = bytes.saturating_add(table.slots.len().saturating_mul(SLOT_BYTES));
            if bytes > allocated || table.len > table.slots.len() { return false; }
            let mut keys = HashSet::new();
            for (k, v) in table.slots.iter().flatten() {
                bytes = bytes.saturating_add(retained(k)).saturating_add(retained(v));
                let Some(k) = table_key(table.kind, k) else { return false; };
                let Some(value_key) = key(v) else { return false; };
                if bytes > allocated || !keys.insert(k) || matches!(value_key, Key::RegExp(id) if !regex.is_some_and(|r| r.contains(id)))
                    || !table.kind.map() && !matches!(v, V::Undefined)
                { return false; }
            }
            if keys.len() != table.len || keys.into_iter().any(|k| {
                matches!(k, Key::RegExp(id) if !regex.is_some_and(|r| r.contains(id)))
            }) { return false; }
        }
        // Check DAG and depth in linear time. A mutated parent may live in
        // either arena. Only direct collection entries have the data allowlist.
        struct Graph<'a> {
            collections: &'a Heap,
            iterators: &'a [Cursor],
            arrays: &'a [Vec<V>],
            objects: &'a [BTreeMap<String, V>],
            errors: &'a [script_error::Entry],
            heights: [Vec<u16>; 4], // zero = unseen, MAX = on the current path
            limit: usize,
        }
        impl Graph<'_> {
            fn identity(&self, value: &V) -> Option<Option<(usize,usize)>> {
                let (arena, id) = match value {
                    V::Array(id) => (0, *id),
                    V::Object(id) | V::GetterRecord(id) => (1, *id),
                    V::Collection(id) => (2, *id),
                    V::ScriptError(id) => (3, *id),
                    V::Method(receiver, _) if matches!(receiver.as_ref(), V::ScriptError(_)) => return self.identity(receiver),
                    // As with a bound method, the handle retains its target without
                    // adding a data-container level of its own.
                    V::CollectionIterator(id) => match self.iterators.get(*id)?.target {
                        Target::Collection(id) => (2, id),
                        Target::Array { array } => (0, array),
                        Target::Params(_) | Target::Bytes { .. } | Target::Regex { .. } => return Some(None),
                    },
                    V::Method(receiver, name) if matches!(receiver.as_ref(), V::CollectionIterator(_)) => {
                        if name != realm_surface::SELF && !crate::members::allowed(Receiver::CollectionIterator, name) { return None; }
                        return self.identity(receiver);
                    }
                    V::Method(receiver, name) if matches!(receiver.as_ref(), V::Collection(_)) => {
                        let V::Collection(id) = receiver.as_ref() else { unreachable!() };
                        if !collection_method(self.collections.0.get(*id)?.kind.receiver(), name) { return None; }
                        return self.identity(receiver);
                    }
                    _ => return Some(None),
                };
                Some(Some((arena,id)))
            }

            fn visit(&mut self, value: &V, depth: usize) -> Option<usize> {
                let Some(root) = self.identity(value)? else { return Some(0) };
                let mut pending = vec![(root, false)];
                let mut heights = vec![depth];
                while let Some(((arena, id), exiting)) = pending.pop() {
                    let height = if exiting {
                        let h = heights.pop()? + 1;
                        self.heights[arena][id] = h as u16;
                        h
                    } else {
                        match *self.heights[arena].get(id)? {
                            u16::MAX => return None,
                            0 => {
                                if heights.len() > self.limit { return None; }
                                self.heights[arena][id] = u16::MAX;
                                pending.push(((arena,id), true));
                                heights.push(0);
                                let mut edge = |v: &V| {
                                    if let Some(child) = self.identity(v)? { pending.push((child,false)); }
                                    Some(())
                                };
                                match arena {
                                    0 => for v in &self.arrays[id] { edge(v)?; },
                                    1 => for v in self.objects[id].values() { edge(v)?; },
                                    3 => {
                                        if let Some(v) = &self.errors[id].cause { edge(v)?; }
                                        if let Some(id) = self.errors[id].errors { edge(&V::Array(id))?; }
                                    }
                                    _ => for (k,v) in self.collections.0[id].slots.iter().flatten() {
                                        edge(k)?;
                                        if self.collections.0[id].kind.map() { edge(v)?; }
                                    },
                                }
                                continue;
                            }
                            h => h as usize,
                        }
                    };
                    if height + heights.len() - 1 > self.limit { return None; }
                    let parent = heights.last_mut()?;
                    *parent = (*parent).max(height);
                }
                heights.pop()
            }
        }
        let mut graph = Graph {
            collections: self, iterators, arrays, objects, limit: if max_depth < 64 { max_depth } else { 256 },
            errors, heights: [vec![0; arrays.len()], vec![0; objects.len()], vec![0; self.0.len()], vec![0; errors.len()]],
        };
        (0..arrays.len()).all(|id| graph.visit(&V::Array(id), 0).is_some())
            && (0..objects.len()).all(|id| graph.visit(&V::Object(id), 0).is_some())
            && (0..self.0.len()).all(|id| graph.visit(&V::Collection(id), 0).is_some())
            && (0..errors.len()).all(|id| graph.visit(&V::ScriptError(id), 0).is_some())
            && envs.iter().flat_map(|env| env.vars.values()).all(|(v, _)| graph.visit(v, 0).is_some())
    }
}

impl Engine {
    pub(super) async fn collection_construct_generator(&self, callee: V, source: usize, depth: usize) -> R<V> {
        generator::check_consumer(self, source, false, usize::MAX)?;
        let map = matches!(&callee, V::Builtin(name) if name == "Map" || name == "WeakMap");
        let result = self.collection_construct(callee, V::Undefined, depth)?;
        let V::Collection(id) = result else { unreachable!() };
        loop {
            let (item, done) = generator::advance(self, source, depth + 1, false).await?;
            if done { return Ok(result); }
            let inserted = if map {
                self.collection_pair(item).and_then(|(key, value)| self.collection_call(id, "set", &[key, value], depth))
            } else {
                self.collection_call(id, "add", &[item], depth)
            };
            if let Err(error) = inserted {
                return Err(self.close_generator_after_error(source, depth, error).await);
            }
        }
    }

    pub(super) fn collection_data_depth(&self, value: &V, depth: usize) -> R<()> {
        let mut state = self.state.lock().unwrap();
        let mut used = 0;
        let result = validate_graph(self, &state, value, None, depth, &mut used);
        self.charge_steps(&mut state, 0, depth, used)?;
        result
    }

    pub(super) fn validate_mutation(&self, state: &mut State, mutation: &Mutation) -> R<()> {
        if let Mutation::Object(id,_,v) = mutation {
            if !prototype::safe_slot(v) && state.prototypes.values().any(|p| p == id) { return Err(prototype::denied()); }
        }
        let mut used = 0;
        let result = (0..state.arrays.len()).map(V::Array)
            .chain((0..state.objects.len()).map(V::Object))
            .chain((0..state.collections.0.len()).map(V::Collection))
            .chain((0..state.script_errors.len()).map(V::ScriptError))
            .try_for_each(|root| validate_graph(self, state, &root, Some(mutation), 0, &mut used));
        state.steps = state.steps.saturating_add(used);
        if let Err(error) = &result {
            if error.fatal { self.note_fatal(state, error); }
        }
        result
    }

    pub(super) fn collection_member(&self, id: usize, name: String) -> R<V> {
        let mut state = self.state.lock().unwrap();
        let table = state.collections.0.get(id).ok_or_else(bad_handle)?;
        if name == "size" && !table.kind.weak() { return Ok(V::Num(table.len as f64)); }
        if !collection_method(table.kind.receiver(), &name) {
            if table.kind.weak() { return Ok(V::Undefined); }
            return Err(fault("unsupported", "Unsupported Map or Set member", usize::MAX, false));
        }
        self.admit(&mut state, name.len().saturating_add(std::mem::size_of::<V>()))?;
        Ok(V::Method(Box::new(V::Collection(id)), name))
    }

    pub(super) fn collection_construct(&self, callee: V, source: V, depth: usize) -> R<V> {
        self.step(0, depth)?;
        let kind = match callee {
            V::Builtin(name) if name == "Map" => Kind::Map,
            V::Builtin(name) if name == "Set" => Kind::Set,
            V::Builtin(name) if name == "WeakMap" => Kind::WeakMap,
            V::Builtin(name) if name == "WeakSet" => Kind::WeakSet,
            _ => return Err(fault("type", "Only Map and Set can be constructed with 'new'", usize::MAX, false)),
        };
        let id = {
            let mut state = self.state.lock().unwrap();
            self.admit(&mut state, TABLE_BYTES)?;
            let id = state.collections.0.len();
            state.collections.0.push(Table { kind, slots: Vec::new(), len: 0 });
            id
        };
        let insert = |item| {
            let (k, v) = match kind {
                Kind::Map | Kind::WeakMap => self.collection_pair(item)?,
                Kind::Set | Kind::WeakSet => (item, V::Undefined),
            };
            self.collection_call(id, if kind.map() { "set" } else { "add" }, &[k, v], depth)?;
            Ok(())
        };
        match source {
            V::Null | V::Undefined => {}
            V::Array(source) => for item in self.array_snapshot(source)? { insert(item)?; },
            source @ (V::SearchParams(_) | V::ByteCodec(_)) => {
                for item in self.collect_native_items(source, depth)? { insert(item)?; }
            }
            V::Collection(source) => {
                let mut index = 0;
                while let Some(item) = self.collection_next(source, &mut index, depth)? { insert(item)?; }
            }
            V::CollectionIterator(source) => {
                while let Some(item) = self.collection_iterator_advance(source, depth)? { insert(item)?; }
            }
            V::Str(text) => for ch in text.chars() {
                if kind.map() { return Err(pair_error()); }
                self.reserve(4)?;
                insert(self.string(ch.to_string())?)?;
            },
            _ => return Err(fault("type", "Map and Set require a native iterable or collection cursor as input", usize::MAX, false)),
        }
        Ok(V::Collection(id))
    }

    pub(super) fn collection_pair(&self, item: V) -> R<(V, V)> {
        let state = self.state.lock().unwrap();
        let (first, second) = match item {
            V::Array(id) => {
                let pair = state.arrays.get(id).ok_or_else(bad_handle)?;
                (pair.first(), pair.get(1))
            }
            V::Object(id) => {
                let pair = state.objects.get(id).ok_or_else(bad_handle)?;
                (pair.get("0"), pair.get("1"))
            }
            _ => return Err(pair_error()),
        };
        Ok((first.cloned().unwrap_or(V::Undefined), second.cloned().unwrap_or(V::Undefined)))
    }

    fn collection_find(&self, state: &mut State, id: usize, value: &V, depth: usize) -> R<Option<usize>> {
        let kind = state.collections.0[id].kind;
        let Some(candidate) = table_key(kind, value) else { return Ok(None); };
        for i in 0..state.collections.0[id].slots.len() {
            let slot = state.collections.0[id].slots[i].as_ref();
            let cost = slot.map_or(1, |(k, _)| 1 + retained(value).min(retained(k)) as u64 / 16);
            self.charge_steps(state, 0, depth, cost)?;
            if state.collections.0[id].slots[i].as_ref().is_some_and(|(k, _)| table_key(kind, k).as_ref() == Some(&candidate)) {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    pub(super) fn map_computed_lookup(&self, id: usize, value: &V, depth: usize) -> R<Option<V>> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        if !state.collections.valid_computed_key(id, value) {
            return Err(fault("type", "Unsupported key for Map.getOrInsertComputed", usize::MAX, false));
        }
        let found = self.collection_find(&mut state, id, value, depth)?;
        Ok(found.and_then(|i| state.collections.0[id].slots[i].as_ref()).map(|(_, value)| value.clone()))
    }

    pub(super) fn collection_call(&self, id: usize, name: &str, args: &[V], depth: usize) -> R<V> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        let table = state.collections.0.get(id).ok_or_else(bad_handle)?;
        if !collection_method(table.kind.receiver(), name) {
            return Err(fault("unsupported", "Unsupported Map or Set method", usize::MAX, false));
        }
        if crate::members::set_operation(name) {
            let Some(V::Collection(other)) = args.first() else {
                return Err(fault("type", "Set operations require a Set-like operand", usize::MAX, false));
            };
            return self.set_operation(&mut state, id, *other, name, depth);
        }
        let projection = match name {
            "keys" if matches!(table.kind, Kind::Map) => Some(Projection::Keys),
            "keys" | "values" => Some(Projection::Values),
            "entries" => Some(Projection::Entries),
            _ => None,
        };
        if let Some(projection) = projection {
            return self.new_cursor(&mut state, Target::Collection(id), projection).map(V::CollectionIterator);
        }
        let slots = table.slots.len();
        if name == "clear" {
            self.charge_steps(&mut state, 0, depth, slots as u64)?;
            let table = &mut state.collections.0[id];
            table.slots.fill(None);
            table.len = 0;
            return Ok(V::Undefined);
        }
        let first = args.first().unwrap_or(&V::Undefined);
        let found = self.collection_find(&mut state, id, first, depth)?;
        match name {
            "has" => Ok(V::Bool(found.is_some())),
            "get" => Ok(found.and_then(|i| state.collections.0[id].slots[i].as_ref())
                .map_or(V::Undefined, |(_, v)| v.clone())),
            "getOrInsertComputed" => Err(fault("unsupported", "Computed insertion requires callback dispatch", usize::MAX, false)),
            "delete" => {
                if let Some(index) = found {
                    let table = &mut state.collections.0[id];
                    table.slots[index] = None;
                    table.len -= 1;
                }
                Ok(V::Bool(found.is_some()))
            }
            "set" | "add" | "getOrInsert" => {
                if name == "getOrInsert" {
                    if let Some((_, value)) = found.and_then(|i| state.collections.0[id].slots[i].as_ref()) {
                        return Ok(value.clone());
                    }
                }
                let value = if name == "add" { &V::Undefined } else { args.get(1).unwrap_or(&V::Undefined) };
                if table_key(state.collections.0[id].kind, first).is_none() {
                    return Err(fault("type", "Unsupported collection key", usize::MAX, false));
                }
                if key(value).is_none() {
                    return Err(fault("type", "Map and Set entries cannot store callable, tool, work, or iterator handles", usize::MAX, false));
                }
                if found.is_some() && name == "add" { return Ok(V::Collection(id)); }
                let index = found.unwrap_or(slots);
                let first = if matches!(first, V::Num(n) if *n == 0.0) { V::Num(0.0) } else { first.clone() };
                self.admit(&mut state, SLOT_BYTES.saturating_add(retained(&first)).saturating_add(retained(value)))?;
                let mutation = Mutation::Collection(id, index, first, value.clone());
                self.validate_mutation(&mut state, &mutation)?;
                let Mutation::Collection(_, _, k, v) = mutation else { unreachable!() };
                let table = &mut state.collections.0[id];
                if found.is_some() {
                    table.slots[index].as_mut().expect("existing slot").1 = v;
                } else {
                    table.slots.push(Some((k, v)));
                    table.len += 1;
                }
                Ok(if name == "getOrInsert" { value.clone() } else { V::Collection(id) })
            }
            _ => unreachable!(),
        }
    }

    fn set_operation(&self, state: &mut State, id: usize, other: usize, name: &str, depth: usize) -> R<V> {
        let left = state.collections.0.get(id).ok_or_else(bad_handle)?;
        let right = state.collections.0.get(other).ok_or_else(bad_handle)?;
        if right.kind.weak() { return Err(fault("type", "Expected a native Set or Map", usize::MAX, false)); }
        let cap = left.len.saturating_add(right.len);
        self.admit(state, cap.saturating_mul(128).saturating_add(128))?;
        let mut cost = 0u64;
        let mut retained_keys = 0usize;
        for id in [id, other] {
            let slots = &state.collections.0[id].slots;
            self.charge_steps(state, 0, depth, slots.len() as u64)?;
            for (value, _) in state.collections.0[id].slots.iter().flatten() {
                cost = cost.saturating_add(1 + (retained(value) as u64).div_ceil(16));
                retained_keys = retained_keys.saturating_add(retained(value));
            }
        }
        self.charge_steps(state, 0, depth, cost.saturating_mul(3))?;
        let predicate = matches!(name, "isSubsetOf" | "isSupersetOf" | "isDisjointFrom");
        if !predicate {
            let max_items = match name {
                "intersection" => state.collections.0[id].len.min(state.collections.0[other].len),
                "difference" => state.collections.0[id].len,
                _ => cap,
            };
            self.admit(state, TABLE_BYTES.saturating_add(max_items.saturating_mul(SLOT_BYTES)).saturating_add(retained_keys))?;
        }
        let left = &state.collections.0[id];
        let right = &state.collections.0[other];
        let left_keys = keys(left);
        let right_keys = keys(right);
        match name {
            "isSubsetOf" => return Ok(V::Bool(left_keys.is_subset(&right_keys))),
            "isSupersetOf" => return Ok(V::Bool(left_keys.is_superset(&right_keys))),
            "isDisjointFrom" => return Ok(V::Bool(left_keys.is_disjoint(&right_keys))),
            _ => {}
        }
        let mut slots = Vec::new();
        let mut add = |value: &V| {
            slots.push(Some((value.clone(), V::Undefined)));
        };
        if name == "intersection" && right.len < left.len {
            for (value, _) in right.slots.iter().flatten() {
                if left_keys.contains(&key(value).expect("valid collection key")) { add(value); }
            }
        } else {
            for (value, _) in left.slots.iter().flatten() {
                let present = right_keys.contains(&key(value).expect("valid collection key"));
                if name == "union" || present == (name == "intersection") { add(value); }
            }
        }
        if matches!(name, "union" | "symmetricDifference") {
            for (value, _) in right.slots.iter().flatten() {
                if !left_keys.contains(&key(value).expect("valid collection key")) { add(value); }
            }
        }
        // Every key already fits under a collection root; the new Set cannot introduce a cycle.
        let len = slots.len();
        let result = state.collections.0.len();
        state.collections.0.push(Table { kind: Kind::Set, slots, len });
        Ok(V::Collection(result))
    }

    pub(super) fn collect_native_items(&self, source: V, depth: usize) -> R<Vec<V>> {
        let (id, cursor) = match source {
            V::ByteCodec(id) => return self.byte_values(id, depth),
            V::SearchParams(id) => {
                // Snapshot once; repeatedly pulling a linked cursor rescans its query.
                let pairs = self.params_snapshot(&mut self.state.lock().unwrap(), id, depth)?;
                self.reserve(pairs.len().saturating_mul(128))?;
                return pairs.into_iter().map(|(key, value)| {
                    self.array(vec![V::Str(Arc::new(key)), V::Str(Arc::new(value))])
                }).collect();
            }
            V::Collection(id) => (id, false),
            V::CollectionIterator(id) => (id, true),
            _ => unreachable!("source was checked by caller"),
        };
        let mut index = 0;
        let mut values = Vec::new();
        loop {
            let item = if cursor {
                self.collection_iterator_advance(id, depth)?
            } else {
                self.collection_next(id, &mut index, depth)?
            };
            let Some(item) = item else { return Ok(values); };
            self.reserve(64usize.saturating_add(literal_spread::owned_clone_bytes(&item)))?;
            values.push(item);
        }
    }

    pub(super) fn collection_callback_args(&self, id: usize, index: &mut usize, depth: usize) -> R<Option<Vec<V>>> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        if !state.collections.valid_position(id, *index) { return Err(bad_handle()); }
        let item = self.collection_pull(&mut state, id, index, Projection::Entries, depth)?;
        let Some((key, Some(value))) = item else { return Ok(None); };
        self.admit(&mut state, 3 * std::mem::size_of::<V>())?;
        Ok(Some(vec![value, key, V::Collection(id)]))
    }

    pub(super) fn collection_next(&self, id: usize, index: &mut usize, depth: usize) -> R<Option<V>> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        let projection = state.collections.0.get(id).ok_or_else(bad_handle)?.kind.default_projection()?;
        let item = self.collection_pull(&mut state, id, index, projection, depth)?;
        drop(state);
        self.collection_item(item)
    }

    fn new_cursor(&self, state: &mut State, target: Target, projection: Projection) -> R<usize> {
        self.admit(state, ITERATOR_BYTES)?;
        let id = state.collection_iterators.len();
        state.collection_iterators.push(Cursor { target, projection, position: Some(0), delegate_waits: BTreeMap::new() });
        Ok(id)
    }

    pub(super) fn collection_default_iterator(&self, id: usize, depth: usize) -> R<usize> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        let projection = state.collections.0.get(id).ok_or_else(bad_handle)?.kind.default_projection()?;
        self.new_cursor(&mut state, Target::Collection(id), projection)
    }

    pub(super) fn params_iterator(&self, target: web_url::ParamsId, projection: Projection, depth: usize) -> R<usize> {
        self.step(0, depth)?;
        self.new_cursor(&mut self.state.lock().unwrap(), Target::Params(target), projection)
    }

    pub(super) fn bytes_iterator(&self, id: usize, projection: Projection, depth: usize) -> R<V> {
        self.byte_cursor(id, projection, depth).map(V::CollectionIterator)
    }

    pub(super) fn byte_cursor(&self, id: usize, projection: Projection, depth: usize) -> R<usize> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        if state.byte_codecs.elements(id).is_none() { return Err(fault("type", "Expected iterable Uint8Array bytes", usize::MAX, false)); }
        self.new_cursor(&mut state, Target::Bytes { bytes: id }, projection)
    }

    pub(super) fn array_iterator(&self, id: usize, projection: Projection, depth: usize) -> R<V> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        state.arrays.get(id).ok_or_else(bad_handle)?;
        self.new_cursor(&mut state, Target::Array { array: id }, projection).map(V::CollectionIterator)
    }

    pub(super) fn collection_iterator_member(&self, id: usize, name: String) -> R<V> {
        if !crate::members::allowed(Receiver::CollectionIterator, &name) {
            return Err(fault("unsupported", "Unsupported collection iterator member", usize::MAX, false));
        }
        let mut state = self.state.lock().unwrap();
        state.collection_iterators.get(id).ok_or_else(bad_handle)?;
        self.admit(&mut state, name.len().saturating_add(std::mem::size_of::<V>()))?;
        Ok(V::Method(Box::new(V::CollectionIterator(id)), name))
    }

    pub(super) fn regex_iterator(&self, target: regex::MatchCursor, position: Option<usize>) -> R<V> {
        let mut state = self.state.lock().unwrap();
        self.admit(&mut state, target.retained_bytes())?;
        let id = self.new_cursor(&mut state, Target::Regex { regex: target }, Projection::Values)?;
        state.collection_iterators[id].position = position;
        Ok(V::CollectionIterator(id))
    }

    pub(super) fn collection_iterator_next(&self, id: usize, depth: usize) -> R<V> {
        let item = self.collection_iterator_advance(id, depth)?;
        self.object(BTreeMap::from([
            ("done".into(), V::Bool(item.is_none())),
            ("value".into(), item.unwrap_or(V::Undefined)),
        ]))
    }

    pub(super) fn collection_iterator_advance(&self, id: usize, depth: usize) -> R<Option<V>> {
        self.step(0, depth)?;
        let mut state = self.state.lock().unwrap();
        let cursor = state.collection_iterators.get(id).ok_or_else(bad_handle)?;
        let Some(mut position) = cursor.position else { return Ok(None); };
        let projection = cursor.projection;
        let item = match cursor.target.clone() {
            Target::Collection(id) => self.collection_pull(&mut state, id, &mut position, projection, depth)?,
            Target::Params(id) => {
                let item = self.params_pull(&mut state, id, position, projection, depth)?;
                position += usize::from(item.is_some());
                item
            }
            Target::Bytes { bytes } => {
                let heap = &state.byte_codecs;
                heap.element(bytes,position).map(|byte| {
                    let key = V::Num(position as f64);
                    let value = V::Num(byte);
                    position += 1;
                    match projection {
                        Projection::Keys => (key, None),
                        Projection::Values => (value, None),
                        Projection::Entries => (key, Some(value)),
                    }
                })
            }
            Target::Array { array } => {
                state.arrays.get(array).ok_or_else(bad_handle)?.get(position).map(|value| {
                    let key = V::Num(position as f64);
                    position += 1;
                    match projection {
                        Projection::Keys => (key, None),
                        Projection::Values => (value.clone(), None),
                        Projection::Entries => (key, Some(value.clone())),
                    }
                })
            }
            Target::Regex { mut regex } => {
                drop(state);
                let item = self.regexp_cursor_next(&mut regex, position, depth)?;
                let mut state = self.state.lock().unwrap();
                let cursor = &mut state.collection_iterators[id];
                cursor.target = Target::Regex { regex };
                cursor.position = item.as_ref().map(|(_, next)| *next);
                return Ok(item.map(|(value, _)| value));
            }
        };
        state.collection_iterators[id].position = item.as_ref().map(|_| position);
        drop(state);
        self.collection_item(item)
    }

    fn collection_pull(
        &self, state: &mut State, id: usize, index: &mut usize, projection: Projection, depth: usize,
    ) -> R<Option<(V, Option<V>)>> {
        let len = state.collections.0.get(id).ok_or_else(bad_handle)?.slots.len();
        while *index < len {
            self.charge_steps(state, 0, depth, 1)?;
            let table = &state.collections.0[id];
            let slot = table.slots[*index].as_ref();
            *index += 1;
            if let Some((k, v)) = slot {
                let v = if matches!(table.kind, Kind::Set) { k } else { v };
                return Ok(Some(match projection {
                    Projection::Keys => (k.clone(), None),
                    Projection::Values => (v.clone(), None),
                    Projection::Entries => (k.clone(), Some(v.clone())),
                }));
            }
        }
        Ok(None)
    }

    fn collection_item(&self, item: Option<(V, Option<V>)>) -> R<Option<V>> {
        match item {
            None => Ok(None),
            Some((value, None)) => Ok(Some(value)),
            Some((key, Some(value))) => {
                self.reserve(128)?;
                self.array(vec![key, value]).map(Some)
            }
        }
    }
}

fn pair_error() -> Fault {
    fault("type", "Input entries must be native arrays or records", usize::MAX, false)
}