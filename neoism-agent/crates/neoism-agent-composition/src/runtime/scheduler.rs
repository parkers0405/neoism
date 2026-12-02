//! Native jobs run on the root's interpreter task. Host observations still run
//! separately; their promise slots and the checkpoint park gate are unchanged.
use super::*;
use continuation::{Call, CallState, Drive, Frame};
use generator::Request;
use std::{fmt::Write as _, future::Future, task::Poll};

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Stop {
    Explicit,
    Wait(V, usize),
    Parked,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Work {
    Branch {
        function: Arc<Function>,
        frames: Vec<Frame>,
        return_depth: usize,
        at: usize,
        depth: usize,
        stop: Stop,
    },
    Adopt(V, usize),
    Aggregate {
        items: Vec<Item>,
        depth: usize,
        settled: bool,
    },
    Reaction { depth: usize, phase: ReactionPhase },
    Select { depth: usize, selection: Selection<V> },
    // The presence of this job owns the single unused resolver sender. It is
    // never driven by the pump; a script call atomically claims it instead.
    OpenResolver,
    GeneratorPull {
        generator: usize,
        previous: Option<usize>,
        depth: usize,
        active: Option<PullActivation>,
        #[serde(default, skip_serializing_if = "Request::is_default_next")]
        request: Request,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delegate_owner: Option<usize>,
    },
    ArrayFromAsync(array_from_async::Job),
    // The resolver and its invocation own different slots: the invocation can
    // suspend even after one of the resolvers has claimed its sender.
    OpenThenableResolver { root: usize, depth: usize },
    Thenable { target: usize, depth: usize, phase: ThenablePhase },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum ThenablePhase {
    Queued(V),
    Running { state: CallState, at: usize, site_depth: usize, stop: Stop },
    Callback { receiver: V, callback: V },
    Getter { receiver: V, getter: V },
    Reading { receiver: V, getter: V, state: CallState, at: usize, site_depth: usize, stop: Stop },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PullActivation {
    pub(super) index: usize,
    pub(super) phase: continuation::AsyncPullPhase,
    pub(super) at: usize,
    pub(super) site_depth: usize,
    pub(super) stop: Stop,
}

impl PullActivation {
    pub(super) fn valid(&self, cursor: &generator::Cursor, depth: usize, heap: &continuation::PullHeap<'_>) -> bool {
        use continuation::AsyncPullPhase;
        self.site_depth < heap.max_depth
            && continuation::valid_async_pull(cursor, self.index, &self.phase, depth, heap)
            && match (&self.phase, &self.stop) {
                (AsyncPullPhase::Statement(_), stop) => match stop {
                    Stop::Wait(V::Promise(slot), depth) => *slot < heap.promises && *depth < heap.max_depth,
                    Stop::Wait(..) => false,
                    _ => true,
                },
                (phase, Stop::Wait(V::Promise(slot), wait_depth)) => phase.waiting_promise() == Some(*slot)
                    && cursor.instruction(self.index).is_some_and(|entry| {
                        *wait_depth == depth + entry.nesting + 2 && self.site_depth == depth + entry.nesting + 1
                            && self.at == entry.at
                    }),
                _ => false,
            }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum ReactionPhase {
    Waiting { input: usize, reaction: Reaction },
    Running { state: CallState, prior: Option<R<V>>, at: usize, site_depth: usize, stop: Stop },
    Adopting { value: V, prior: Option<R<V>> },
}

impl ReactionPhase {
    pub(super) fn valid(&self, id: usize, slots: usize, max_depth: usize, arrays: usize, objects: usize) -> bool {
        let valid_prior = |prior: &Option<R<V>>| {
            !matches!(prior, Some(Err(error)) if error.fatal || !error.valid_payload(arrays, objects))
        };
        match self {
            Self::Waiting { input, .. } => *input < id,
            Self::Running { prior, site_depth, stop, .. } => {
                valid_prior(prior) && *site_depth < max_depth && match stop {
                    Stop::Wait(V::Promise(slot), depth) => *slot < slots && *depth < max_depth,
                    Stop::Wait(..) => false,
                    _ => true,
                }
            }
            Self::Adopting { value: V::Promise(slot), prior } => *slot < slots && *slot != id && valid_prior(prior),
            Self::Adopting { .. } => false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Reaction {
    Then { fulfilled: Option<V>, rejected: Option<V> },
    Finally(Option<V>),
}

enum Dispatch {
    Pass(R<V>),
    Invoke { callback: V, args: Vec<V>, prior: Option<R<V>> },
}

impl Reaction {
    pub(super) fn supports(name: &str) -> bool {
        matches!(name, "then" | "catch" | "finally")
    }

    pub(super) fn register(engine: &Engine, input: usize, name: &str, args: Vec<V>, depth: usize, native: bool) -> R<V> {
        engine.step(0, depth)?;
        let mut callbacks = args.into_iter().map(|value| {
            matches!(value, V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. }).then_some(value)
        });
        let first = callbacks.next().flatten();
        let reaction = match name {
            "then" => Self::Then { fulfilled: first, rejected: callbacks.next().flatten() },
            "catch" => Self::Then { fulfilled: None, rejected: first },
            "finally" => Self::Finally(first),
            _ => return Err(fault("unsupported", "Unsupported promise method", usize::MAX, false)),
        };
        if native {
            let (id, tx) = engine.promise_slot()?;
            let work = Work::Reaction { depth, phase: ReactionPhase::Waiting { input, reaction } };
            commit(engine, id, tx, Ok(Err(work)))?;
            return Ok(V::Promise(id));
        }
        let runner = engine.clone();
        engine.spawn_with(move |id, tx| async move {
            let result = reaction.run_plain(&runner, input, id, depth).await;
            let _ = commit(&runner, id, tx, retain_result(&runner, result).map(Ok));
        })
    }

    fn dispatch(self, engine: &Engine, input: R<V>) -> R<Dispatch> {
        if matches!(&input, Err(error) if error.fatal) {
            return Ok(Dispatch::Pass(input));
        }
        Ok(match (self, input) {
            (Self::Then { fulfilled: Some(callback), .. }, Ok(value)) => {
                Dispatch::Invoke { callback, args: vec![value], prior: None }
            }
            (Self::Then { rejected: Some(callback), .. }, Err(error)) => {
                Dispatch::Invoke { callback, args: vec![engine.caught_error(error)?], prior: None }
            }
            (Self::Finally(Some(callback)), prior) => {
                charge_fault(engine, &prior)?;
                Dispatch::Invoke { callback, args: Vec::new(), prior: Some(prior) }
            }
            (_, input) => Dispatch::Pass(input),
        })
    }

    async fn run_plain(self, engine: &Engine, input: usize, id: usize, depth: usize) -> R<V> {
        let input = engine.resolve(V::Promise(input), depth).await;
        match self.dispatch(engine, input)? {
            Dispatch::Pass(result) => result,
            Dispatch::Invoke { callback, args, prior } => {
                let value = if let V::Function(function, captured, _) = callback {
                    engine.function(function, captured, args, depth + 1).await?
                } else {
                    engine.call(callback, args, depth).await?
                };
                let value = adopt_thenable_for(engine, value, Some(id), depth, false)?;
                check_self_resolution(id, &value)?;
                let value = engine.resolve(value, depth).await?;
                prior.unwrap_or(Ok(value))
            }
        }
    }
}

// Checkpoints encode retained faults independently. Charge for a saved
// finally input and keep the existing forwarding charge for non-explicit faults.
fn charge_fault(engine: &Engine, result: &R<V>) -> R<()> {
    if let Err(error) = result {
        if !error.fatal {
            engine.reserve(error.retained_bytes())?;
        }
    }
    Ok(())
}

fn retain_result(engine: &Engine, result: R<V>) -> R<V> {
    // Faults with details are charged at settlement for all promise pathways.
    if !matches!(&result, Err(error) if error.has_retained_details()) {
        charge_fault(engine, &result)?;
    }
    result
}

pub(super) fn check_self_resolution(id: usize, value: &V) -> R<()> {
    if matches!(value, V::Promise(slot) if *slot == id) {
        return Err(fault("type", "Promise callback cannot return its own chained promise", usize::MAX, false));
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Item {
    Waiting(V),
    Ready(V),
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum SelectKind {
    Race,
    Any,
}

#[derive(Clone, Serialize, Deserialize)]
enum SelectItem<T> {
    Waiting(T),
    // Older snapshots saved only the bounded message, if any.
    Failed(Option<String>),
    Rejected(Arc<RejectionDetail>),
}

const SELECT_ITEM_BYTES: usize = 128;

impl<T> SelectItem<T> {
    fn rejection_message(&self) -> Option<&str> {
        match self {
            Self::Failed(reason) => reason.as_deref(),
            Self::Rejected(reason) => Some(reason.message.as_str()),
            Self::Waiting(_) => None,
        }
    }
}

// Durable jobs keep the actual captured values; plain jobs keep the supervised
// waiter's futures instead. Both use the same ordering and failure retention.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Selection<T> {
    kind: SelectKind,
    items: Vec<SelectItem<T>>,
}

impl<T> Selection<T> {
    fn new(kind: SelectKind, values: impl Iterator<Item = T>) -> Self {
        Self { kind, items: values.map(SelectItem::Waiting).collect() }
    }

    fn poll(&mut self, engine: &Engine, mut observe: impl FnMut(&mut T) -> Poll<R<V>>) -> Poll<R<V>> {
        let mut pending = false;
        for (index, item) in self.items.iter_mut().enumerate() {
            let SelectItem::Waiting(input) = item else { continue; };
            match observe(input) {
                Poll::Pending => pending = true,
                Poll::Ready(Ok(value)) => return Poll::Ready(Ok(value)),
                Poll::Ready(Err(error)) if self.kind == SelectKind::Race || error.fatal => {
                    return Poll::Ready(retain_result(engine, Err(error)));
                }
                Poll::Ready(Err(error)) => {
                    *item = match Self::retain_rejection(engine, index, error) {
                        Ok(item) => item,
                        Err(error) => return Poll::Ready(Err(error)),
                    };
                }
            }
        }
        if pending || self.kind == SelectKind::Race {
            Poll::Pending
        } else {
            Poll::Ready(self.any_rejection(engine))
        }
    }

    fn retain_rejection(engine: &Engine, index: usize, error: Fault) -> R<SelectItem<T>> {
        if index >= ANY_REASON_COUNT {
            return Ok(SelectItem::Failed(None));
        }
        let message_truncated = error.message.len() > ANY_REASON_BYTES;
        let message = bounded_reason(engine, &error.message)?;
        if error.kind.len() > ANY_REASON_BYTES {
            // A restored diagnostic need not have a native, short kind.
            return Ok(SelectItem::Failed(Some(message)));
        }
        engine.reserve(128 + error.kind.len())?;
        let explicit_value = error.explicit_value.filter(|value| {
            !(message_truncated && matches!(value, ThrownValue::String))
        });
        let truncated = message_truncated || error.kind == "aggregate";
        Ok(SelectItem::Rejected(Arc::new(RejectionDetail {
            kind: error.kind,
            message: Arc::new(message),
            at: error.at,
            explicit_value,
            truncated,
        })))
    }

    fn any_rejection(&self, engine: &Engine) -> R<V> {
        let count = self.items.len();
        let retained = &self.items[..count.min(ANY_REASON_COUNT)];
        let capacity = 128 + retained.iter().filter_map(SelectItem::rejection_message)
            .map(|reason| reason.len() + 8).sum::<usize>();
        engine.reserve(capacity)?;
        engine.reserve(128 + 32 * retained.len())?;
        let mut message = String::with_capacity(capacity);
        let mut errors = Vec::with_capacity(retained.len());
        write!(message, "Promise.any: all {count} inputs rejected").expect("writing to a String is infallible");
        for (index, item) in retained.iter().enumerate() {
            if let Some(reason) = item.rejection_message() {
                write!(message, "; [{index}] {reason}").expect("writing to a String is infallible");
            }
            if let SelectItem::Rejected(reason) = item {
                errors.push((index, reason.clone()));
            }
        }
        if count > ANY_REASON_COUNT {
            let omitted = count - ANY_REASON_COUNT;
            write!(message, "; {omitted} more omitted").expect("writing to a String is infallible");
        }
        let mut error = fault("aggregate", message, usize::MAX, false);
        error.any_rejection = Some(Arc::new(AnyRejection { count, errors }));
        Err(error)
    }
}

fn bounded_reason(engine: &Engine, reason: &str) -> R<String> {
    let suffix = if reason.len() > ANY_REASON_BYTES { "…" } else { "" };
    let mut end = reason.len().min(ANY_REASON_BYTES - suffix.len());
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    engine.reserve(end + suffix.len())?;
    let mut retained = String::with_capacity(end + suffix.len());
    retained.push_str(&reason[..end]);
    retained.push_str(suffix);
    Ok(retained)
}

impl Selection<V> {
    pub(super) fn valid(&self, id: usize, max_data_bytes: usize, arrays: usize, objects: usize) -> bool {
        self.items.len() <= max_data_bytes / SELECT_ITEM_BYTES
            && (self.kind == SelectKind::Race || self.items.iter().any(|item| matches!(item, SelectItem::Waiting(_))))
            && self.items.iter().enumerate().all(|(index, item)| match item {
                SelectItem::Waiting(V::Promise(input)) => *input < id,
                SelectItem::Waiting(_) => false,
                SelectItem::Rejected(reason) => self.kind == SelectKind::Any
                    && index < ANY_REASON_COUNT && reason.valid(arrays, objects),
                SelectItem::Failed(reason) => self.kind == SelectKind::Any
                    && if index < ANY_REASON_COUNT {
                        reason.as_ref().is_some_and(|reason| reason.len() <= ANY_REASON_BYTES)
                    } else {
                        reason.is_none()
                    },
            })
    }
}

pub(super) struct Job {
    pub(super) work: Work,
    pub(super) tx: PromiseSender,
}

pub(super) fn open_resolver(engine: &Engine) -> R<(usize, [V; 2])> {
    let (slot, tx) = engine.promise_slot()?;
    engine.state.lock().unwrap().jobs.insert(slot, Job { work: Work::OpenResolver, tx });
    Ok((slot, [V::Resolver { slot, reject: false }, V::Resolver { slot, reject: true }]))
}

pub(super) fn with_resolvers(engine: &Engine) -> R<V> {
    let (slot, [resolve, reject]) = open_resolver(engine)?;
    engine.object(BTreeMap::from([
        ("promise".into(), V::Promise(slot)),
        ("resolve".into(), resolve),
        ("reject".into(), reject),
    ]))
}

fn take_open_resolver(engine: &Engine, slot: usize) -> R<Option<Job>> {
    let mut state = engine.state.lock().unwrap();
    if slot >= state.promises.len() {
        return Err(fault("checkpoint", "Invalid resolver slot", usize::MAX, true));
    }
    Ok(match state.jobs.get(&slot) {
        Some(Job { work: Work::OpenResolver | Work::OpenThenableResolver { .. }, .. }) => state.jobs.remove(&slot),
        _ => None,
    })
}

pub(super) fn finish_executor(engine: &Engine, slot: usize, outcome: R<()>) -> R<V> {
    if let Err(error) = outcome {
        if error.fatal { return Err(error); }
        if let Some(Job { tx, .. }) = take_open_resolver(engine, slot)? {
            // Preserve the original caught payload and source location.
            commit(engine, slot, tx, retain_result(engine, Err(error)).map(Ok))?;
        }
    }
    Ok(V::Promise(slot))
}

pub(super) fn settle_resolver(engine: &Engine, slot: usize, reject: bool, value: V, depth: usize) -> R<V> {
    let Some(Job { work, tx }) = take_open_resolver(engine, slot)? else {
        return Ok(V::Undefined);
    };
    let (root, hop_depth) = match work {
        Work::OpenThenableResolver { root, depth } => (root, depth),
        _ => (slot, depth),
    };
    // Claim before processing the argument, even if adoption stays pending.
    // Following another promise never claims its sender or touches host work.
    if reject {
        let result = engine.thrown(value, usize::MAX).and_then(|mut error| {
            if error.kind == "throw" {
                error.kind = Cow::Borrowed("reject");
            }
            Err(error)
        });
        commit(engine, slot, tx, retain_result(engine, result).map(Ok))?;
    } else if matches!(value, V::Promise(id) if id == slot || id == root) {
        commit(engine, slot, tx, Err(fault("type", "Chaining cycle detected for promise #<Promise>", usize::MAX, false)))?;
    } else if matches!(value, V::Promise(_)) {
        follow_resolver(engine, slot, tx, value, depth)?;
    } else {
        match adopt_thenable_for(engine, value, Some(root), hop_depth + 1, engine.parked.is_some()) {
            Ok(next @ V::Promise(_)) => follow_resolver(engine, slot, tx, next, hop_depth)?,
            Ok(value) => commit(engine, slot, tx, Ok(Ok(value)))?,
            Err(error) => commit(engine, slot, tx, Err(error))?,
        }
    }
    Ok(V::Undefined)
}

fn follow_resolver(engine: &Engine, slot: usize, tx: PromiseSender, value: V, depth: usize) -> R<()> {
    if engine.parked.is_some() {
        commit(engine, slot, tx, adopt(engine, value, depth))
    } else {
        let runner = engine.clone();
        Engine::track_task(&mut engine.state.lock().unwrap(), tokio::spawn(async move {
            let result = runner.resolve(value, depth).await;
            let _ = commit(&runner, slot, tx, retain_result(&runner, result).map(Ok));
        }));
        Ok(())
    }
}

pub(super) fn valid_thenable_receiver(value: &V) -> bool {
    matches!(value, V::Object(_) | V::GetterRecord(_))
}

pub(super) fn valid_thenable_getter(value: &V) -> bool {
    matches!(value, V::Function(f, ..) if getters::script(f))
}

fn bind_then(engine: &Engine, callback: V, receiver: V) -> R<Option<V>> {
    // No capability or builtin may be invoked implicitly by assimilation.
    let V::Function(function, captured, id) = callback else { return Ok(None); };
    let captured = if classes::method(&function) { engine.receiver_env(captured, receiver)? } else { captured };
    Ok(Some(V::Function(function, captured, id)))
}

// Normalize initial inputs only. Await/aggregate polling follows the captured
// promises without inspecting their fulfillment values for another `then`.
pub(super) fn adopt_thenable(engine: &Engine, value: V, depth: usize, native: bool) -> R<V> {
    adopt_thenable_for(engine, value, None, depth, native)
}

fn adopt_thenable_for(engine: &Engine, value: V, root: Option<usize>, depth: usize, native: bool) -> R<V> {
    if !valid_thenable_receiver(&value) { return Ok(value); }
    let phase = if let Some(getter) = engine.own_getter(&value, "then")? {
        ThenablePhase::Getter { receiver: value, getter }
    } else {
        let callback = engine.member(value.clone(), "then".into())?;
        if !matches!(callback, V::Function(..)) { return Ok(value); }
        ThenablePhase::Callback { receiver: value, callback }
    };
    queue_thenable(engine, phase, root, depth, native)
}

pub(super) fn adopt_async_return(engine: &Engine, id: usize, value: V, depth: usize, native: bool) -> R<V> {
    check_self_resolution(id, &value)?;
    adopt_thenable_for(engine, value, Some(id), depth, native)
}

pub(super) fn promise_resolve(engine: &Engine, value: V, depth: usize, native: bool) -> R<V> {
    let value = adopt_thenable(engine, value, depth, native)?;
    if matches!(value, V::Promise(_)) {
        return Ok(value);
    }
    let (slot, tx) = engine.promise_slot()?;
    commit(engine, slot, tx, Ok(Ok(value)))?;
    Ok(V::Promise(slot))
}

fn thenable_args(target: usize) -> Vec<V> {
    [false, true].into_iter().map(|reject| V::Resolver { slot: target, reject }).collect()
}

fn queue_thenable(engine: &Engine, phase: ThenablePhase, root: Option<usize>, depth: usize, native: bool) -> R<V> {
    engine.step(0, depth + 1)?;
    let mut state = engine.state.lock().unwrap();
    let (target, sender) = engine.promise_slot_locked(&mut state)?;
    let (job, tx) = engine.promise_slot_locked(&mut state)?;
    state.jobs.insert(target, Job { work: Work::OpenThenableResolver { root: root.unwrap_or(target), depth }, tx: sender });
    if native {
        let work = Work::Thenable { target, depth, phase };
        state.jobs.insert(job, Job { work, tx });
    } else {
        let runner = engine.clone();
        Engine::track_task(&mut state, tokio::spawn(async move {
            let outcome = async {
                let (receiver, callback) = match phase {
                    ThenablePhase::Callback { receiver, callback } => (receiver, callback),
                    ThenablePhase::Getter { receiver, getter } => {
                        let callback = runner.call(getter, vec![receiver.clone()], depth).await?;
                        (receiver, callback)
                    }
                    _ => unreachable!("new thenable invocation"),
                };
                if let Some(callback) = bind_then(&runner, callback, receiver.clone())? {
                    runner.call(callback, thenable_args(target), depth).await?;
                } else {
                    fulfill_unadopted(&runner, target, receiver)?;
                }
                Ok(())
            }.await;
            let result = finish_executor(&runner, target, outcome).map(|_| Ok(V::Undefined));
            let _ = commit(&runner, job, tx, result);
        }));
    }
    Ok(V::Promise(target))
}

fn fulfill_unadopted(engine: &Engine, target: usize, receiver: V) -> R<()> {
    if let Some(Job { tx, .. }) = take_open_resolver(engine, target)? {
        commit(engine, target, tx, Ok(Ok(receiver)))?;
    }
    Ok(())
}

// Polling for readiness has no script side effects and does not repeatedly
// charge fuel for a promise that is still pending. Follow adopted promises too.
fn probe(engine: &Engine, value: &V, mut depth: usize) -> Option<(R<V>, usize)> {
    let mut value = value.clone();
    loop {
        if depth >= engine.limits.max_depth.min(64) {
            return Some((Err(fault("limit", "Evaluation depth/step limit exceeded", 0, true)), depth));
        }
        let V::Promise(id) = value else { return Some((Ok(value), depth)); };
        let promise = engine.state.lock().unwrap().promises.get(id).cloned();
        let Some(promise) = promise else {
            return Some((Err(fault("checkpoint", "Invalid promise slot", 0, true)), depth));
        };
        match promise.now_or_never()? {
            Ok(next) => value = next,
            Err(error) => return Some((Err(error), depth)),
        }
        depth += 1;
    }
}

pub(super) fn is_ready(engine: &Engine, value: &V, depth: usize) -> bool {
    probe(engine, value, depth).is_some()
}

pub(super) fn resolve_ready(engine: &Engine, value: &V, depth: usize) -> Option<R<V>> {
    let (result, end) = probe(engine, value, depth)?;
    Some((depth..=end).try_for_each(|depth| engine.step(0, depth)).and(result))
}

pub(super) async fn start(
    engine: &Engine, function: Arc<Function>, captured: usize, args: Vec<V>, depth: usize,
    pause: &PauseHandle,
) -> R<V> {
    engine.step(0, depth)?;
    let (id, tx) = engine.promise_slot()?;
    let result = continuation::start_function(engine, &function, captured, args, depth + 1, pause, false).await;
    let work = branch_result(engine, id, function, depth + 1, result);
    commit(engine, id, tx, work)?;
    Ok(V::Promise(id))
}

pub(super) fn aggregate(engine: &Engine, values: Vec<V>, depth: usize, settled: bool) -> R<V> {
    engine.reserve(values.len().saturating_mul(128))?;
    let (id, tx) = engine.promise_slot()?;
    let work = poll_aggregate(engine, values.into_iter().map(Item::Waiting).collect(), depth, settled);
    commit(engine, id, tx, work)?;
    Ok(V::Promise(id))
}

pub(super) fn select(engine: &Engine, values: Vec<V>, depth: usize, kind: SelectKind, native: bool) -> R<V> {
    engine.step(0, depth)?;
    engine.reserve(values.len().saturating_mul(SELECT_ITEM_BYTES))?;
    if native {
        let (id, tx) = engine.promise_slot()?;
        commit(engine, id, tx, poll_selection(engine, Selection::new(kind, values.into_iter()), depth))?;
        return Ok(V::Promise(id));
    }
    let runner = engine.clone();
    engine.spawn(async move {
        let mut selection = Selection::new(kind, values.into_iter().map(|value| observe_plain(&runner, value, depth).boxed()));
        runner.wait(futures::future::poll_fn(|cx| {
            selection.poll(&runner, |future| Future::poll(future.as_mut(), cx))
        })).await
    })
}

async fn observe_plain(engine: &Engine, mut value: V, mut depth: usize) -> R<V> {
    loop {
        engine.step(0, depth)?;
        let V::Promise(id) = value else { return Ok(value); };
        let promise = engine.state.lock().unwrap().promises[id].clone();
        // The outer waiter checks interruption for the whole selection rather
        // than arming a cancellation timer for each pending input.
        value = promise.await?;
        depth += 1;
    }
}

fn poll_selection(engine: &Engine, mut selection: Selection<V>, depth: usize) -> R<Result<V, Work>> {
    match selection.poll(engine, |input| match resolve_ready(engine, input, depth) {
        Some(result) => Poll::Ready(result),
        None => Poll::Pending,
    }) {
        Poll::Ready(result) => result.map(Ok),
        Poll::Pending => Ok(Err(Work::Select { depth, selection })),
    }
}

fn branch_result(engine: &Engine, id: usize, function: Arc<Function>, return_depth: usize, result: R<Drive>) -> R<Result<V, Work>> {
    match result? {
        Drive::Suspended { frames, at, depth, stop } => Ok(Err(Work::Branch { function, frames, return_depth, at, depth, stop })),
        Drive::Finished(Flow::Return(value)) => {
            let value = adopt_async_return(engine, id, value, return_depth, true)?;
            adopt(engine, value, return_depth)
        }
        Drive::Finished(Flow::Next(_)) => Ok(Ok(V::Undefined)),
        Drive::Finished(_) => Err(fault("syntax", "break/continue outside loop", usize::MAX, false)),
    }
}

fn adopt(engine: &Engine, value: V, depth: usize) -> R<Result<V, Work>> {
    match resolve_ready(engine, &value, depth) {
        Some(result) => result.map(Ok),
        None => Ok(Err(Work::Adopt(value, depth))),
    }
}

fn poll_aggregate(engine: &Engine, mut items: Vec<Item>, depth: usize, settled: bool) -> R<Result<V, Work>> {
    let mut pending = false;
    for item in &mut items {
        let Item::Waiting(value) = item else { continue; };
        let Some(result) = resolve_ready(engine, value, depth) else {
            pending = true;
            continue;
        };
        let value = if settled {
            engine.settled_record(result)?
        } else {
            result?
        };
        *item = Item::Ready(value);
    }
    if pending {
        Ok(Err(Work::Aggregate { items, depth, settled }))
    } else {
        engine.array(items.into_iter().map(|item| match item {
            Item::Ready(value) => value,
            Item::Waiting(_) => unreachable!(),
        }).collect()).map(Ok)
    }
}

fn commit(engine: &Engine, id: usize, tx: PromiseSender, outcome: R<Result<V, Work>>) -> R<()> {
    match outcome {
        Ok(Err(work)) => { engine.state.lock().unwrap().jobs.insert(id, Job { work, tx }); }
        Ok(Ok(value)) => { let _ = tx.send(Ok(value)); }
        Err(error) => {
            let error = engine.retain_fault_details(error);
            if error.fatal {
                engine.note_fatal(&mut engine.state.lock().unwrap(), &error);
                let _ = tx.send(Err(error.clone()));
                return Err(error);
            }
            let _ = tx.send(Err(error));
        }
    }
    Ok(())
}

pub(super) fn from_async(engine: &Engine, args: Vec<V>, depth: usize, native: bool) -> R<V> {
    // Capture or enqueue the first async pull before returning in both modes. Invalid inputs reject
    // that promise; limits and other fatal faults still cross the script boundary.
    let (id, tx) = engine.promise_slot()?;
    match array_from_async::Job::new(engine, args, depth, native) {
        Ok(job) if native => commit(engine, id, tx, Ok(Err(Work::ArrayFromAsync(job))))?,
        Ok(job) => {
            let runner = engine.clone();
            Engine::track_task(&mut engine.state.lock().unwrap(), tokio::spawn(async move {
                let result = job.run_plain(&runner, id).await;
                let _ = commit(&runner, id, tx, retain_result(&runner, result).map(Ok));
            }));
        }
        Err(error) => commit(engine, id, tx, retain_result(engine, Err(error)).map(Ok))?,
    }
    Ok(V::Promise(id))
}

pub(super) fn queue_generator_pull(engine: &Engine, generator: usize, request: Request, depth: usize, native: bool) -> R<V> {
    queue_pull(engine, generator, request, depth, native, None, false)
}

pub(super) fn queue_delegate_pull(engine: &Engine, owner: usize, generator: usize, request: Request, depth: usize, native: bool) -> R<V> {
    queue_pull(engine, generator, request, depth, native, Some(owner), false)
}

pub(super) fn queue_item_pull(engine: &Engine, owner: usize, generator: usize, request: Request, depth: usize, native: bool) -> R<V> {
    queue_pull(engine, generator, request, depth, native, Some(owner), true)
}

fn queue_pull(engine: &Engine, generator: usize, request: Request, depth: usize, native: bool, delegate_owner: Option<usize>, item: bool) -> R<V> {
    engine.step(0, depth)?;
    let mut state = engine.state.lock().unwrap();
    let previous = state.generator_pull_tails.get(&generator).copied();
    if previous.is_none() && matches!(state.generators.get(generator), Some(generator::Slot::AsyncBusy(_))) {
        return Err(generator::concurrent_pull());
    }
    if let Some(owner) = delegate_owner {
        if !matches!(state.generators.get(owner), Some(generator::Slot::AsyncBusy(_))) {
            return Err(fault("checkpoint", "Invalid async delegation owner", 0, true));
        }
        if generator::reaches(&state.generators, generator, owner) {
            return Err(fault("type", "Cyclic async generator iteration", 0, false));
        }
    }
    let (id, tx) = engine.promise_slot_locked(&mut state)?;
    if let Some(owner) = delegate_owner.filter(|_| !item) {
        let generator::Slot::AsyncBusy(cursor) = &mut state.generators[owner] else { unreachable!() };
        cursor.delegate = Some(generator::Delegate::AsyncGenerator { id: generator });
    }
    state.generator_pull_tails.insert(generator, id);
    if native {
        let work = Work::GeneratorPull { generator, previous, depth, active: None, request, delegate_owner };
        state.jobs.insert(id, Job { work, tx });
    } else {
        let preceding = previous.map(|slot| state.promises[slot].clone());
        let runner = engine.clone();
        let task = tokio::spawn(async move {
            let outcome = async {
                // Only wait for settlement. A rejected pull closes the cursor,
                // but the next request still gets its own done record.
                if let Some(preceding) = preceding {
                    match runner.wait(preceding).await {
                        Err(error) if error.fatal => return Err(error),
                        _ => {}
                    }
                }
                generator::advance_direct(&runner, generator, id, request, depth).await
            }.await;
            let _ = settle_generator_pull(&runner, id, generator, tx, outcome);
        });
        Engine::track_task(&mut state, task);
    }
    Ok(V::Promise(id))
}

fn settle_generator_pull(engine: &Engine, id: usize, generator: usize, tx: PromiseSender, result: R<V>) -> R<()> {
    let result = retain_result(engine, result).map_err(|error| engine.retain_fault_details(error));
    let mut state = engine.state.lock().unwrap();
    if state.generator_pull_tails.get(&generator) == Some(&id) {
        state.generator_pull_tails.remove(&generator);
    }
    let fatal = result.as_ref().err().filter(|error| error.fatal).cloned();
    if let Some(error) = &fatal {
        engine.note_fatal(&mut state, error);
    }
    // Publish settlement before another consumer can inspect the queue.
    let _ = tx.send(result);
    fatal.map_or(Ok(()), Err)
}

impl Work {
    pub(super) fn owner_site(&self) -> Option<(usize, usize)> {
        match self {
            Work::Branch { at, depth, stop: Stop::Explicit, .. } => Some((*at, *depth)),
            Work::Reaction { phase: ReactionPhase::Running { at, site_depth, stop: Stop::Explicit, .. }, .. } => Some((*at, *site_depth)),
            Work::Thenable { phase: ThenablePhase::Running { at, site_depth, stop: Stop::Explicit, .. }, .. } => Some((*at, *site_depth)),
            Work::Thenable { phase: ThenablePhase::Reading { at, site_depth, stop: Stop::Explicit, .. }, .. } => Some((*at, *site_depth)),
            Work::GeneratorPull { active: Some(PullActivation { at, site_depth, stop: Stop::Explicit, .. }), .. } => Some((*at, *site_depth)),
            Work::ArrayFromAsync(job) => job.owner_site(),
            _ => None,
        }
    }

    fn runnable(&self, engine: &Engine) -> bool {
        match self {
            Self::OpenResolver | Self::OpenThenableResolver { .. } => false,
            Self::Thenable { phase, .. } => match phase {
                ThenablePhase::Queued(_) | ThenablePhase::Callback { .. } | ThenablePhase::Getter { .. } => true,
                ThenablePhase::Running { stop, .. } | ThenablePhase::Reading { stop, .. } => match stop {
                    Stop::Wait(value, depth) => is_ready(engine, value, *depth),
                    _ => matches!(stop, Stop::Parked),
                },
            },
            Self::ArrayFromAsync(job) => job.runnable(engine),
            Self::GeneratorPull { request: Request::AwaitReturn(slot) | Request::AwaitInjectedReturn(slot), depth, .. } => is_ready(engine, &V::Promise(*slot), *depth),
            Self::GeneratorPull { previous, active, .. } => match active {
                None => previous.is_none_or(|slot| engine.state.lock().unwrap().promises[slot].clone().now_or_never().is_some()),
                Some(PullActivation { stop: Stop::Wait(value, depth), .. }) => is_ready(engine, value, *depth),
                Some(PullActivation { stop, .. }) => matches!(stop, Stop::Parked),
            },
            Self::Branch { stop: Stop::Wait(value, depth), .. } | Self::Adopt(value, depth) => is_ready(engine, value, *depth),
            Self::Branch { stop, .. } => matches!(stop, Stop::Parked),
            Self::Aggregate { items, depth, .. } => items.iter().any(|item| match item {
                Item::Waiting(value) => is_ready(engine, value, *depth),
                Item::Ready(_) => false,
            }),
            // Let the ordered settlement scan itself observe readiness, not a
            // separate pass that could see a different set of completed calls.
            Self::Select { selection, .. } => !selection.items.is_empty(),
            Self::Reaction { phase, depth } => match phase {
                ReactionPhase::Waiting { input, .. } => is_ready(engine, &V::Promise(*input), *depth),
                ReactionPhase::Running { stop: Stop::Wait(value, depth), .. } => is_ready(engine, value, *depth),
                ReactionPhase::Running { stop, .. } => matches!(stop, Stop::Parked),
                ReactionPhase::Adopting { value, .. } => is_ready(engine, value, *depth),
            },
        }
    }
}

pub(super) fn has_owner(engine: &Engine) -> bool {
    owner_site(engine).is_some()
}

pub(super) fn owner_site(engine: &Engine) -> Option<(usize, usize)> {
    engine.state.lock().unwrap().jobs.values().find_map(|job| job.work.owner_site())
}

pub(super) async fn resume_owner(engine: &Engine, value: &Value, pause: &PauseHandle) -> R<()> {
    let owner = {
        let mut state = engine.state.lock().unwrap();
        let id = state.jobs.iter().find_map(|(id, job)| job.work.owner_site().map(|_| *id));
        id.and_then(|id| state.jobs.remove(&id).map(|job| (id, job)))
    };
    if let Some((id, job)) = owner {
        advance(engine, id, job, value, pause).await?;
    }
    Ok(())
}

pub(super) fn pump<'a>(engine: &'a Engine, pause: &'a PauseHandle) -> BoxFuture<'a, R<()>> {
    async move {
        if has_owner(engine) {
            return Ok(());
        }
        let ids = engine.state.lock().unwrap().jobs.iter().filter_map(|(&id, job)| {
            (!matches!(job.work, Work::OpenResolver | Work::OpenThenableResolver { .. })).then_some(id)
        }).collect::<Vec<_>>();
        for id in ids {
            // Remove temporarily so a readiness probe can lock the heap, and
            // so executing this continuation can create other native jobs.
            let job = engine.state.lock().unwrap().jobs.remove(&id);
            if let Some(job) = job {
                if job.work.runnable(engine) {
                    advance(engine, id, job, &Value::Null, pause).await?;
                    if has_owner(engine) {
                        break;
                    }
                } else {
                    engine.state.lock().unwrap().jobs.insert(id, job);
                }
            }
        }
        Ok(())
    }.boxed()
}

async fn advance(engine: &Engine, id: usize, job: Job, value: &Value, pause: &PauseHandle) -> R<()> {
    let outcome = match job.work {
        Work::OpenResolver | Work::OpenThenableResolver { .. } => unreachable!("only a resolver call may claim an open slot"),
        Work::Thenable { target, depth, phase } => {
            let result = match phase {
                ThenablePhase::Queued(callback) => {
                    if !matches!(&callback, V::Function(f, ..) if !f.asynchronous && !f.generator)
                        || !continuation::valid_saved_value(&callback, &engine.state.lock().unwrap(), engine.limits.max_depth.min(64))
                    {
                        return Err(fault("checkpoint", "Invalid thenable callback", 0, true));
                    }
                    continuation::start_reaction_call(engine, callback, thenable_args(target), depth, pause).await
                }
                ThenablePhase::Running { state, .. } => continuation::resume_call(engine, state, value, depth, pause, false).await,
                ThenablePhase::Callback { receiver, callback } => start_then(engine, target, receiver, callback, depth, pause).await,
                ThenablePhase::Getter { .. } | ThenablePhase::Reading { .. } => {
                    let (receiver, getter, read) = match phase {
                        ThenablePhase::Getter { receiver, getter } => {
                            let read = continuation::start_reaction_call(engine, getter.clone(), vec![receiver.clone()], depth, pause).await;
                            (receiver, getter, read)
                        }
                        ThenablePhase::Reading { receiver, getter, state, .. } => {
                            let read = continuation::resume_call(engine, state, value, depth, pause, false).await;
                            (receiver, getter, read)
                        }
                        _ => unreachable!(),
                    };
                    match read {
                        Ok(Call::Suspend { state, at, depth: site_depth, stop }) => {
                            let phase = ThenablePhase::Reading { receiver, getter, state, at, site_depth, stop };
                            return commit(engine, id, job.tx, Ok(Err(Work::Thenable { target, depth, phase })));
                        }
                        Ok(Call::Value(callback)) => start_then(engine, target, receiver, callback, depth, pause).await,
                        Err(error) => Err(error),
                    }
                }
            };
            match result {
                Ok(Call::Suspend { state, at, depth: site_depth, stop }) => {
                    let phase = ThenablePhase::Running { state, at, site_depth, stop };
                    Ok(Err(Work::Thenable { target, depth, phase }))
                }
                outcome => finish_executor(engine, target, outcome.map(drop)).map(|_| Ok(V::Undefined)),
            }
        }
        Work::ArrayFromAsync(work) => match work.advance(engine, id, value, pause).await {
            Err(error) => retain_result(engine, Err(error)).map(Ok),
            outcome => outcome,
        },
        Work::GeneratorPull { generator, previous, depth, active, request, delegate_owner } => {
            return match advance_generator_pull(engine, id, generator, previous, depth, active, request, delegate_owner, value, pause).await {
                Ok(Err(work)) => commit(engine, id, job.tx, Ok(Err(work))),
                Ok(Ok(value)) => settle_generator_pull(engine, id, generator, job.tx, Ok(value)),
                Err(error) => settle_generator_pull(engine, id, generator, job.tx, Err(error)),
            };
        }
        Work::Branch { function, frames, return_depth, .. } => {
            let result = continuation::resume_function(engine, &function, frames, return_depth, value, pause, false).await;
            branch_result(engine, id, function, return_depth, result)
        }
        Work::Adopt(value, depth) => adopt(engine, value, depth),
        Work::Aggregate { items, depth, settled } => poll_aggregate(engine, items, depth, settled),
        Work::Select { depth, selection } => poll_selection(engine, selection, depth),
        Work::Reaction { depth, phase } => match advance_reaction(engine, id, phase, depth, value, pause).await {
            Err(error) => retain_result(engine, Err(error)).map(Ok),
            outcome => outcome,
        },
    };
    commit(engine, id, job.tx, outcome)
}

async fn start_then(engine: &Engine, target: usize, receiver: V, callback: V, depth: usize, pause: &PauseHandle) -> R<Call> {
    let Some(callback) = bind_then(engine, callback, receiver.clone())? else {
        fulfill_unadopted(engine, target, receiver)?;
        return Ok(Call::Value(V::Undefined));
    };
    match callback {
        V::Function(function, captured, _) if function.asynchronous && !function.generator => {
            // Invoke the async function, but do not treat its discarded promise
            // as a resolver call or forward its catchable rejection.
            start(engine, function, captured, thenable_args(target), depth, pause).await.map(Call::Value)
        }
        callback => continuation::start_reaction_call(engine, callback, thenable_args(target), depth, pause).await,
    }
}

async fn advance_generator_pull(
    engine: &Engine, id: usize, generator: usize, previous: Option<usize>, depth: usize, active: Option<PullActivation>,
    request: Request, delegate_owner: Option<usize>, resume_value: &Value, pause: &PauseHandle,
) -> R<Result<V, Work>> {
    use continuation::AsyncPull;
    if let Some(previous) = previous {
        let preceding = engine.state.lock().unwrap().promises[previous].clone();
        if let Some(Err(error)) = preceding.now_or_never() {
            if error.fatal {
                return Err(error);
            }
        }
    }
    let input = if matches!(request, Request::Return(_) | Request::AwaitReturn(_) | Request::AwaitInjectedReturn(_)) {
        let (value, injected) = match request {
            Request::Return(value) => {
                 let injected = generator::return_needs_injection(engine, generator);
                if !injected { generator::close_direct(engine, generator, depth)?; }
                (adopt_async_return(engine, id, value, depth, true)?, injected)
            }
            Request::AwaitReturn(slot) => (V::Promise(slot), false),
            Request::AwaitInjectedReturn(slot) => (V::Promise(slot), true),
            _ => unreachable!(),
        };
        match resolve_ready(engine, &value, depth) {
            Some(value) if injected => generator::return_input(value),
            Some(value) => return generator::result(engine, value?, true).map(Ok),
            None => {
                let V::Promise(slot) = value else { unreachable!("only promises can wait") };
                let request = if injected { Request::AwaitInjectedReturn(slot) } else { Request::AwaitReturn(slot) };
                return Ok(Err(Work::GeneratorPull { generator, previous, depth, active: None, request, delegate_owner }));
            }
        }
    } else {
        request.into_resume().expect("pull request is a next or throw")
    };
    let (cursor, index, phase) = if let Some(active) = active {
        let cursor = generator::busy_cursor(engine, generator)?;
        (cursor, active.index, Some(active.phase))
    } else {
        let Some(cursor) = generator::begin_async(engine, generator, depth, true)? else {
            return match input {
                generator::Resume::Throw(value) => Err(engine.thrown(value, usize::MAX)?),
                generator::Resume::Return(value) => generator::result(engine, value, true).map(Ok),
                generator::Resume::RejectedReturn(error) => Err(error),
                _ => generator::result(engine, V::Undefined, true).map(Ok),
            };
        };
        let index = cursor.next;
        (cursor, index, None)
    };
    match continuation::pull_async_generator(engine, generator, cursor, index, phase, depth, resume_value, pause, false, input).await {
        Ok(AsyncPull::Yield(value, cursor)) => {
            generator::finish_async(engine, generator, Some(cursor));
            generator::result(engine, value, false).map(Ok)
        }
        Ok(AsyncPull::Done(value)) => {
            generator::finish_async(engine, generator, None);
            generator::result(engine, value, true).map(Ok)
        }
        Ok(AsyncPull::Suspended { index, phase, at, depth: site_depth, stop }) => {
            let active = Some(PullActivation { index, phase, at, site_depth, stop });
            // An active pull already consumed (or discarded) its input. Its
            // continuation resumes the current operand, not the parked yield.
            Ok(Err(Work::GeneratorPull { generator, previous, depth, active, request: Request::Next, delegate_owner }))
        }
        Err(error) => {
            generator::finish_async(engine, generator, None);
            Err(error)
        }
    }
}

async fn advance_reaction(
    engine: &Engine, id: usize, phase: ReactionPhase, depth: usize, resume_value: &Value, pause: &PauseHandle,
) -> R<Result<V, Work>> {
    let (call, prior) = match phase {
        ReactionPhase::Waiting { input, reaction } => {
            let Some(result) = resolve_ready(engine, &V::Promise(input), depth) else {
                return Ok(Err(Work::Reaction { depth, phase: ReactionPhase::Waiting { input, reaction } }));
            };
            match reaction.dispatch(engine, result)? {
                Dispatch::Pass(result) => return result.map(Ok),
                Dispatch::Invoke { callback, args, prior } => {
                    if !continuation::valid_saved_value(&callback, &engine.state.lock().unwrap(), engine.limits.max_depth.min(64)) {
                        return Err(fault("checkpoint", "Invalid promise callback", 0, true));
                    }
                    (continuation::start_reaction_call(engine, callback, args, depth, pause).await?, prior)
                }
            }
        }
        ReactionPhase::Running { state, prior, .. } => {
            (continuation::resume_call(engine, state, resume_value, depth, pause, false).await?, prior)
        }
        ReactionPhase::Adopting { value, prior } => return adopt_reaction(engine, id, value, prior, depth),
    };
    match call {
        Call::Value(value) => {
            let value = adopt_thenable_for(engine, value, Some(id), depth, true)?;
            adopt_reaction(engine, id, value, prior, depth)
        }
        Call::Suspend { state, at, depth: site_depth, stop } => {
            Ok(Err(Work::Reaction { depth, phase: ReactionPhase::Running { state, prior, at, site_depth, stop } }))
        }
    }
}

fn adopt_reaction(engine: &Engine, id: usize, value: V, prior: Option<R<V>>, depth: usize) -> R<Result<V, Work>> {
    check_self_resolution(id, &value)?;
    match resolve_ready(engine, &value, depth) {
        Some(result) => result.and_then(|value| prior.unwrap_or(Ok(value))).map(Ok),
        None => Ok(Err(Work::Reaction { depth, phase: ReactionPhase::Adopting { value, prior } })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Host {
        pause: Option<PauseHandle>,
        reattach_error: Option<&'static str>,
        starts: AtomicUsize,
        attaches: AtomicUsize,
    }

    impl ToolHost for Host {
        fn catalog(&self) -> Vec<ToolDescriptor> {
            ["demo.open", "demo.never"].into_iter().map(|path| ToolDescriptor {
                path: path.into(), description: String::new(), signature: String::new(),
            }).collect()
        }

        fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
            futures::future::pending().boxed()
        }

        fn start_durable_call(&self, path: &str, _: &Value, _: Arc<AtomicBool>) -> Option<BoxFuture<'static, Result<DurableHostCall, String>>> {
            if path != "demo.open" {
                return None;
            }
            self.starts.fetch_add(1, Ordering::Relaxed);
            let pause = self.pause.clone();
            Some(async move {
                Ok(DurableHostCall {
                    handle: "original".into(),
                    result: async move {
                        if let Some(pause) = pause { pause.request(); }
                        futures::future::pending().await
                    }.boxed(),
                })
            }.boxed())
        }

        fn reattach_durable_call(&self, path: &str, handle: &str) -> BoxFuture<'static, Result<Value, String>> {
            assert_eq!((path, handle), ("demo.open", "original"));
            self.attaches.fetch_add(1, Ordering::Relaxed);
            futures::future::ready(self.reattach_error.map_or_else(|| Ok(json!(21)), |message| Err(message.into()))).boxed()
        }
    }

    fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }

    fn suspended(outcome: DurableOutcome) -> Vec<u8> {
        match outcome {
            DurableOutcome::Suspended(bytes) => bytes,
            DurableOutcome::Finished(result) => panic!("expected a checkpoint: {result:?}"),
        }
    }

    fn finished(outcome: DurableOutcome) -> ExecutionResult {
        let DurableOutcome::Finished(result) = outcome else { panic!("expected completion") };
        assert!(result.ok, "{result:?}");
        result
    }

    #[tokio::test]
    async fn unawaited_branch_starts_eagerly_and_child_then_root_get_distinct_values() {
        let code = "const trace = []; async function run() { trace.push('started'); return suspend(); }
            const jobs = [trace.push('before'), run(), trace.push('after')];
            const answer = suspend(); return [trace.join(','), await jobs[1], answer];";
        let host = Arc::new(Host::default());
        let first = suspended(start_durable(code, host.clone(), Limits::default(), cancel()).await);
        let second = suspended(resume_durable_with_value(&first, &json!("child"), host.clone(), Limits::default(), cancel()).await);
        let result = finished(resume_durable_with_value(&second, &json!("root"), host, Limits::default(), cancel()).await);
        assert_eq!(result.value, json!(["before,started,after", "child", "root"]));
    }

    #[tokio::test]
    async fn async_array_callbacks_park_one_owner_at_a_time() {
        let code = "async function item(n) { return [n, suspend()]; }
            return await Promise.all(['first', 'second'].map(item));";
        let host = Arc::new(Host::default());
        let first = suspended(start_durable(code, host.clone(), Limits::default(), cancel()).await);
        let second = suspended(resume_durable_with_value(&first, &json!("one"), host.clone(), Limits::default(), cancel()).await);
        let result = finished(resume_durable_with_value(&second, &json!("two"), host, Limits::default(), cancel()).await);
        assert_eq!(result.value, json!([["first", "one"], ["second", "two"]]));
    }

    #[tokio::test]
    async fn live_pause_round_trips_branch_adoption_aggregate_and_original_host_handle() {
        let code = "async function work() {
                console.log('prefix'); const value = await tools.demo.open({}); console.log('suffix'); return value;
            }
            async function relay() { return work(); }
            async function reject() { throw 'oops'; }
            return await Promise.allSettled([relay(), reject(), 'plain']);";
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(code, host.clone(), Limits::default(), cancel(), &pause).await);
        assert_eq!(host.starts.load(Ordering::Relaxed), 1);
        let mut saved: Value = serde_json::from_slice(&bytes).unwrap();
        let version = saved["format"].as_str().unwrap().strip_suffix("/5").unwrap().to_owned();
        saved["format"] = json!(format!("{version}/4"));
        saved.as_object_mut().unwrap().remove("run_id");
        let bytes = serde_json::to_vec(&saved).unwrap();
        let fresh = Arc::new(Host::default());
        let result = finished(resume_durable_with_value(&bytes, &json!("ignored"), fresh.clone(), Limits::default(), cancel()).await);
        assert_eq!(result.value, json!([
            {"status": "fulfilled", "value": 21}, {"status": "rejected", "reason": "oops", "value": "oops"},
            {"status": "fulfilled", "value": "plain"}
        ]));
        assert_eq!(result.logs, vec![String::from("prefix"), String::from("suffix")]);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(fresh.attaches.load(Ordering::Relaxed), 1);
        assert_eq!(fresh.starts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn pending_any_restores_observed_rejection_and_original_input_order() {
        let code = "async function fail() { console.log('second failed'); throw 'second'; }
            const inputs = [tools.demo.open({}), fail()];
            const result = Promise.any(inputs);
            inputs[0] = 'not a captured input';
            try { return await result; } catch (e) {
                return [e.kind, e.message, e.errorCount, e.errorsOmitted,
                        e.errors.map(r => [r.index, r.kind, r.message, r.value ?? null, r.line > 0, r.column > 0])];
            }";
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(code, host.clone(), Limits::default(), cancel(), &pause).await);
        assert_eq!(host.starts.load(Ordering::Relaxed), 1);
        let mut snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(snapshot["format"].as_str().unwrap().ends_with("/7"));
        let items = &mut snapshot["heap"]["promises"][2]["Native"]["Select"]["selection"]["items"];
        assert_eq!(items[0], json!({"Waiting": {"Promise": 0}}));
        assert_eq!(items[1]["Rejected"]["message"], json!("second"));
        items[1] = json!({"Failed": "second"});

        let diagnostic = "Promise.any: all 2 inputs rejected; [0] first; [1] second";
        let fresh = Arc::new(Host { reattach_error: Some("first"), ..Host::default() });
        let result = finished(resume_durable_with_value(&bytes, &json!("ignored"), fresh.clone(), Limits::default(), cancel()).await);
        assert_eq!(result.value, json!(["aggregate", diagnostic, 2, 0, [
            [0, "tool", "first", null, false, false], [1, "throw", "second", "second", true, true]
        ]]));
        assert_eq!(result.logs, vec![String::from("second failed")]);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(fresh.attaches.load(Ordering::Relaxed), 1);
        assert_eq!(fresh.starts.load(Ordering::Relaxed), 0);
        let legacy = finished(resume_durable_with_value(&serde_json::to_vec(&snapshot).unwrap(), &Value::Null,
            Arc::new(Host { reattach_error: Some("first"), ..Host::default() }), Limits::default(), cancel()).await);
        assert_eq!(legacy.value, json!(["aggregate", diagnostic, 2, 1, [[0, "tool", "first", null, false, false]]]));
    }

    #[tokio::test]
    async fn selectors_share_order_empty_and_bounded_diagnostics_in_both_modes() {
        let code = "async function fail() { throw 'é'.repeat(100); }
            const denied = fail();
            try { await denied; } catch (e) {}
            const pending = Promise.race([]);
            const raced = Promise.race([pending, 1, 2]);
            const any = Promise.any([denied, pending, 3]);
            const errors = [];
            try { await Promise.race([denied, 4]); } catch (e) { errors.push(e.kind); }
            try { await Promise.any([]); } catch (e) { errors.push(e.kind, e.message, e.errorCount, e.errorsOmitted, e.errors); }
            try { await Promise.any([denied, denied, denied, denied, denied, denied, denied, denied, denied]); }
            catch (e) {
                errors.push(e.message, e.errorCount, e.errorsOmitted,
                    e.errors.map(r => [r.index, r.message, r.truncated, Object.hasOwn(r, 'value')]));
            }
            return [await raced, await raced, await any, errors];";
        let host = Arc::new(Host::default());
        let plain = execute(code, host.clone(), Limits::default(), cancel()).await;
        assert!(plain.ok, "{plain:?}");
        let durable = finished(start_durable(code, host, Limits::default(), cancel()).await);
        let mut diagnostic = "Promise.any: all 9 inputs rejected".to_owned();
        for index in 0..8 {
            diagnostic.push_str(&format!("; [{index}] {}…", "é".repeat(62)));
        }
        diagnostic.push_str("; 1 more omitted");
        let reasons = (0..8).map(|i| json!([i, format!("{}…", "é".repeat(62)), true, false])).collect::<Vec<_>>();
        assert_eq!(plain.value, json!([1, 1, 3, ["throw", "aggregate", "Promise.any: all 0 inputs rejected",
            0, 0, [], diagnostic, 9, 1, reasons]]));
        assert_eq!(durable.value, plain.value);
    }

    #[tokio::test]
    async fn restored_empty_race_stays_pending_and_interruption_bypasses_any_catch() {
        let code = "const pending = Promise.race([]);
            const inputs = [pending, 'original'];
            const raced = Promise.race(inputs);
            inputs[1] = 'changed';
            suspend();
            if ((await raced) !== 'original') return 'lost the original winner';
            try { return await Promise.any([pending]); } catch (e) { return 'caught'; }";
        let limits = Limits { wall_clock: Duration::from_millis(200), ..Limits::default() };
        let host = Arc::new(Host::default());
        let bytes = suspended(start_durable(code, host.clone(), limits.clone(), cancel()).await);
        let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &Value::Null, host, limits, cancel()).await else {
            panic!("expected deadline to end the run");
        };
        assert!(!result.ok);
        assert_eq!(result.error.unwrap().kind, "timeout");
    }

    #[tokio::test]
    async fn cancelling_plain_empty_race_bypasses_catch() {
        let cancellation = cancel();
        let signal = cancellation.clone();
        let trigger = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            signal.store(true, Ordering::Relaxed);
        });
        let result = execute("try { return await Promise.race([]); } catch (e) { return 'caught'; }",
            Arc::new(Host::default()), Limits::default(), cancellation).await;
        trigger.await.unwrap();
        assert!(!result.ok);
        assert_eq!(result.error.unwrap().kind, "cancelled");
    }

    #[tokio::test]
    async fn switch_and_do_while_resume_discriminant_case_body_and_test_without_replay() {
        let code = "let i = 0; const trace = [];
            function mark(label, value) { trace.push(label); return value; }
            do {
                i++;
                switch (i === 1 ? mark('disc prefix', 0) + suspend() : mark('disc 2', 1)) {
                    case mark('first case', '2'): throw 'coerced';
                    default: throw 'wrong default';
                    case i === 1 ? mark('case prefix', 0) + suspend() : 1:
                        const shared = mark('body', i);
                        if (i === 1) trace.push(suspend());
                    case mark('skipped label', 3):
                        trace.push(shared);
                        if (i === 1) continue;
                        break;
                }
                trace.push('after switch');
                break;
            } while (mark('test', true) && suspend());
            return trace;";
        let host = Arc::new(Host::default());
        let mut bytes = suspended(start_durable(code, host.clone(), Limits::default(), cancel()).await);
        for value in [json!(2), json!(2), json!("resumed body")] {
            bytes = suspended(resume_durable_with_value(&bytes, &value, host.clone(), Limits::default(), cancel()).await);
        }
        let result = finished(resume_durable_with_value(&bytes, &json!(true), host, Limits::default(), cancel()).await);
        assert_eq!(result.value, json!([
            "disc prefix", "first case", "case prefix", "body", "resumed body", 1,
            "test", "disc 2", "first case", "body", 2, "after switch"
        ]));
    }

    #[tokio::test]
    async fn for_in_round_trips_source_assignment_and_mutated_body_without_replaying_keys() {
        let code = "let sourceRuns = 0; let targetRuns = 0; let rows;
            const out = {}; const seen = [];
            outer: for (out[targetRuns++ === 0 ? suspend() : 'second'] in
                        (rows = sourceRuns++ === 0 ? suspend() : { replayed: true })) {
                if (targetRuns === 1) {
                    rows.aa = 3;
                    seen.push(suspend());
                    continue outer;
                }
                seen.push(out.second);
            }
            return [sourceRuns, targetRuns, out, seen, 'aa' in rows];";
        let host = Arc::new(Host::default());
        let source = suspended(start_durable(code, host.clone(), Limits::default(), cancel()).await);
        let target = suspended(resume_durable_with_value(
            &source, &json!({"z": null, "b": 1}), host.clone(), Limits::default(), cancel(),
        ).await);
        let body = suspended(resume_durable_with_value(
            &target, &json!("first"), host.clone(), Limits::default(), cancel(),
        ).await);
        let result = finished(resume_durable_with_value(
            &body, &json!("body"), host, Limits::default(), cancel(),
        ).await);
        assert_eq!(result.value, json!([1, 2, {"first": "b", "second": "z"}, ["body", "z"], true]));
    }

    #[tokio::test]
    async fn for_await_round_trips_pending_item_then_assignment_key() {
        let code = "let rows = []; let keys = 0; const out = {};
            for await (out[keys++ === 0 ? suspend() : 'second'] of (rows = [tools.demo.open({}), 2])) {
                rows[1] = 99;
            }
            return [keys, out];";
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let first = suspended(start_durable_with_pause(code, host.clone(), Limits::default(), cancel(), &pause).await);
        assert_eq!(host.starts.load(Ordering::Relaxed), 1);
        let snapshot: Value = serde_json::from_slice(&first).unwrap();
        assert!(snapshot["frames"].as_array().unwrap().last().unwrap().get("ForOfItem").is_some());

        let fresh = Arc::new(Host::default());
        let second = suspended(resume_durable_with_value(&first, &json!("ignored"), fresh.clone(), Limits::default(), cancel()).await);
        assert_eq!(fresh.attaches.load(Ordering::Relaxed), 1);
        let result = finished(resume_durable_with_value(&second, &json!("first"), fresh.clone(), Limits::default(), cancel()).await);
        assert_eq!(result.value, json!([2, {"first": 21, "second": 2}]));
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(fresh.attaches.load(Ordering::Relaxed), 1);
        assert_eq!(fresh.starts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn scheduler_resumes_for_await_inside_an_async_branch() {
        let code = "async function run() {
                for await (const value of [tools.demo.open({})]) return value;
            }
            return await run();";
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(code, host.clone(), Limits::default(), cancel(), &pause).await);
        assert_eq!(host.starts.load(Ordering::Relaxed), 1);
        let fresh = Arc::new(Host::default());
        let result = finished(resume_durable_with_value(&bytes, &json!("ignored"), fresh.clone(), Limits::default(), cancel()).await);
        assert_eq!(result.value, json!(21));
        assert_eq!(fresh.attaches.load(Ordering::Relaxed), 1);
        assert_eq!(fresh.starts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn all_rejects_without_waiting_on_an_earlier_pending_input() {
        let code = "async function waiting() { return await tools.demo.never({}); }
            async function failed() { throw 'first observed rejection'; }
            try { await Promise.all([waiting(), failed()]); } catch (error) { return error.message; }";
        let result = finished(start_durable(code, Arc::new(Host::default()), Limits::default(), cancel()).await);
        assert_eq!(result.value, json!("first observed rejection"));
    }

    #[tokio::test]
    async fn chain_callbacks_own_distinct_suspensions_without_replay() {
        let code = "async function reject() { throw 'upstream'; }
            const result = reject().then(null, ({ message }) => {
                console.log(message); return suspend();
            }).then(async n => {
                console.log('then'); return n + suspend();
            }).finally((value = 'no arguments') => {
                console.log(value); return suspend();
            });
            return [await result, await result];";
        let host = Arc::new(Host::default());
        let first = suspended(start_durable(code, host.clone(), Limits::default(), cancel()).await);
        let second = suspended(resume_durable_with_value(&first, &json!(4), host.clone(), Limits::default(), cancel()).await);
        let third = suspended(resume_durable_with_value(&second, &json!(5), host.clone(), Limits::default(), cancel()).await);
        let result = finished(resume_durable_with_value(&third, &json!(99), host, Limits::default(), cancel()).await);
        assert_eq!(result.value, json!([9, 9]));
        assert_eq!(result.logs, ["upstream", "then", "no arguments"]);
    }

    #[tokio::test]
    async fn live_pause_preserves_adopted_finally_promise_and_original_rejection() {
        let code = "async function reject() { throw 'original'; }
            const result = reject().then(42).finally(() => {
                console.log('cleanup'); return tools.demo.open({});
            });
            return await result.catch(error => [error.kind, error.message, error.line]);";
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(code, host.clone(), Limits::default(), cancel(), &pause).await);
        assert_eq!(host.starts.load(Ordering::Relaxed), 1);
        let fresh = Arc::new(Host::default());
        let result = finished(resume_durable_with_value(&bytes, &json!("ignored"), fresh.clone(), Limits::default(), cancel()).await);
        assert_eq!(result.value, json!(["throw", "original", 1]));
        assert_eq!(result.logs, ["cleanup"]);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(fresh.attaches.load(Ordering::Relaxed), 1);
        assert_eq!(fresh.starts.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn finally_callback_resumes_pending_await_and_can_override_fulfillment() {
        let code = "return await Promise.all([]).catch(() => { throw 'wrong branch'; })
                .finally(async () => {
                    console.log('before await'); const value = await tools.demo.open({});
                    throw 'override ' + value;
                })
                .catch(error => error.message);";
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(code, host.clone(), Limits::default(), cancel(), &pause).await);
        assert_eq!(host.starts.load(Ordering::Relaxed), 1);
        let fresh = Arc::new(Host::default());
        let result = finished(resume_durable_with_value(&bytes, &json!(null), fresh.clone(), Limits::default(), cancel()).await);
        assert_eq!(result.value, json!("override 21"));
        assert_eq!(result.logs, ["before await"]);
        assert_eq!(fresh.attaches.load(Ordering::Relaxed), 1);
        assert_eq!(fresh.starts.load(Ordering::Relaxed), 0);
    }
}