//! Snapshot native containers or pull a generator, then await and map one item at a time.
use super::*;
use continuation::{Call, CallState};
use scheduler::{Stop, Work};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Job {
    // The prefix contains completed results. A snapshot retains its original
    // suffix; a live generator appends only after the mapper result settles.
    items: Vec<V>,
    index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generator: Option<usize>,
    mapper: Option<V>,
    depth: usize,
    phase: Phase,
}

#[derive(Clone, Serialize, Deserialize)]
enum Phase {
    Input,
    Pull,
    Pulling(usize),
    Yielded(V),
    Calling { state: CallState, at: usize, site_depth: usize, stop: Stop },
    Output(usize),
}

fn callable(value: &V) -> bool {
    match value {
        V::Builtin(name) => !matches!(name.as_str(), "Math" | "JSON" | "console"),
        V::Function(..) | V::Method(..) | V::Tool(_) | V::Resolver { .. } => true,
        _ => false,
    }
}

/// Script iterables need the same live pull, close precedence and resumable call
/// frames as for-await. Run a fixed intrinsic on that machine rather than
/// snapshotting the object or implementing a second checkpoint protocol. Its
/// operands are locals; no user text is interpolated and it needs no globals.
pub(super) fn script_consumer(engine: &Engine, args: &[V]) -> Option<Arc<Function>> {
    let V::Object(source) = args.first()? else { return None; };
    if args.get(1).is_some_and(|v| !matches!(v,V::Undefined) && !callable(v)) { return None; } // normal rejected-promise path
    let state = engine.state.lock().unwrap();
    if !prototype::chain(&state.prototypes,*source).any(|i| state.iterator_methods.contains_key(&i) || state.async_iterator_methods.contains_key(&i)) { return None; }
    drop(state);
    static CONSUMER: std::sync::OnceLock<Arc<Function>> = std::sync::OnceLock::new();
    Some(CONSUMER.get_or_init(|| {
        let src = "return async (source, mapper) => { const out = []; for await (const item of source) { if (mapper) { out.push(await mapper(item, out.length)); } else { out.push(item); } } return out; };";
        let program = lower::parse(src, &Limits::default()).expect("valid Array.fromAsync intrinsic");
        let S::Return(Some(Expr { kind:E::Function(f), .. })) = &program.body[0].kind else { unreachable!() };
        f.clone()
    }).clone())
}

impl Job {
    pub(super) fn new(engine: &Engine, args: Vec<V>, depth: usize, native: bool) -> R<Self> {
        let mut args = args.into_iter();
        let source = args.next().unwrap_or(V::Undefined);
        let mapper = match args.next() {
            None | Some(V::Undefined) => None,
            Some(value) if callable(&value) => Some(value),
            _ => return Err(fault("type", "Array.fromAsync requires a callable mapper", usize::MAX, false)),
        };
        if let V::Generator(generator) = source {
            // Join the FIFO before returning so an immediately following next()
            // cannot overtake our first async request. Never prefetch another item.
            let phase = if generator::check_consumer(engine, generator, true, 0)? {
                Phase::Pulling(queue_pull(engine, generator, depth, native)?)
            } else {
                Phase::Pull
            };
            return Ok(Self { items: Vec::new(), index: 0, generator: Some(generator), mapper, depth, phase });
        }
        let items = match source {
            V::Array(id) => {
                let mut state = engine.state.lock().unwrap();
                let len = state.arrays[id].len();
                engine.charge_steps(&mut state, 0, depth, len as u64)?;
                let bytes = state.arrays[id].iter().fold(len.saturating_mul(64), |bytes, value| {
                    bytes.saturating_add(literal_spread::owned_clone_bytes(value))
                });
                engine.admit(&mut state, bytes)?;
                state.arrays[id].clone()
            }
            V::Str(text) => engine.characters(&text, 0, depth)?,
            V::Object(id) => array_callbacks::snapshot_array_like(engine, id, depth)?,
            V::ByteCodec(_) | V::SearchParams(_) | V::Collection(_) | V::CollectionIterator(_) => engine.collect_native_items(source, depth)?,
            _ => return Err(fault("type", "Array.fromAsync requires an array, string, array-like object, native iterable or cursor, or generator", usize::MAX, false)),
        };
        Ok(Self { items, index: 0, generator: None, mapper, depth, phase: Phase::Input })
    }

    fn mapper_args(&self, engine: &Engine, value: V) -> R<(V, Vec<V>)> {
        let mapper = self.mapper.as_ref().expect("mapper phase requires a mapper");
        engine.reserve(128usize.saturating_add(literal_spread::owned_clone_bytes(mapper)))?;
        Ok((mapper.clone(), vec![value, V::Num(self.index as f64)]))
    }

