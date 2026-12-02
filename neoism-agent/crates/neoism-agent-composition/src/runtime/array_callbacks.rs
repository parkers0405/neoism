//! Shared iteration semantics for the ordinary evaluator and durable calls.
use super::*;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) enum Method {
    Map,
    Filter,
    FlatMap,
    Find,
    FindIndex,
    Some,
    Every,
    Reduce,
    GroupBy,
    MapGroupBy,
    ToSorted,
    ToSortedBytes,
    Sort,
    FindLast,
    FindLastIndex,
    ReduceRight,
    ForEach,
    From,
    FromGenerator,
    FromBytes,
    FromBytesGenerator,
    FromWide(crate::members::Wide),
    FromWideGenerator(crate::members::Wide),
    CollectionForEach,
    MapCompute,
    SearchParamsForEach,
}

pub(super) enum ArrayFrom {
    Copy(V),
    Map(Iteration),
}

pub(super) fn snapshot_array_like(engine: &Engine, id: usize, depth: usize) -> R<Vec<V>> {
    let mut state = engine.state.lock().unwrap();
    if let Some(V::Str(text)) = state.objects[id].get("length") {
        let bytes = text.len() as u64;
        engine.charge_steps(&mut state, 0, depth, bytes)?;
    }
    let len = array_offset(state.objects[id].get("length").unwrap_or(&V::Undefined))?
        .clamp(0.0, MAX_SAFE_INTEGER) as usize;
    engine.charge_steps(&mut state, 0, depth, len as u64)?;
    engine.admit(&mut state, len.saturating_mul(96))?;
    let mut values = Vec::with_capacity(len);
    for index in 0..len {
        let key = index.to_string();
        let value = state.objects[id].get(&key).unwrap_or(&V::Undefined);
        let bytes = literal_spread::owned_clone_bytes(value);
        engine.admit(&mut state, bytes)?;
        values.push(state.objects[id].get(&key).cloned().unwrap_or(V::Undefined));
    }
    Ok(values)
}

impl Method {
    fn pulls_generator(self) -> bool {
        matches!(self, Self::FromGenerator | Self::FromBytesGenerator | Self::FromWideGenerator(_))
    }

    fn produces_bytes(self) -> bool {
        matches!(self, Self::FromBytes | Self::FromBytesGenerator)
    }

    pub(super) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "map" => Self::Map,
            "filter" => Self::Filter,
            "flatMap" => Self::FlatMap,
            "find" => Self::Find,
            "findIndex" => Self::FindIndex,
            "findLast" => Self::FindLast,
            "findLastIndex" => Self::FindLastIndex,
            "some" => Self::Some,
            "every" => Self::Every,
            "reduce" => Self::Reduce,
            "reduceRight" => Self::ReduceRight,
            "forEach" => Self::ForEach,
            "toSorted" => Self::ToSorted,
            "sort" => Self::Sort,
            _ => return None,
        })
    }

    fn reverse(self) -> bool {
        matches!(self, Self::FindLast | Self::FindLastIndex | Self::ReduceRight)
    }

    fn reduce(self) -> bool {
        matches!(self, Self::Reduce | Self::ReduceRight)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct ByteReceiver(#[serde(deserialize_with = "byte_codec::saved_uint8")] usize);

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Iteration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    byte_walk: Option<ByteReceiver>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    map_error: Option<Fault>,
    method: Method,
    // For CollectionForEach this is a collection arena index, not an array.
    array: usize,
    items: Vec<V>,
    index: usize,
    pub(super) callback: V,
    output: Vec<V>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<bool>,
    accumulator: V,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<String, Vec<V>>,
    // Older iteration checkpoints don't have a merge cursor. For toSorted,
    // `items` and `output` are the two fixed-size merge buffers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sort: Option<array_sort::Merge>,
}

impl Iteration {
    pub(super) fn valid_collection_cursor(&self, state: &State, in_flight: bool) -> bool {
        if self.map_error.is_some() && !(self.byte_walk.is_some() && matches!(self.method, Method::Map)) { return false; }
        if let Some(ByteReceiver(id)) = self.byte_walk {
            if self.array != id { return false; }
            if !state.byte_codecs.is_uint8(self.array) || !Self::byte_callable(&self.callback) || !self.skipped.is_empty() || !self.groups.is_empty() { return false; }
            if !matches!(self.method, Method::ToSortedBytes) {
                let is_byte = |v: &V| matches!(v,V::Num(n) if n.fract()==0.0 && (0.0..=255.0).contains(n));
                return self.sort.is_none() && self.index <= self.items.len() && (!in_flight || self.index < self.items.len())
                    && state.byte_codecs.bytes(self.array).is_some_and(|b| b.len()==self.items.len())
                    && self.items.iter().all(is_byte) && self.output.iter().all(is_byte)
                    && match self.method {
                        Method::Map => self.output.len()==self.index,
                        Method::Filter => self.output.len()<=self.index,
                        Method::Some | Method::Every | Method::Find | Method::FindLast | Method::FindIndex | Method::FindLastIndex | Method::ForEach | Method::Reduce | Method::ReduceRight => self.output.is_empty(),
                        _ => false,
                    };
            }
        }
        if !self.skipped.is_empty() && !match self.method {
            Method::Map => self.index == self.output.len() && sparse::valid_mask(&self.skipped, &self.output),
            Method::Sort => self.skipped.len() == self.items.len(),
            _ => false,
        } { return false; }
        if matches!(self.method, Method::ToSortedBytes) {
            return self.index == 0 && self.items.len() <= byte_codec::MAX_BYTES
                && state.byte_codecs.bytes(self.array).is_some_and(|bytes| bytes.len() == self.items.len())
                && (matches!(&self.callback, V::Function(f, ..) if !f.asynchronous && !f.generator) || self.byte_walk.is_some() && Self::byte_callable(&self.callback))
                && matches!(self.accumulator, V::Undefined) && self.groups.is_empty()
                && self.sort.as_ref().is_some_and(|sort| sort.valid_byte_comparison(&self.items, &self.output, in_flight));
        }
        if matches!(self.method, Method::MapCompute) {
            return self.index == 0 && self.items.len() == 1
                && state.collections.valid_computed_key(self.array, &self.items[0])
                && matches!(&self.callback, V::Function(f, ..) if !f.asynchronous && !f.generator)
                && self.output.is_empty() && matches!(self.accumulator, V::Undefined)
                && self.groups.is_empty() && self.sort.is_none();
        }
        if matches!(self.method, Method::Sort) && self.array >= state.arrays.len() {
            return false;
        }
        if self.method.produces_bytes() && (self.output.len() > byte_codec::MAX_BYTES
            || self.output.iter().any(|v| !matches!(v, V::Num(n) if (0.0..=255.0).contains(n) && n.fract() == 0.0))) {
            return false;
        }
        if self.method.pulls_generator() {
            if let Method::FromWideGenerator(k) = self.method { if !self.valid_wide_output(k) { return false; } }
            return state.generators.get(self.array).is_some_and(|slot| !slot.is_async())
                && self.items.is_empty() && self.output.len() == self.index
                && matches!(self.accumulator, V::Undefined) && self.groups.is_empty() && self.sort.is_none();
        }
        if let Method::FromWide(k) = self.method { if !self.valid_wide_output(k) || self.items.len() > byte_codec::MAX_BYTES/k.size() { return false; } }
        if matches!(self.method, Method::FromBytes | Method::FromWide(_)) {
            return self.array < state.arrays.len() && self.index <= self.items.len()
                && self.items.len() <= byte_codec::MAX_BYTES && self.output.len() == self.index
                && matches!(self.accumulator, V::Undefined) && self.groups.is_empty() && self.sort.is_none();
        }
        if matches!(self.method, Method::SearchParamsForEach) {
            return matches!(self.accumulator, V::SearchParams(id) if id.valid(state) && self.items.len() / 2 <= id.max_position())
                && self.array == 0 && self.items.len() % 2 == 0 && self.index <= self.items.len() / 2
                && self.items.iter().all(|value| matches!(value, V::Str(_))) && self.output.is_empty()
                && self.groups.is_empty() && self.sort.is_none();
        }
        if matches!(self.method, Method::MapGroupBy) {
            return matches!(self.accumulator, V::Collection(id) if state.collections.valid_group_map(id, state.arrays.len()))
                && self.array < state.arrays.len() && self.index <= self.items.len()
                && self.output.is_empty() && self.groups.is_empty() && self.sort.is_none();
        }
        !matches!(self.method, Method::CollectionForEach)
            || (state.collections.valid_position(self.array, self.index)
                && self.items.is_empty() && self.output.is_empty() && self.groups.is_empty()
                && matches!(self.accumulator, V::Undefined) && self.sort.is_none())
    }

    pub(super) fn map_compute(engine: &Engine, map: usize, args: Vec<V>, depth: usize) -> R<Result<V, Self>> {
        let mut args = args.into_iter();
        let mut key = args.next().unwrap_or(V::Undefined);
        let callback = args.next().unwrap_or(V::Undefined);
        if !matches!(&callback, V::Function(f, ..) if !f.asynchronous && !f.generator) {
            return Err(fault("type", "Map.getOrInsertComputed requires a synchronous script closure", usize::MAX, false));
        }
        if matches!(key, V::Num(n) if n == 0.0) { key = V::Num(0.0); }
        if let Some(value) = engine.map_computed_lookup(map, &key, depth)? { return Ok(Ok(value)); }
        engine.reserve(192)?;
        Ok(Err(Self { byte_walk: None, map_error: None, method: Method::MapCompute, array: map, items: vec![key], index: 0, callback,
            output: Vec::new(), skipped: vec![], accumulator: V::Undefined, groups: BTreeMap::new(), sort: None }))
    }

    pub(super) fn collection_for_each(engine: &Engine, receiver: V, args: Vec<V>, depth: usize) -> R<Self> {
        let callback = args.into_iter().next().unwrap_or(V::Undefined);
        if !matches!(callback, V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. }) {
            return Err(fault("type", "Collection forEach requires a callable callback", usize::MAX, false));
        }
        engine.reserve(128)?;
        let (method, array, accumulator, items) = match receiver {
            V::Collection(id) => (Method::CollectionForEach, id, V::Undefined, Vec::new()),
            V::SearchParams(id) => {
                let mut state = engine.state.lock().unwrap();
                let pairs = engine.params_snapshot(&mut state, id, depth)?;
                engine.admit(&mut state, pairs.len().saturating_mul(2 * (std::mem::size_of::<V>() + 32)))?;
                let items = pairs.into_iter().flat_map(|(key, value)| [V::Str(Arc::new(key)), V::Str(Arc::new(value))]).collect();
                (Method::SearchParamsForEach, 0, receiver, items)
            }
            _ => unreachable!("checked forEach receiver"),
        };
        Ok(Self { byte_walk: None, map_error: None, method, array, items, index: 0,
            callback, output: Vec::new(), skipped: vec![], accumulator, groups: BTreeMap::new(), sort: None })
    }

    pub(super) fn new(engine: &Engine, method: Method, array: usize, args: Vec<V>, depth: usize) -> R<Self> {
        if matches!(method, Method::Sort) { engine.state.lock().unwrap().check_array_method(array, None)?; }
        let mut args = args.into_iter();
        let callback = args.next().unwrap_or(V::Undefined);
        if matches!(method, Method::FindLast | Method::FindLastIndex | Method::ReduceRight | Method::ForEach)
            && !matches!(callback, V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. })
        {
            return Err(fault("type", "Array method requires a callable callback", usize::MAX, false));
        }
        let (items, output, sort) = if matches!(method, Method::ToSorted | Method::Sort) {
            let (items, scratch, merge) = array_sort::Merge::capture(engine, array, &callback, matches!(method, Method::Sort), depth)?;
            (items, scratch, Some(merge))
        } else {
            let items = engine.array_snapshot(array)?;
            engine.reserve(items.len().saturating_mul(64))?;
            (items, Vec::new(), None)
        };
        let (index, accumulator) = if method.reduce() {
            match args.next() {
                Some(value) => (0, value),
                None => {
                    let s = engine.state.lock().unwrap();
                    let n = (0..items.len()).find(|&n| !s.hole(array, if method.reverse() { items.len()-1-n } else { n }))
                        .ok_or_else(|| fault("type", "Reduce of empty array without initial value", usize::MAX, false))?;
                    (n+1, items[if method.reverse() { items.len()-1-n } else { n }].clone())
                }
            }
        } else {
            (0, V::Undefined)
        };
        let skipped = if matches!(method, Method::Sort) {
            engine.state.lock().unwrap().holes.get(&array).cloned().unwrap_or_default()
        } else { vec![] };
        Ok(Self { byte_walk: None, map_error: None, method, array, items, index, callback, output, skipped, accumulator, groups: BTreeMap::new(), sort })
    }

    fn byte_callable(callback: &V) -> bool {
        matches!(callback, V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. })
    }

    pub(super) fn uint8(engine: &Engine, id: usize, name: &str, args: &[V], depth: usize) -> R<Self> {
        let callback = args.first().cloned().unwrap_or(V::Undefined);
        if !Self::byte_callable(&callback) {
            return Err(fault("type", "Uint8Array requires a callable callback", usize::MAX, false));
        }
        if name == "sort" {
            let (items, output, sort) = array_sort::Merge::capture_bytes(engine, id, depth)?;
            return Ok(Self { byte_walk: Some(ByteReceiver(id)), map_error: None, method: Method::ToSortedBytes, array: id, items, index: 0, callback, output, skipped: vec![], accumulator: V::Undefined, groups: BTreeMap::new(), sort: Some(sort) });
        }
        let method = Method::named(name).ok_or_else(array_sort::invalid)?;
        let callback = match callback {
            V::Function(f,env,id) if !method.reduce() && classes::method(&f) => V::Function(f,engine.receiver_env(env,args.get(1).cloned().unwrap_or(V::Undefined))?,id),
            other => other,
        };
        let items = engine.byte_values(id, depth)?;
        if matches!(method, Method::Map | Method::Filter) { engine.reserve(items.len()*std::mem::size_of::<V>())?; }
        let (index, accumulator) = if !method.reduce() { (0,V::Undefined) }
            else if let Some(acc) = args.get(1) { (0,acc.clone()) }
            else { (1, (if method.reverse() {items.last()} else {items.first()}).cloned().ok_or_else(|| fault("type","Reduce of empty Uint8Array without initial value", usize::MAX,false))?) };
        Ok(Self { byte_walk: Some(ByteReceiver(id)), map_error: None, method, array: id, items, index, callback, output: vec![], skipped: vec![], accumulator, groups: BTreeMap::new(), sort: None })
    }

    pub(super) fn sort_bytes(engine: &Engine, id: usize, callback: V, depth: usize) -> R<Self> {
        if !matches!(&callback, V::Function(f, ..) if !f.asynchronous && !f.generator) {
            return Err(fault("type", "Uint8Array.toSorted comparator must be a synchronous script closure", usize::MAX, false));
        }
        let (items, output, sort) = array_sort::Merge::capture_bytes(engine, id, depth)?;
        Ok(Self { byte_walk: None, map_error: None, method: Method::ToSortedBytes, array: id, items, index: 0, callback, output,
            skipped: vec![], accumulator: V::Undefined, groups: BTreeMap::new(), sort: Some(sort) })
    }

    fn current_index(&self) -> Option<usize> {
        if self.method.reverse() {
            self.items.len().checked_sub(self.index)?.checked_sub(1)
        } else {
            (self.index < self.items.len()).then_some(self.index)
        }
    }

    pub(super) fn group_by(engine: &Engine, args: Vec<V>, depth: usize, map: bool) -> R<Self> {
        let mut args = args.into_iter();
        let source = args.next().unwrap_or(V::Undefined);
        let callback = args.next().unwrap_or(V::Undefined);
        if !matches!(callback, V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. }) {
            return Err(fault("type", "groupBy requires a callable callback", usize::MAX, false));
        }
        let array = match source {
            V::Array(id) => id,
            source @ (V::Str(_) | V::ByteCodec(_) | V::SearchParams(_) | V::Collection(_) | V::CollectionIterator(_)) => {
                let V::Array(id) = Self::iterable_array(engine, source, depth)? else { unreachable!() };
                id
            }
            _ => return Err(fault("type", "groupBy requires an array, string, native iterable or collection cursor", usize::MAX, false)),
        };
        let mut iteration = Self::new(engine, if map { Method::MapGroupBy } else { Method::GroupBy }, array, vec![callback], depth)?;
        if map {
            iteration.accumulator = engine.collection_construct(V::Builtin("Map".into()), V::Undefined, depth)?;
        }
        Ok(iteration)
    }

    fn iterable_array(engine: &Engine, source: V, depth: usize) -> R<V> {
        let items = match source {
            V::Str(text) => engine.characters(&text, 0, depth)?,
            other => engine.collect_native_items(other, depth)?,
        };
        engine.array(items)
    }

    fn valid_wide_output(&self,k:crate::members::Wide) -> bool {
        self.output.len() <= byte_codec::MAX_BYTES/k.size() && self.output.iter().all(|v| matches!(v,V::Num(_)))
    }

    pub(super) fn from_source(engine: &Engine, args: Vec<V>, depth: usize, name: &str) -> R<ArrayFrom> {
        let wide = crate::members::Wide::from_static(name);
        let bytes = wide.is_some() || name == "Uint8Array.from";
        let mut args = args.into_iter();
        let source = args.next().unwrap_or(V::Undefined);
        let callback = args.next().unwrap_or(V::Undefined);
        let mapping = !matches!(callback, V::Undefined);
        if mapping && !matches!(callback, V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. }) {
            return Err(fault("type", "The conversion mapper must be callable", usize::MAX, false));
        }
        let array = match source {
            V::Array(id) if mapping || bytes => id,
            V::Bool(_) | V::Num(_) | V::BigInt(_) | V::ArrayBuffer(_) if wide.is_some() => {
                return engine.wide_values(wide.unwrap(), &[], depth).map(ArrayFrom::Copy);
            }
            V::Array(id) => return engine.array(engine.array_snapshot(id)?).map(ArrayFrom::Copy),
            V::Generator(id) => {
                generator::check_consumer(engine, id, false, usize::MAX)?;
                engine.reserve(128)?;
                return Ok(ArrayFrom::Map(Self { byte_walk: None, map_error: None, method: if let Some(k)=wide {Method::FromWideGenerator(k)} else if bytes { Method::FromBytesGenerator } else { Method::FromGenerator }, array: id, items: Vec::new(),
                    index: 0, callback, output: Vec::new(), skipped: vec![], accumulator: V::Undefined, groups: BTreeMap::new(), sort: None }));
            }
            source @ (V::Str(_) | V::ByteCodec(_) | V::SearchParams(_) | V::Collection(_) | V::CollectionIterator(_)) => {
                let array = Self::iterable_array(engine, source, depth)?;
                if !mapping && !bytes { return Ok(ArrayFrom::Copy(array)); }
                let V::Array(id) = array else { unreachable!() };
                id
            }
            V::Object(id) => {
                let array = engine.array(snapshot_array_like(engine, id, depth)?)?;
                if !mapping && !bytes { return Ok(ArrayFrom::Copy(array)); }
                let V::Array(id) = array else { unreachable!() };
                id
            }
            _ => return Err(fault("type", "Conversion requires an array, string, array-like object, native iterable or cursor, or synchronous generator", usize::MAX, false)),
        };
        if bytes {
            Engine::codec_size(engine.state.lock().unwrap().arrays[array].len().saturating_mul(wide.map_or(1,crate::members::Wide::size)))?;
            if !mapping {
                return engine.codec_construct(wide.map_or("Uint8Array",crate::members::Wide::name), &V::Array(array), &V::Undefined, &V::Undefined, depth).map(ArrayFrom::Copy);
            }
        }
        Self::new(engine, if let Some(k)=wide {Method::FromWide(k)} else if bytes { Method::FromBytes } else { Method::From }, array, vec![callback], depth).map(ArrayFrom::Map)
    }

    pub(super) async fn next_args(&mut self, engine: &Engine, depth: usize) -> R<Option<Vec<V>>> {
        if matches!(self.method, Method::MapCompute) {
            engine.step(0, depth)?;
            engine.reserve(64)?;
            return Ok(Some(self.items.clone()));
        }
        if self.method.pulls_generator() {
            engine.reserve(2 * std::mem::size_of::<V>())?;
            let (value, done) = generator::advance(engine, self.array, depth + 1, false).await?;
            return Ok((!done).then(|| vec![value, V::Num(self.index as f64)]));
        }
        if matches!(self.method, Method::SearchParamsForEach) {
            let V::SearchParams(id) = self.accumulator else { unreachable!("validated cursor") };
            let Some(key) = self.items.get(self.index * 2) else { return Ok(None); };
            let value = &self.items[self.index * 2 + 1];
            engine.step(0, depth)?;
            engine.reserve(3 * std::mem::size_of::<V>())?;
            self.index += 1;
            return Ok(Some(vec![value.clone(), key.clone(), V::SearchParams(id)]));
        }
        if matches!(self.method, Method::CollectionForEach) {
            return engine.collection_callback_args(self.array, &mut self.index, depth);
        }
        if matches!(self.method, Method::ToSorted | Method::Sort | Method::ToSortedBytes) {
            return self.sort.as_mut().ok_or_else(array_sort::invalid)?
                .next_args(engine, &mut self.items, &mut self.output, &self.callback, depth);
        }
        let index = loop {
            let Some(i) = self.current_index() else { return Ok(None); };
            if self.byte_walk.is_some() {
                let state = engine.state.lock().unwrap();
                let v = state.byte_codecs.bytes(self.array).and_then(|b| b.get(i)).ok_or_else(array_sort::invalid)?;
                self.items[i] = V::Num(f64::from(*v));
                break i;
            }
            if !matches!(self.method, Method::Map | Method::ForEach | Method::Filter | Method::Some | Method::Every | Method::Reduce | Method::ReduceRight | Method::FlatMap | Method::Find | Method::FindLast | Method::FindIndex | Method::FindLastIndex) { break i; }
            let s = engine.state.lock().unwrap();
            let slots = s.arrays.get(self.array).ok_or_else(array_sort::invalid)?;
            let slot = slots.get(i);
            if (slot.is_some() && !s.hole(self.array, i)) || matches!(self.method, Method::Find | Method::FindLast | Method::FindIndex | Method::FindLastIndex) {
                self.items[i] = slot.cloned().unwrap_or(V::Undefined);
                break i;
            }
            drop(s);
            engine.step(0, depth)?;
            if matches!(self.method, Method::Map) {
                self.skipped.resize(self.output.len(), false);
                self.skipped.push(true);
                self.output.push(V::Undefined);
            }
            self.index += 1;
        };
        let value = &self.items[index];
        engine.step(0, depth)?;
        let index = V::Num(index as f64);
        let array = if self.byte_walk.is_some() { V::ByteCodec(self.array) } else { V::Array(self.array) };
        Ok(Some(if self.method.reduce() {
            vec![self.accumulator.clone(), value.clone(), index, array]
        } else if matches!(self.method, Method::GroupBy | Method::MapGroupBy | Method::From | Method::FromBytes | Method::FromWide(_)) {
            vec![value.clone(), index]
        } else {
            vec![value.clone(), index, array]
        }))
    }

    // Commit the current index only after its callback has returned.
    pub(super) fn accept(&mut self, engine: &Engine, result: V, depth: usize) -> R<Option<V>> {
        if matches!(self.method, Method::MapCompute) {
            // A callback insertion of the same key is overwritten, as in PsychoScript.
            engine.collection_call(self.array, "set", &[self.items[0].clone(), result.clone()], depth)?;
            return Ok(Some(result));
        }
        let result = if self.byte_walk.is_some() && matches!(self.method, Method::Map) {
            match engine.builtin_number(&result, depth) {
                Ok(n) => V::Num(f64::from(byte_codec::wrap_byte(n))),
                Err(e) if !e.fatal => { self.map_error = Some(e); V::Num(0.0) }
                Err(e) => return Err(e),
            }
        } else if self.byte_walk.is_some() && matches!(self.method, Method::ToSortedBytes) {
            V::Num(engine.builtin_number(&result, depth)?)
        } else if self.method.produces_bytes() {
            Engine::codec_size(self.output.len() + 1)?;
            V::Num(f64::from(byte_codec::to_byte(&result)?))
        } else if let Method::FromWide(k) | Method::FromWideGenerator(k) = self.method {
            Engine::codec_size((self.output.len()+1).saturating_mul(k.size()))?;
            V::Num(engine.builtin_number(&result,depth)?)
        } else { result };
        if self.method.pulls_generator() {
            engine.reserve(64)?;
            self.output.push(result);
            self.index += 1;
            return Ok(None);
        }
        if matches!(self.method, Method::CollectionForEach | Method::SearchParamsForEach) { return Ok(None); }
        if matches!(self.method, Method::ToSorted | Method::Sort | Method::ToSortedBytes) {
            self.sort.as_mut().ok_or_else(array_sort::invalid)?
                .accept(engine, &mut self.items, &mut self.output, result, depth)?;
            return Ok(None);
        }
        let index = self.current_index().ok_or_else(|| {
            fault("checkpoint", "Invalid SillyScript array callback index", 0, true)
        })?;
        let item = &self.items[index];
        self.index += 1;
        match self.method {
            Method::Map | Method::From | Method::FromBytes | Method::FromWide(_) => {
                self.output.push(result);
                if !self.skipped.is_empty() { self.skipped.push(false); }
            }
            Method::Filter if result.truthy() => self.output.push(item.clone()),
            Method::FlatMap => {
                if let V::Array(id) = result {
                    let items = engine.array_snapshot(id)?;
                    engine.reserve(items.len().saturating_mul(64))?;
                    let s = engine.state.lock().unwrap();
                    self.output.extend(items.into_iter().enumerate().filter_map(|(i,v)| (!s.hole(id,i)).then_some(v)));
                } else {
                    self.output.push(result);
                }
            }
            Method::Find | Method::FindLast if result.truthy() => return Ok(Some(item.clone())),
            Method::FindIndex | Method::FindLastIndex if result.truthy() => return Ok(Some(V::Num(index as f64))),
            Method::Some if result.truthy() => return Ok(Some(V::Bool(true))),
            Method::Every if !result.truthy() => return Ok(Some(V::Bool(false))),
            Method::Reduce | Method::ReduceRight => self.accumulator = result,
            Method::GroupBy => {
                let key = engine.text(&result)?;
                if blocked(&key) {
                    return Err(fault("security", "Prototype key is forbidden", usize::MAX, false));
                }
                engine.reserve(key.len().saturating_add(128).saturating_add(literal_spread::owned_clone_bytes(item)))?;
                self.groups.entry(key).or_default().push(item.clone());
            }
            Method::MapGroupBy => {
                let V::Collection(map) = self.accumulator else {
                    return Err(fault("checkpoint", "Invalid Map.groupBy accumulator", 0, true));
                };
                match engine.collection_call(map, "get", std::slice::from_ref(&result), depth)? {
                    V::Array(group) => {
                        engine.reserve(64usize.saturating_add(literal_spread::owned_clone_bytes(item)))?;
                        engine.mutate(Mutation::ExtendArray(group, vec![item.clone()], false))?;
                    }
                    V::Undefined => {
                        engine.reserve(64usize.saturating_add(literal_spread::owned_clone_bytes(item)))?;
                        let group = engine.array(vec![item.clone()])?;
                        engine.collection_call(map, "set", &[result, group], depth)?;
                    }
                    _ => return Err(fault("checkpoint", "Invalid Map.groupBy group", 0, true)),
                }
            }
            _ => {}
        }
        Ok(None)
    }

    pub(super) async fn close_source(&self, engine: &Engine, depth: usize, error: Fault) -> Fault {
        if self.method.pulls_generator() {
            engine.close_generator_after_error(self.array, depth, error).await
        } else {
            error
        }
    }

    pub(super) fn copies_generator(&self) -> bool {
        self.method.pulls_generator() && matches!(self.callback, V::Undefined)
    }

    pub(super) fn finish(self, engine: &Engine, depth: usize) -> R<V> {
        if let Some(err) = self.map_error { return Err(err); }
        if self.byte_walk.is_some() {
            if matches!(self.method, Method::ToSortedBytes) { return engine.commit_byte_sort(self.array, &self.items); }
            if matches!(self.method, Method::Map | Method::Filter) { return engine.codec_from_values(&self.output, depth); }
        }
        match self.method {
            Method::Find | Method::FindLast | Method::ForEach | Method::CollectionForEach | Method::SearchParamsForEach => Ok(V::Undefined),
            Method::FindIndex | Method::FindLastIndex => Ok(V::Num(-1.0)),
            Method::Some => Ok(V::Bool(false)),
            Method::Every => Ok(V::Bool(true)),
            Method::Reduce | Method::ReduceRight => Ok(self.accumulator),
            Method::ToSorted => engine.array(self.items),
            Method::ToSortedBytes => engine.codec_from_values(&self.items, depth),
            Method::Sort => {
                let mut state = engine.state.lock().unwrap();
                let len = state.arrays.get(self.array).ok_or_else(array_sort::invalid)?.len();
                let delta = self.items.len() as i64 - len as i64;
                state.check_array_method(self.array, (delta != 0).then_some(delta))?;
                // The comparator may have changed the receiver or nested objects.
                let replacement = Mutation::SpliceArray(self.array, 0..len, self.items);
                engine.validate_mutation(&mut state, &replacement)?;
                let Mutation::SpliceArray(id, _, items) = replacement else { unreachable!() };
                let mut mask = self.skipped;
                if mask.is_empty() { state.holes.remove(&id); } else {
                    let present = mask.iter().filter(|hole| !**hole).count();
                    mask[..present].fill(false);
                    mask[present..].fill(true);
                    if !sparse::valid_mask(&mask, &items) { return Err(array_sort::invalid()); }
                    state.holes.insert(id, mask);
                }
                state.arrays[id] = items;
                Ok(V::Array(id))
            }
            Method::GroupBy => engine.object(self.groups.into_iter().map(|(key, items)| {
                Ok((key, engine.array(items)?))
            }).collect::<R<_>>()?),
            Method::MapGroupBy => Ok(self.accumulator),
            Method::FromBytes | Method::FromBytesGenerator => engine.codec_from_values(&self.output, depth),
            Method::FromWide(k) | Method::FromWideGenerator(k) => engine.wide_values(k,&self.output,depth),
            _ => engine.masked_array(self.output, self.skipped),
        }
    }
}