    pub(super) async fn run_plain(mut self, engine: &Engine, id: usize) -> R<V> {
        loop {
            let item = if let Some(generator) = self.generator {
                let (item, done) = match std::mem::replace(&mut self.phase, Phase::Pull) {
                    Phase::Pulling(slot) => pull_result(engine, engine.resolve(V::Promise(slot), self.depth).await?)?,
                    Phase::Pull if generator::check_consumer(engine, generator, true, 0)? => {
                        let slot = queue_pull(engine, generator, self.depth, false)?;
                        pull_result(engine, engine.resolve(V::Promise(slot), self.depth).await?)?
                    }
                    Phase::Pull => generator::advance(engine, generator, self.depth, false).await?,
                    _ => unreachable!("plain generator pull phase"),
                };
                if done { break; }
                item
            } else if self.index < self.items.len() {
                // Move the input out so the snapshot does not need another copy.
                std::mem::replace(&mut self.items[self.index], V::Undefined)
            } else {
                break;
            };
            let result = async {
                let item = scheduler::adopt_thenable(engine, item, self.depth, false)?;
                scheduler::check_self_resolution(id, &item)?;
                let mut value = engine.resolve(item, self.depth).await?;
                if self.mapper.is_some() {
                    let (mapper, args) = self.mapper_args(engine, value)?;
                    let output = match mapper {
                        V::Function(function, captured, _) => engine.function(function, captured, args, self.depth + 1).await?,
                        other => engine.call(other, args, self.depth).await?,
                    };
                    let output = scheduler::adopt_thenable(engine, output, self.depth, false)?;
                    scheduler::check_self_resolution(id, &output)?;
                    value = engine.resolve(output, self.depth).await?;
                }
                self.accept(engine, value)
            }.await;
            if let Err(error) = result { return Err(self.close_after_error(engine, error).await); }
        }
        engine.array(self.items)
    }

    pub(super) async fn advance(mut self, engine: &Engine, id: usize, resume: &Value, pause: &PauseHandle) -> R<Result<V, Work>> {
        loop {
            let phase = std::mem::replace(&mut self.phase, Phase::Input);
            let phase = match phase {
                Phase::Pull => {
                    let generator = self.generator.expect("pull requires a generator");
                    if generator::check_consumer(engine, generator, true, 0)? {
                        let slot = queue_pull(engine, generator, self.depth, true)?;
                        return self.pending(Phase::Pulling(slot));
                    }
                    let (item, done) = generator::advance(engine, generator, self.depth, false).await?;
                    if done { break; }
                    Phase::Yielded(item)
                }
                Phase::Pulling(slot) => {
                    let Some(record) = scheduler::resolve_ready(engine, &V::Promise(slot), self.depth) else {
                        return self.pending(Phase::Pulling(slot));
                    };
                    let (item, done) = pull_result(engine, record?)?;
                    if done { break; }
                    Phase::Yielded(item)
                }
                Phase::Input if self.index == self.items.len() => break,
                phase => phase,
            };
            match self.map_item(engine, id, phase, resume, pause).await {
                Ok(None) => self.phase = if self.generator.is_some() { Phase::Pull } else { Phase::Input },
                Ok(Some(phase)) => return self.pending(phase),
                Err(error) => return Err(self.close_after_error(engine, error).await),
            }
        }
        engine.array(self.items).map(Ok)
    }

    async fn map_item(&mut self, engine: &Engine, id: usize, phase: Phase, resume: &Value, pause: &PauseHandle) -> R<Option<Phase>> {
        let call = match phase {
            Phase::Input | Phase::Yielded(_) => {
                let yielded = matches!(&phase, Phase::Yielded(_));
                let item = match phase {
                    Phase::Yielded(item) => item,
                    _ => std::mem::replace(&mut self.items[self.index], V::Undefined),
                };
                let input = scheduler::adopt_thenable(engine, item, self.depth, true)?;
                scheduler::check_self_resolution(id, &input)?;
                let Some(value) = scheduler::resolve_ready(engine, &input, self.depth) else {
                    return Ok(Some(if yielded { Phase::Yielded(input) } else {
                        self.items[self.index] = input;
                        Phase::Input
                    }));
                };
                let value = value?;
                if self.mapper.is_none() {
                    self.accept(engine, value)?;
                    return Ok(None);
                }
                let (mapper, args) = self.mapper_args(engine, value)?;
                continuation::start_reaction_call(engine, mapper, args, self.depth, pause).await?
            }
            Phase::Calling { state, .. } => continuation::resume_call(engine, state, resume, self.depth, pause, false).await?,
            Phase::Output(slot) => Call::Value(V::Promise(slot)),
            Phase::Pull | Phase::Pulling(_) => unreachable!("pull must precede mapping"),
        };
        match call {
            Call::Value(output) => {
                let output = scheduler::adopt_thenable(engine, output, self.depth, true)?;
                scheduler::check_self_resolution(id, &output)?;
                match scheduler::resolve_ready(engine, &output, self.depth) {
                    Some(value) => self.accept(engine, value?).map(|()| None),
                    None => {
                        let V::Promise(slot) = output else { unreachable!("only promises can be pending") };
                        Ok(Some(Phase::Output(slot)))
                    }
                }
            }
            Call::Suspend { state, at, depth: site_depth, stop } => Ok(Some(Phase::Calling { state, at, site_depth, stop })),
        }
    }

    fn accept(&mut self, engine: &Engine, value: V) -> R<()> {
        if self.generator.is_some() {
            engine.reserve(64)?;
            self.items.push(value);
        } else {
            self.items[self.index] = value;
        }
        self.index += 1;
        Ok(())
    }

    async fn close_after_error(&self, engine: &Engine, error: Fault) -> Fault {
        if let Some(generator) = self.generator {
            return engine.close_generator_after_error(generator, self.depth, error).await;
        }
        error
    }

    fn pending(mut self, phase: Phase) -> R<Result<V, Work>> {
        self.phase = phase;
        Ok(Err(Work::ArrayFromAsync(self)))
    }

    pub(super) fn owner_site(&self) -> Option<(usize, usize)> {
        match self.phase {
            Phase::Calling { at, site_depth, stop: Stop::Explicit, .. } => Some((at, site_depth)),
            _ => None,
        }
    }

    pub(super) fn runnable(&self, engine: &Engine) -> bool {
        match &self.phase {
            Phase::Input => self.items.get(self.index).is_none_or(|item| scheduler::is_ready(engine, item, self.depth)),
            Phase::Pull => true,
            Phase::Pulling(slot) => scheduler::is_ready(engine, &V::Promise(*slot), self.depth),
            Phase::Yielded(item) => scheduler::is_ready(engine, item, self.depth),
            Phase::Calling { stop: Stop::Wait(value, depth), .. } => scheduler::is_ready(engine, value, *depth),
            Phase::Calling { stop, .. } => matches!(stop, Stop::Parked),
            Phase::Output(slot) => scheduler::is_ready(engine, &V::Promise(*slot), self.depth),
        }
    }

    pub(super) fn call_state(&self) -> Option<&CallState> {
        match &self.phase {
            Phase::Calling { state, .. } => Some(state),
            _ => None,
        }
    }

    pub(super) fn pending_pull(&self) -> Option<(usize, usize, usize)> {
        match self.phase {
            Phase::Pulling(slot) => self.generator.map(|generator| (generator, slot, self.depth)),
            _ => None,
        }
    }

    pub(super) fn valid(&self, id: usize, slots: usize, max_depth: usize, allocated: usize, generators: &[generator::Slot], valid_value: impl Fn(&V) -> bool) -> bool {
        let active_item = self.generator.is_some() || self.index < self.items.len();
        self.depth < max_depth
            && self.items.len() <= allocated / 64
            && self.index <= self.items.len()
            && self.generator.is_none_or(|generator| generator < generators.len() && self.index == self.items.len())
            && self.mapper.as_ref().is_none_or(|mapper| callable(mapper) && valid_value(mapper))
            && self.items.iter().enumerate().all(|(index, value)| {
                (index >= self.index || !matches!(value, V::Promise(_))) && valid_value(value)
            })
            && match &self.phase {
                Phase::Input => self.generator.is_none() && (active_item || self.items.is_empty()),
                Phase::Pull => self.generator.is_some_and(|generator| !generators[generator].is_async()),
                Phase::Pulling(slot) => self.generator.is_some_and(|generator| generators[generator].is_async())
                    && id < *slot && *slot < slots,
                Phase::Yielded(item) => self.generator.is_some()
                    && matches!(item, V::Promise(slot) if *slot < slots && *slot != id),
                Phase::Calling { site_depth, stop, .. } => {
                    active_item && self.mapper.is_some() && *site_depth < max_depth
                        && match stop {
                            Stop::Wait(V::Promise(slot), depth) => *slot < slots && *depth < max_depth,
                            Stop::Wait(..) => false,
                            _ => true,
                        }
                }
                Phase::Output(slot) => active_item && self.mapper.is_some() && *slot < slots && *slot != id,
            }
    }
}

fn queue_pull(engine: &Engine, generator: usize, depth: usize, native: bool) -> R<usize> {
    let V::Promise(slot) = scheduler::queue_generator_pull(engine, generator, generator::Request::Next, depth, native)? else {
        unreachable!("queued generator pull returns a promise");
    };
    Ok(slot)
}

pub(super) fn pull_record(object: &BTreeMap<String, V>) -> Option<(&V, bool)> {
    if object.len() != 2 { return None; }
    let V::Bool(done) = object.get("done")? else { return None; };
    Some((object.get("value")?, *done))
}

fn pull_result(engine: &Engine, record: V) -> R<(V, bool)> {
    if let V::Object(id) = record {
        let state = engine.state.lock().unwrap();
        if let Some((value, done)) = state.objects.get(id).and_then(pull_record) {
            return Ok((if done { V::Undefined } else { value.clone() }, done));
        }
    }
    Err(fault("checkpoint", "Invalid Array.fromAsync pull result", 0, true))
}