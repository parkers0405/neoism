use crate::lower::{self, blocked, BindingTarget, Expr, Function, Pattern, PatternMode, Stmt, E, S};
use crate::members::{array_method, builtin_member, string_method};
use crate::*;
// Enabled by the pinned parser's oxc_ecmascript -> oxc_syntax dependency.
use oxc_syntax::number::ToJsString;
use futures::{
    future::{BoxFuture, Shared},
    FutureExt,
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    sync::{atomic::Ordering, Mutex, Weak},
    time::Instant,
};
use tokio::{
    sync::{oneshot, Semaphore},
    task::JoinHandle,
};
mod array_callbacks;
mod sparse;
mod console;
mod integrity;
mod prototype;
mod realm_surface;
mod descriptors;
mod array_from_async;
mod array_sort;
pub(crate) mod bigint;
mod byte_codec;
mod collation;
mod date;
mod web_url;
mod binding;
mod checkpoint;
mod classes;
mod function_surface;
mod collection;
mod continuation;
mod generator;
mod getters;
mod iterator_helpers;
mod script_error;
mod literal_spread;
mod script_iterator;
mod generator_script;
mod regex;
mod utf16;
mod structured_clone;
mod scheduler;
mod precise_sum;
mod number_format;
mod number_locale;
mod date_locale;
mod array_locale;
mod json_allowlist;
mod json_reviver;
mod json_stringify;

use literal_spread::Draft as SpreadDraft;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
type R<T> = Result<T, Fault>;
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Fault {
    kind: Cow<'static, str>,
    message: Arc<String>,
    at: Option<usize>,
    fatal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    explicit_value: Option<ThrownValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    any_rejection: Option<Arc<AnyRejection>>,
}

const ANY_REASON_COUNT: usize = 8;
const ANY_REASON_BYTES: usize = 128;

// Flat by design: nested aggregates keep their diagnostic, not their own list.
#[derive(Debug, Serialize, Deserialize)]
struct RejectionDetail {
    kind: Cow<'static, str>,
    message: Arc<String>,
    at: Option<usize>,
    explicit_value: Option<ThrownValue>,
    truncated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct AnyRejection {
    count: usize,
    errors: Vec<(usize, Arc<RejectionDetail>)>,
}

impl RejectionDetail {
    fn retained_bytes(&self) -> usize {
        128 + self.kind.len() + self.message.len() + self.explicit_value.as_ref().map_or(0, ThrownValue::payload_bytes)
    }

    fn valid(&self, arrays: usize, objects: usize) -> bool {
        self.kind.len() <= ANY_REASON_BYTES && self.message.len() <= ANY_REASON_BYTES
            && !(self.truncated && matches!(self.explicit_value, Some(ThrownValue::String)))
            && valid_explicit_value(self.explicit_value.as_ref(), &self.kind, false, arrays, objects)
    }
}

// Only explicit script faults carry values. Data references are arena IDs, not
// copies of their contents. A string payload is the diagnostic message itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum ThrownValue {
    Undefined,
    Null,
    Bool(bool),
    Num(#[serde(with = "checkpoint::number")] f64),
    BigInt(bigint::Big),
    String,
    ScriptError(#[serde(deserialize_with = "script_error::saved_id")] usize),
    Array(usize),
    Object(usize),
}

impl Fault {
    fn has_retained_details(&self) -> bool {
        self.explicit_value.is_some() || self.any_rejection.is_some()
    }

    fn valid_payload(&self, arrays: usize, objects: usize) -> bool {
        valid_explicit_value(self.explicit_value.as_ref(), &self.kind, self.fatal, arrays, objects)
            && self.any_rejection.as_ref().is_none_or(|details| {
                !self.fatal && self.kind == "aggregate" && self.at.is_none()
                    && details.errors.len() <= ANY_REASON_COUNT
                    && details.errors.windows(2).all(|pair| pair[0].0 < pair[1].0)
                    && details.errors.iter().all(|(index, reason)| {
                        *index < details.count.min(ANY_REASON_COUNT) && reason.valid(arrays, objects)
                    })
            })
    }

    fn retained_bytes(&self) -> usize {
        let details = self.any_rejection.as_ref().map_or(0, |details| {
            128 + details.errors.iter().map(|(_, reason)| reason.retained_bytes()).sum::<usize>()
        });
        self.message.len().saturating_add(self.kind.len()).saturating_add(details)
            .saturating_add(self.explicit_value.as_ref().map_or(0, ThrownValue::payload_bytes))
    }
}

fn valid_explicit_value(value: Option<&ThrownValue>, kind: &str, fatal: bool, arrays: usize, objects: usize) -> bool {
    match value {
        None => true,
        Some(value) => !fatal && matches!(kind, "throw" | "reject") && match value {
            ThrownValue::Array(id) => *id < arrays,
            ThrownValue::Object(id) => *id < objects,
            _ => true,
        },
    }
}

impl ThrownValue {
    fn payload_bytes(&self) -> usize {
        match self {
            Self::BigInt(value) => 32 + value.bits().div_ceil(8) as usize,
            _ => 0,
        }
    }

    fn materialize(self, message: &V) -> V {
        match self {
            Self::Undefined => V::Undefined,
            Self::Null => V::Null,
            Self::Bool(value) => V::Bool(value),
            Self::Num(value) => V::Num(value),
            Self::BigInt(value) => V::BigInt(value),
            Self::String => message.clone(),
            Self::ScriptError(id) => V::ScriptError(id),
            Self::Array(id) => V::Array(id),
            Self::Object(id) => V::Object(id),
        }
    }
}
fn fault(
    kind: &'static str,
    message: impl Into<String>,
    at: usize,
    fatal: bool,
) -> Fault {
    Fault {
        kind: Cow::Borrowed(kind),
        message: Arc::new(message.into()),
        at: (at != usize::MAX).then_some(at),
        fatal,
        explicit_value: None,
        any_rejection: None,
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
enum V {
    ScriptError(#[serde(deserialize_with = "script_error::saved_id")] usize),
    IteratorSymbol,
    AsyncIteratorSymbol,
    ToPrimitiveSymbol,
    ToStringTagSymbol,
    Undefined,
    Null,
    Bool(bool),
    Num(#[serde(with = "checkpoint::number")] f64),
    BigInt(bigint::Big),
    Str(Arc<String>),
    // Canonical fallback only for sequences that cannot inhabit Str.
    Str16(#[serde(deserialize_with = "utf16::saved")] Arc<Vec<u16>>),
    Array(usize),
    Object(#[serde(deserialize_with = "getters::plain")] usize),
    GetterRecord(#[serde(deserialize_with = "getters::record")] usize),
    SetterSlot { get: Option<getters::Closure>, #[serde(deserialize_with = "getters::saved_setter")] set: getters::Closure },
    Function(Arc<Function>, usize, usize),
    Builtin(String),
    #[serde(deserialize_with = "byte_codec::saved_method")]
    Method(Box<V>, String),
    ToolNamespace(String),
    Tool(String),
    Promise(usize),
    Resolver { slot: usize, reject: bool },
    Generator(usize),
    RegExp(usize),
    Date(date::Date),
    ByteCodec(#[serde(deserialize_with = "byte_codec::saved_id")] usize),
    // A distinct identity (including as a Map key) for the full owned allocation.
    ArrayBuffer(#[serde(deserialize_with = "byte_codec::saved_buffer")] usize),
    Url(#[serde(deserialize_with = "web_url::saved_url")] usize),
    SearchParams(web_url::ParamsId),
    Collection(usize),
    CollectionIterator(#[serde(deserialize_with = "web_url::saved_iterator")] usize),
}
impl V {
    fn truthy(&self) -> bool {
        !matches!(self, Self::Undefined | Self::Null | Self::Bool(false))
            && !matches!(self, Self::Num(n) if *n == 0.0 || n.is_nan())
            && !matches!(self, Self::BigInt(n) if n.is_zero())
            && !matches!(self, Self::Str(s) if s.is_empty())
    }
    fn text(&self) -> R<String> {
        Ok(match self {
            Self::Undefined => "undefined".into(),
            Self::Null => "null".into(),
            Self::Bool(b) => b.to_string(),
            Self::Num(n) if *n == 0.0 => "0".into(),
            Self::Num(n) if n.is_nan() => "NaN".into(),
            Self::Num(n) if *n == f64::INFINITY => "Infinity".into(),
            Self::Num(n) if *n == f64::NEG_INFINITY => "-Infinity".into(),
            Self::Num(n) => n.to_js_string(),
            Self::Str(s) => s.as_ref().clone(),
            Self::Str16(_) => return Err(utf16::unrepresentable()),
            _ => {
                return Err(fault(
                    "type",
                    "Expected primitive string conversion",
                    usize::MAX,
                    false,
                ))
            }
        })
    }
    fn number(&self) -> R<f64> {
        match self {
            Self::Num(n) => Ok(*n),
            Self::BigInt(_) => Err(fault("type", "Cannot implicitly convert BigInt to Number; use Number(value)", usize::MAX, false)),
            Self::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            Self::Null => Ok(0.0),
            Self::Str(s) => s
                .trim()
                .parse()
                .map_err(|_| fault("type", "Invalid number", usize::MAX, false)),
            _ => Err(fault("type", "Expected number", usize::MAX, false)),
        }
    }

    fn bitword(&self) -> R<u32> {
        let n = self.number()?;
        Ok(if n.is_finite() { n.trunc().rem_euclid(4_294_967_296.0) as u32 } else { 0 })
    }
}
#[derive(Clone, Serialize, Deserialize)]
enum Reference {
    Symbol(usize, getters::Symbol),
    ArrayLength(usize),
    Binding(usize, String),
    Array(usize, usize),
    Object(usize, String),
    RegExpIndex(#[serde(deserialize_with = "web_url::saved_regex")] usize),
    // None is a canonical numeric key outside the reference's array-index domain.
    ByteIndex(#[serde(deserialize_with = "byte_codec::saved_bytes")] usize, Option<u32>),
    UrlProperty(
        #[serde(deserialize_with = "web_url::saved_url")] usize,
        #[serde(deserialize_with = "web_url::saved_setter")] String,
    ),
}
enum Mutation {
    ExtendArray(usize, Vec<V>, bool),
    FillArray(usize, std::ops::Range<usize>, V),
    SpliceArray(usize, std::ops::Range<usize>, Vec<V>),
    Array(usize, usize, V),
    Object(usize, String, V),
    Collection(usize, usize, V, V),
}
#[derive(Serialize, Deserialize)]
struct Env {
    parent: Option<usize>,
    vars: BTreeMap<String, (V, bool)>,
}
#[derive(Clone)]
enum PendingHostCall {
    Queued { record: usize },
    Observe { record: usize, handle: String },
    Replay { record: usize },
}
impl PendingHostCall {
    fn record(&self) -> usize {
        match self {
            Self::Queued { record } | Self::Observe { record, .. } | Self::Replay { record } => *record,
        }
    }

    fn valid_handle(handle: &str) -> bool {
        !handle.is_empty() && handle.len() <= MAX_DURABLE_HANDLE_BYTES
    }
}
type PromiseSender = oneshot::Sender<R<V>>;
type Promise = Shared<BoxFuture<'static, R<V>>>;

fn promise_channel() -> (PromiseSender, Promise) {
    let (tx, rx) = oneshot::channel();
    let promise = async move {
        rx.await.unwrap_or_else(|_| {
            Err(fault("cancelled", "Promise interrupted", usize::MAX, true))
        })
    }
    .boxed()
    .shared();
    (tx, promise)
}

const HEAP_SAMPLE_BYTES: usize = 1024 * 1024;

impl State {
    // Measure retained arenas, not the sum of scratch allocations. Count the
    // wire representation without allocating another copy of the heap.
    fn heap_fits(&self, limit: usize) -> bool {
        struct Remaining(usize);
        impl std::io::Write for Remaining {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = self.0.checked_sub(bytes.len()).ok_or_else(|| std::io::Error::other("heap limit"))?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
        }
        // Include the channel and shared future, not just the pointer to it.
        let slots = self.promises.len().saturating_mul(PROMISE_BYTES)
            .saturating_add(self.envs.len().saturating_mul(std::mem::size_of::<Env>()))
            .saturating_add(self.arrays.iter().map(|a| a.capacity().saturating_mul(std::mem::size_of::<V>())).sum::<usize>());
        let Some(bytes) = limit.checked_sub(slots) else { return false };
        serde_json::to_writer(Remaining(bytes), &(
            (&self.objects, &self.arrays, &self.envs, &self.collections, &self.collection_iterators),
            (&self.urls, &self.search_params, &self.headers, &self.regex, &self.byte_codecs),
            (&self.generators, &self.script_errors, &self.holes, &self.literal_order, &self.console),
            (&self.integrity, &self.attributes, &self.getters, &self.instances, &self.date_updates),
            (&self.records, &self.logs),
        )).is_ok()
    }
}

struct State {
    instances: classes::Instances,
    rng: Option<std::num::NonZeroU64>,
    fatal: Option<Fault>,
    byte_codecs: byte_codec::Heap,
    function_ids: usize,
    arrays: Vec<Vec<V>>,
    holes: sparse::Masks,
    // Site -> cooked array id. Its raw array is the immediately following allocation.
    template_sites: BTreeMap<usize, usize>,
    integrity: integrity::Heap,
    attributes: descriptors::Heap,
    prototypes: prototype::Links,
    null_prototypes: std::collections::BTreeSet<usize>,
    caught_errors: std::collections::BTreeSet<usize>,
    script_errors: Vec<script_error::Entry>,
    objects: Vec<BTreeMap<String, V>>,
    getters: getters::Descriptors,
    iterator_methods: BTreeMap<usize, literal_spread::ScriptSlot>,
    symbol_records: BTreeMap<usize, usize>,
    literal_order: BTreeMap<usize,Vec<String>>,
    async_iterator_methods: BTreeMap<usize, literal_spread::ScriptSlot>,
    envs: Vec<Env>,
    steps: u64,
    yield_at: u64,
    allocated: usize,
    logs: Vec<String>,
    console: console::Local,
    log_bytes: usize,
    records: Vec<CallRecord>,
    promises: Vec<Promise>,
    generators: Vec<generator::Slot>,
    // Last unsettled direct pull per generator. Rebuilt from native jobs on restore.
    generator_pull_tails: BTreeMap<usize, usize>,
    running_generators: usize,
    regex: regex::Heap,
    date_updates: BTreeMap<std::num::NonZeroUsize, Option<i64>>,
    urls: web_url::Heap,
    search_params: web_url::ParamsHeap,
    headers: web_url::headers::Heap,
    collections: collection::Heap,
    collection_iterators: Vec<collection::Cursor>,
    pending_host_calls: BTreeMap<usize, PendingHostCall>,
    jobs: BTreeMap<usize, scheduler::Job>,
    tasks: Vec<JoinHandle<()>>,
    aborts: Vec<tokio::task::AbortHandle>,
    truncated: bool,
}

/// Observe the live interpreter state without extending its lifetime.
#[derive(Default)]
pub(crate) struct PauseObserver(Mutex<Weak<Mutex<State>>>);

impl PauseObserver {
    pub(crate) fn pending_tools(&self) -> Vec<PauseBlocker> {
        let state = self.0.lock().unwrap().upgrade();
        let Some(state) = state else {
            return Vec::new();
        };
        let state = state.lock().unwrap();
        checkpoint::non_checkpointable_calls(&state)
            .take(4)
            .map(|record| PauseBlocker {
                id: record.id.clone(),
                path: record.path.clone(),
            })
            .collect()
    }
}
// Also protects cancellation by dropping the execute future (e.g. HTTP disconnect).
// Abort handles remain registered even while cleanup has taken ownership of joins.
struct ExecutionGuard {
    state: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for ExecutionGuard {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let s = self.state.lock().unwrap();
        for handle in &s.aborts {
            handle.abort();
        }
    }
}
#[derive(Clone)]
struct Engine {
    sync_turn: bool,
    raw_reasons: bool,
    class_defs: Arc<lower::ClassDefs>,
    computed_methods: Arc<lower::MethodDefs>,
    source: Arc<str>,
    state: Arc<Mutex<State>>,
    host: Arc<dyn ToolHost>,
    catalog: Arc<Vec<ToolDescriptor>>,
    limits: Arc<Limits>,
    local: Arc<AtomicBool>,
    external: Arc<AtomicBool>,
    deadline: Option<Instant>,
    semaphore: Arc<Semaphore>,
    run_id: Option<uuid::Uuid>,
    // Checkpointable host workers take this gate before changing saved state
    // or committing a queued call to dispatch. Capture takes it before state.
    parked: Option<Arc<Mutex<bool>>>,
}
#[derive(Clone, Serialize, Deserialize)]
enum Flow {
    Next(V),
    Return(V),
    Break,
    Continue,
    BreakTo(usize),
    ContinueTo(usize),
}

impl Flow {
    fn at_loop(self, at: usize) -> Self {
        match self {
            Self::ContinueTo(target) if target == at => Self::Continue,
            other => other,
        }
    }

    fn at_label(self, at: usize) -> Self {
        match self {
            Self::BreakTo(target) if target == at => Self::Next(V::Undefined),
            other => other,
        }
    }
}

fn complete_finally(prior: R<Flow>, cleanup: R<Flow>) -> R<Flow> {
    match cleanup {
        Ok(Flow::Next(_)) => prior,
        abrupt => abrupt,
    }
}

fn mutable_declarations(init: Option<&Stmt>) -> Option<&Stmt> {
    init.filter(|stmt| stmt.kind.declarations().any(|(_, constant, _)| !constant))
}
impl Engine {
    fn diagnostic(&self, error: &Fault) -> Diagnostic {
        match error.at {
            Some(at) => {
                lower::diagnostic(&self.source, at, &error.kind, error.message.as_ref().clone())
            }
            None => Diagnostic {
                kind: error.kind.to_string(),
                message: error.message.as_ref().clone(),
                line: None,
                column: None,
            },
        }
    }
    async fn checkpoint(&self, at: usize, depth: usize) -> R<()> {
        self.step(at, depth)?;
        let yield_now = {
            let mut s = self.state.lock().unwrap();
            if s.steps >= s.yield_at {
                s.yield_at = s.steps.saturating_add(128);
                true
            } else {
                false
            }
        };
        if yield_now {
            tokio::task::yield_now().await;
            self.step(at, depth)?;
        }
        Ok(())
    }
    fn step(&self, at: usize, depth: usize) -> R<()> {
        if self.local.load(Ordering::Relaxed) || self.external.load(Ordering::Relaxed) {
            self.local.store(true, Ordering::Relaxed);
            return Err(self
                .state
                .lock()
                .unwrap()
                .fatal
                .clone()
                .unwrap_or_else(|| fault("cancelled", "Execution cancelled", at, true)));
        }
        if self.deadline.is_some_and(|end| Instant::now() >= end) {
            self.local.store(true, Ordering::Relaxed);
            return Err(fault(
                "timeout",
                "Execution wall-clock limit exceeded",
                at,
                true,
            ));
        }
        self.charge_steps(&mut self.state.lock().unwrap(), at, depth, 1)
    }
    fn charge_steps(&self, s: &mut State, at: usize, depth: usize, count: u64) -> R<()> {
        s.steps = s.steps.saturating_add(count);
        // Recursive async polls use the worker's native stack. This is not
        // the JSON or AST depth; flat operator chains use an explicit stack.
        let too_deep = depth >= self.limits.max_depth.min(NATIVE_DEPTH);
        if too_deep || self.limits.max_steps.is_some_and(|max| s.steps > max) {
            let error = fault("limit", if too_deep { "Evaluation depth exceeded; reduce nesting or recursion" } else { "Host step policy exceeded; reduce work" }, at, true);
            if s.fatal.is_none(){s.fatal=Some(error.clone());}
            self.local.store(true,Ordering::Relaxed);
            return Err(error);
        }
        Ok(())
    }
    fn reserve(&self, bytes: usize) -> R<()> {
        let mut s = self.state.lock().unwrap();
        self.admit(&mut s, bytes)
    }
    fn admit(&self, s: &mut State, bytes: usize) -> R<()> {
        let next = s.allocated.checked_add(bytes);
        let error = match next {
            None => Some(fault("limit","Data allocation overflow",usize::MAX,true)),
            Some(next) if self.limits.max_data_bytes.is_some_and(|max| next > max) => Some(fault("limit","Aggregate data allocation limit exceeded by host policy",usize::MAX,true)),
            Some(_) if bytes > self.limits.allocation_limit() => Some(fault("limit","Single allocation too large; process smaller chunks",usize::MAX,true)),
            Some(next) if next / HEAP_SAMPLE_BYTES != s.allocated / HEAP_SAMPLE_BYTES
                && !s.heap_fits(self.limits.allocation_limit()) => Some(fault("limit","Retained interpreter heap too large; retain fewer values",usize::MAX,true)),
            _ => None,
        };
        if let Some(error) = error {
            if s.fatal.is_none(){s.fatal=Some(error.clone());}
            self.local.store(true,Ordering::Relaxed);
            return Err(error);
        }
        s.allocated=next.expect("admitted allocation has a size");
        Ok(())
    }
    fn text(&self, v: &V) -> R<String> {
        if let V::ScriptError(id) = v { return self.error_text(*id); }
        if let V::BigInt(big) = v {
            return self.bigint_text(big, 10);
        }
        if let V::Object(id) = v {
            let mut state = self.state.lock().unwrap();
            if !state.caught_errors.contains(id) {
                self.admit(&mut state, 64)?;
                return Ok("[object Object]".into());
            }
            let primitive = |value: Option<&V>| -> R<V> {
                let value = value.unwrap_or(&V::Undefined);
                if !matches!(
                    value,
                    V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::Str(_)
                ) {
                    return Err(fault(
                        "type",
                        "Caught-error kind/message coercion requires primitive fields",
                        usize::MAX,
                        false,
                    ));
                }
                Ok(value.clone())
            };
            let kind = primitive(state.objects[*id].get("kind"))?;
            let message = primitive(state.objects[*id].get("message"))?;
            let length = |value: &V| if let V::Str(s) = value { s.len() } else { 64 };
            let size = length(&kind)
                .saturating_add(length(&message))
                .saturating_add(2);
            self.admit(&mut state, size.saturating_mul(2).saturating_add(64))?;
            drop(state);
            let mut output = String::with_capacity(size);
            for (index, value) in [&kind, &message].into_iter().enumerate() {
                if index == 1 {
                    output.push_str(": ");
                }
                if let V::Str(text) = value {
                    output.push_str(text);
                } else {
                    output.push_str(&value.text()?);
                }
            }
            return Ok(output);
        }
        self.reserve(match v {
            V::Str(s) => s.len().saturating_add(32),
            _ => 64,
        })?;
        v.text()
    }
    fn string(&self, s: String) -> R<V> {
        self.reserve(s.len() + 32)?;
        Ok(V::Str(Arc::new(s)))
    }
    fn template_substitution(&self, value: V) -> R<V> {
        // Coerce now, not after later substitutions run: both errors and reads of
        // mutable caught-error fields must precede any later substitution effects.
        if matches!(value, V::Str(_)) {
            Ok(value)
        } else {
            let text = self.text(&value)?;
            self.reserve(32)?;
            Ok(V::Str(Arc::new(text)))
        }
    }
    fn finish_template(&self, quasis: &[String], values: &[V]) -> R<V> {
        let invalid = || fault("checkpoint", "Invalid SillyScript template state", usize::MAX, true);
        let (tail, heads) = quasis.split_last().ok_or_else(invalid)?;
        if heads.len() != values.len() {
            return Err(invalid());
        }
        let mut len = tail.len();
        for (head, value) in heads.iter().zip(values) {
            let V::Str(text) = value else { return Err(invalid()); };
            len = len.saturating_add(head.len()).saturating_add(text.len());
        }
        self.reserve(len.saturating_add(32))?;
        let mut out = String::with_capacity(len);
        for (head, value) in heads.iter().zip(values) {
            let V::Str(text) = value else { return Err(invalid()); };
            out.push_str(head);
            out.push_str(text);
        }
        out.push_str(tail);
        Ok(V::Str(Arc::new(out)))
    }
    fn data_depth(&self, value: &V, depth: usize) -> R<()> {
        self.collection_data_depth(value, depth)
    }
    fn array_snapshot(&self, id: usize) -> R<Vec<V>> {
        let mut s = self.state.lock().unwrap();
        let bytes = s.arrays[id].len().saturating_mul(64).saturating_add(32);
        self.admit(&mut s, bytes)?;
        Ok(s.arrays[id].clone())
    }
    fn object_snapshot(&self, id: usize) -> R<BTreeMap<String, V>> {
        let mut s = self.state.lock().unwrap();
        let bytes = s.objects[id]
            .len()
            .saturating_mul(128)
            .saturating_add(s.objects[id].keys().map(String::len).sum::<usize>());
        self.admit(&mut s, bytes)?;
        Ok(s.objects[id].clone())
    }
    fn own_key_snapshot(&self, source: V, at: usize, depth: usize) -> R<Vec<V>> {
        self.step(at, depth)?;
        let mut state = self.state.lock().unwrap();
        let len = match source {
            V::Object(id) => state.objects[id].len(),
            V::Array(id) => state.arrays[id].len(),
            V::Str(ref text) => {
                self.charge_steps(&mut state, at, depth, text.len() as u64)?;
                text.encode_utf16().count()
            }
            V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) => return Ok(Vec::new()),
            _ => return Err(fault("type", "Unsupported for-in source", at, false)),
        };
        self.charge_steps(&mut state, at, depth, len as u64)?;
        let text_bytes = match source {
            V::Object(id) => state.objects[id].keys().try_fold(0usize, |bytes, key| {
                if blocked(key) {
                    return Err(fault("security", "Prototype access is forbidden", at, false));
                }
                Ok(bytes.saturating_add(key.len()))
            })?,
            // Any usize needs at most three decimal digits per byte.
            V::Array(_) | V::Str(_) => len.saturating_mul(3 * std::mem::size_of::<usize>()),
            _ => unreachable!(),
        };
        self.admit(&mut state, len.saturating_mul(64 + 32).saturating_add(text_bytes).saturating_add(32))?;
        // Snapshot names only. Never walk values or use the member dispatcher.
        Ok(match source {
            V::Object(id) => state.objects[id].keys().filter(|k| state.enumerable(id,k)).map(|key| V::Str(Arc::new(key.clone()))).collect(),
            V::Array(id) => (0..len).filter(|&i| !state.hole(id, i)).map(|i| V::Str(Arc::new(i.to_string()))).collect(),
            V::Str(_) => (0..len).map(|index| V::Str(Arc::new(index.to_string()))).collect(),
            _ => unreachable!(),
        })
    }
    fn item_snapshot(&self, kind: &S, source: V, at: usize, depth: usize) -> R<Vec<V>> {
        if matches!(kind, S::ForIn(..)) {
            self.for_in_snapshot(source, at, depth)
        } else if let V::Array(id) = source {
            self.array_snapshot(id)
        } else if let V::Str(text) = source {
            self.characters(&text, at, depth)
        } else {
            Err(fault("type", "for-of requires an array, string, Uint8Array, or native iterable", at, false))
        }
    }
    fn characters(&self, text: &str, at: usize, depth: usize) -> R<Vec<V>> {
        let mut state = self.state.lock().unwrap();
        self.charge_steps(&mut state, at, depth, text.len() as u64)?;
        let len = text.chars().count();
        self.admit(&mut state, len.saturating_mul(96).saturating_add(text.len()).saturating_add(32))?;
        drop(state);
        Ok(text.chars().map(|ch| V::Str(Arc::new(ch.to_string()))).collect())
    }
    fn template_site(&self, at: usize, segments: &[(Option<String>, String)]) -> R<V> {
        let mut s = self.state.lock().unwrap();
        if let Some(&id) = s.template_sites.get(&at) { return Ok(V::Array(id)); }
        self.admit(&mut s, segments.iter().fold(256usize, |n,(c,r)| n.saturating_add(256).saturating_add(c.as_ref().map_or(0,String::len)).saturating_add(r.len())))?;
        let id = s.arrays.len();
        s.arrays.push(segments.iter().map(|(c,_)| c.as_ref().map_or(V::Undefined, |c| V::Str(Arc::new(c.clone())))).collect());
        s.arrays.push(segments.iter().map(|(_,r)| V::Str(Arc::new(r.clone()))).collect());
        s.template_sites.insert(at,id);
        Ok(V::Array(id))
    }

    fn template_raw(&self, id: usize) -> R<V> {
        let mut s = self.state.lock().unwrap();
        let len = s.template_sites.len();
        self.charge_steps(&mut s,0,0,len as u64)?;
        Ok(if s.template_sites.values().any(|&i| i == id) { V::Array(id+1) } else { V::Undefined })
    }

    fn array(&self, a: Vec<V>) -> R<V> {
        for v in &a {
            self.data_depth(v, 1)?;
        }
        self.store_array(a)
    }
    fn store_array(&self, a: Vec<V>) -> R<V> {
        self.reserve(a.len().saturating_mul(64) + 32)?;
        let mut s = self.state.lock().unwrap();
        let id = s.arrays.len();
        s.arrays.push(a);
        Ok(V::Array(id))
    }

    fn array_construct(&self, args: Vec<V>, depth: usize) -> R<V> {
        if let [V::Num(length)] = args.as_slice() {
            if !(0.0..=10_000_000.0).contains(length) || length.fract() != 0.0 {
                return Err(fault("range", "Invalid array length", usize::MAX, false));
            }
            let len = *length as usize;
            let mut state = self.state.lock().unwrap();
            self.charge_steps(&mut state, 0, depth, len as u64)?;
            self.admit(&mut state, len.saturating_mul(64).saturating_add(32))?;
            let id = state.arrays.len();
            state.arrays.push(vec![V::Undefined; len]);
            if len != 0 { state.holes.insert(id, vec![true; len]); }
            return Ok(V::Array(id));
        }
        self.array(args)
    }

    fn append_array_text(&self, values: &[V], separator: &str, out: &mut String, depth: usize) -> R<()> {
        for (index, value) in values.iter().enumerate() {
            self.step(0, depth)?;
            if index != 0 {
                self.reserve(separator.len())?;
                out.push_str(separator);
            }
            match value {
                V::Null | V::Undefined => {}
                V::Array(id) => {
                    let nested = self.array_snapshot(*id)?;
                    self.append_array_text(&nested, ",", out, depth + 1)?;
                }
                other => {
                    let text = self.text(other)?;
                    self.reserve(text.len())?;
                    out.push_str(&text);
                }
            }
        }
        Ok(())
    }

    async fn close_generator_after_error(&self, id: usize, depth: usize, error: Fault) -> Fault {
        if error.fatal { return error; }
        let prior = Err(error);
        let outcome = match generator::close_sync_loop(self, id, depth, &prior).await {
            Some(outcome) => outcome,
            None => { let _ = generator::close(self, id); prior }
        };
        match outcome {
            Err(error) => error,
            Ok(_) => unreachable!("iterator close cannot suppress a thrown completion"),
        }
    }
    fn object(&self, o: BTreeMap<String, V>) -> R<V> {
        for v in o.values() {
            self.data_depth(v, 1)?;
        }
        self.store_object(o)
    }
    fn store_object(&self, o: BTreeMap<String, V>) -> R<V> {
        self.reserve(
            o.len().saturating_mul(128) + o.keys().map(String::len).sum::<usize>(),
        )?;
        let mut s = self.state.lock().unwrap();
        let id = s.objects.len();
        s.objects.push(o);
        Ok(V::Object(id))
    }
    fn mutate(&self, mutation: Mutation) -> R<Option<usize>> {
        self.step(0, 0)?;
        self.reserve(match &mutation {
            Mutation::Object(_, key, _) => key.len().saturating_add(128),
            _ => 64,
        })?;
        let mut s = self.state.lock().unwrap();
        if let Mutation::Object(id, key, _) = &mutation {
            s.check_write("object", *id, key, s.objects[*id].contains_key(key))?;
        }
        if let Mutation::Array(id, index, _) = &mutation {
            let len = s.arrays.get(*id).ok_or_else(|| fault("checkpoint", "Invalid array assignment target", usize::MAX, true))?.len();
            s.check_write("array", *id, &index.to_string(), *index < len && !s.hole(*id, *index))?;
            if *index >= u32::MAX as usize { return Err(fault("unsupported", "Array assignment requires an index below 4294967295", usize::MAX, false)); }
            if *index >= len {
                let extra = *index + 1 - len;
                self.charge_steps(&mut s, 0, 0, extra as u64)?;
                self.admit(&mut s, extra.saturating_mul(std::mem::size_of::<V>() + 64).saturating_add(index.saturating_add(129)))?;
            }
        }
        if let Mutation::ExtendArray(id, items, front) = &mutation {
            s.check_array_method(*id, Some(items.len() as i64))?;
            let new_len = s.arrays[*id]
                .len()
                .checked_add(items.len())
                .filter(|n| (*n as f64) <= MAX_SAFE_INTEGER)
                .ok_or_else(|| {
                    fault(
                        "limit",
                        "Array length overflow or unsafe integer length",
                        usize::MAX,
                        true,
                    )
                })?;
            if *front && !items.is_empty() {
                self.charge_steps(&mut s, 0, 0, new_len as u64)?;
            }
            let capacity_bytes = if new_len > s.arrays[*id].capacity() {
                s.arrays[*id].capacity().saturating_mul(2).max(new_len).max(4).saturating_mul(std::mem::size_of::<V>())
            } else {
                0
            };
            self.admit(
                &mut s,
                capacity_bytes.saturating_add(items.len().saturating_mul(64)),
            )?;
        }
        self.validate_mutation(&mut s, &mutation)?;
        match mutation {
            Mutation::ExtendArray(id, mut items, front) => {
                if self.external.load(Ordering::Relaxed)
                    || self.local.load(Ordering::Relaxed)
                {
                    return Err(fault(
                        "cancelled",
                        "Execution cancelled",
                        usize::MAX,
                        true,
                    ));
                }
                if self.deadline.is_some_and(|end| Instant::now() >= end) {
                    return Err(fault(
                        "timeout",
                        "Execution wall-clock limit exceeded",
                        usize::MAX,
                        true,
                    ));
                }
                let new_len = s.arrays[id].len()+items.len();
                let additional = if new_len > s.arrays[id].capacity() {s.arrays[id].capacity().saturating_mul(2).max(new_len).max(4)-s.arrays[id].len()} else {0};
                s.arrays[id].try_reserve_exact(additional).map_err(|_| {
                    fault(
                        "limit",
                        "Array capacity allocation failed",
                        usize::MAX,
                        true,
                    )
                })?;
                let added = items.len();
                if let Some(mask) = s.holes.get_mut(&id) {
                    mask.resize(new_len, false);
                    if front { mask.rotate_right(added); }
                }
                s.arrays[id].append(&mut items);
                if front && added != 0 {
                    s.arrays[id].rotate_right(added);
                }
                return Ok(Some(s.arrays[id].len()));
            }
            Mutation::Array(id, index, value) => {
                let len = s.arrays[id].len();
                if index >= len {
                    s.arrays[id].try_reserve_exact(index + 1 - len).map_err(|_| fault("limit", "Array growth allocation failed", usize::MAX, true))?;
                    if index > len || s.holes.contains_key(&id) {
                        s.holes.entry(id).or_insert_with(|| vec![false; len]).resize(index + 1, true);
                    }
                    s.arrays[id].resize(index + 1, V::Undefined);
                }
                s.arrays[id][index] = value;
                if let Some(mask) = s.holes.get_mut(&id) { mask[index] = false; }
            }
            Mutation::FillArray(..) | Mutation::SpliceArray(..) => unreachable!("committed by array method dispatch"),
            Mutation::Collection(..) => unreachable!("committed by collection dispatch"),
            Mutation::Object(id, key, value) => {
                if !s.objects[id].contains_key(&key) && s.literal_order.contains_key(&id) {self.admit(&mut s,64+key.len())?;s.literal_order.get_mut(&id).unwrap().push(key.clone());}
                s.objects[id].insert(key, value);
            }
        }
        Ok(None)
    }
    fn result_aliases(&self, value: V, aliases: &'static [ResultAlias]) -> R<V> {
        if aliases.is_empty() {
            return Ok(value);
        }
        let V::Object(root) = value else {
            return Err(fault(
                "type",
                "Host result aliases require an object result",
                usize::MAX,
                false,
            ));
        };
        self.reserve(aliases.len().saturating_mul(64))?;
        let mut names = std::collections::BTreeSet::new();
        for alias in aliases {
            self.step(usize::MAX, 0)?;
            if alias.path.len() >= self.limits.value_depth() {
                return Err(fault(
                    "limit",
                    "Host result alias path exceeds depth limit",
                    usize::MAX,
                    true,
                ));
            }
            if alias.name.is_empty()
                || blocked(alias.name)
                || alias
                    .path
                    .iter()
                    .any(|key| key.is_empty() || blocked(key))
            {
                return Err(fault(
                    "security",
                    "Forbidden host result alias name/path",
                    usize::MAX,
                    false,
                ));
            }
            if !names.insert(alias.name) {
                return Err(fault(
                    "alias",
                    "Duplicate host result alias name",
                    usize::MAX,
                    false,
                ));
            }
        }
        drop(names);
        let mut resolved = Vec::with_capacity(aliases.len());
        for alias in aliases {
            let mut target = Some(V::Object(root));
            for key in alias.path {
                self.step(usize::MAX, 0)?;
                let state = self.state.lock().unwrap();
                target = match target {
                    Some(V::Object(id)) => state.objects[id].get(*key).cloned(),
                    Some(V::Array(id)) => key
                        .parse::<usize>()
                        .ok()
                        .and_then(|index| state.arrays[id].get(index).cloned()),
                    _ => None,
                };
                if target.is_none() {
                    break;
                }
            }
            if let Some(target) = target {
                let conflict =
                    self.state.lock().unwrap().objects[root].contains_key(alias.name);
                if conflict {
                    self.reserve(alias.name.len().saturating_add(96))?;
                    return Err(fault(
                        "alias",
                        format!(
                            "Host result alias conflicts with existing field: {}",
                            alias.name
                        ),
                        usize::MAX,
                        false,
                    ));
                }
                resolved.push((alias.name, target));
            }
        }
        for (name, target) in resolved {
            self.reserve(name.len())?;
            self.mutate(Mutation::Object(root, name.to_owned(), target))?;
        }
        Ok(V::Object(root))
    }
    fn env(&self, parent: usize) -> R<usize> {
        self.reserve(128)?;
        let mut s = self.state.lock().unwrap();
        let id = s.envs.len();
        s.envs.push(Env {
            parent: Some(parent),
            vars: BTreeMap::new(),
        });
        Ok(id)
    }
    fn iteration_env(
        &self,
        parent: usize,
        previous: usize,
        init: &Stmt,
        depth: usize,
    ) -> R<usize> {
        let env = self.env(parent)?;
        let copy = |name: &str| self.bind(env, name, self.get(previous, name)?, false);
        for (target, constant, _) in init.kind.declarations() {
            if !constant {
                match target {
                    BindingTarget::Name(name) => copy(name)?,
                    BindingTarget::Pattern(pattern) => {
                        self.copy_pattern_bindings(pattern, init.at, depth + 1, &copy)?;
                    }
                }
            }
        }
        Ok(env)
    }
    fn copy_pattern_bindings(
        &self,
        pattern: &Pattern,
        at: usize,
        depth: usize,
        copy: &impl Fn(&str) -> R<()>,
    ) -> R<()> {
        self.step(at, depth)?;
        match pattern {
            Pattern::Name(name) => copy(name)?,
            Pattern::Object(properties) | Pattern::ObjectRest(properties, _) => {
                for (_, child) in properties {
                    self.copy_pattern_bindings(child, at, depth + 1, copy)?;
                }
            }
            Pattern::ComputedObject(properties, _) => {
                for (_, child) in properties {
                    self.copy_pattern_bindings(child, at, depth + 1, copy)?;
                }
            }
            Pattern::Array(items) | Pattern::ArrayRest(items, _) => {
                for item in items {
                    if let Some(child) = item {
                        self.copy_pattern_bindings(child, at, depth + 1, copy)?;
                    } else {
                        self.step(at, depth + 1)?;
                    }
                }
            }
            Pattern::Default(child, _) => self.copy_pattern_bindings(child, at, depth + 1, copy)?,
            Pattern::Member(_) => return Err(fault("unsupported", "Member target in a binding declaration", at, false)),
        }
        if let Some(rest) = pattern.rest() {
            self.copy_pattern_bindings(rest, at, depth + 1, copy)?;
        }
        Ok(())
    }
    fn bind(&self, env: usize, name: &str, value: V, constant: bool) -> R<()> {
        if lower::reserved(name) || blocked(name) {
            return Err(fault("binding", "Reserved binding", usize::MAX, false));
        }
        self.reserve(name.len() + 96)?;
        let mut s = self.state.lock().unwrap();
        if s.envs[env].vars.contains_key(name) {
            return Err(fault(
                "binding",
                format!("Duplicate binding: {name}"),
                usize::MAX,
                false,
            ));
        }
        s.envs[env].vars.insert(name.into(), (value, constant));
        Ok(())
    }
    fn get(&self, env: usize, name: &str) -> R<V> {
        if name=="#derived-this" {let cell=self.get(env,"#cell")?;return if matches!(cell,V::Undefined){Err(fault("type","Derived receiver is not initialized",usize::MAX,false))}else{Ok(cell)};}
        self.lookup_name(env, name, false)
    }
    fn lookup_name(&self, mut env: usize, name: &str, allow_missing: bool) -> R<V> {
        if let Some(export @ ("TextEncoder" | "TextDecoder" | "URL" | "URLSearchParams" | "atob" | "btoa")) = name.strip_prefix("#import:") {
            return Ok(V::Builtin(export.into()));
        }
        match name {
            "undefined" => return Ok(V::Undefined),
            "tools" => return Ok(V::ToolNamespace(String::new())),
            "search" | "describe" | "JSON" | "Object" | "Array" | "String" | "Number" | "Boolean" | "Function" | "BigInt" | "RegExp" | "Date" | "URL" | "Math" | "Map" | "Set"
            | "URLSearchParams"
            | "Headers"
            | "console" | "Promise" => return Ok(V::Builtin(name.into())),
            _ => {}
        }
        let s = self.state.lock().unwrap();
        loop {
            if let Some((v, _)) = s.envs[env].vars.get(name) {
                return Ok(v.clone());
            }
            match s.envs[env].parent {
                Some(p) => env = p,
                None => break,
            }
        }
        // New globals are fallbacks so previously saved source can still shadow them.
        match name {
            "Infinity" => return Ok(V::Num(f64::INFINITY)),
            "NaN" => return Ok(V::Num(f64::NAN)),
            "Iterator" | "Symbol" | "WeakMap" | "WeakSet" => return Ok(V::Builtin(name.into())),
            n if crate::members::Wide::named(n).is_some() || crate::members::error_constructor(n) => return Ok(V::Builtin(n.into())),
            "parseInt" => return Ok(V::Builtin("Number.parseInt".into())),
            "parseFloat" => return Ok(V::Builtin("Number.parseFloat".into())),
            "isNaN" | "isFinite" => return Ok(V::Builtin(name.into())),
            _ => {}
        }
        if matches!(name, "structuredClone" | "encodeURI" | "decodeURI" | "encodeURIComponent" | "decodeURIComponent" | "atob" | "btoa"
            | "TextEncoder" | "TextDecoder" | "Uint8Array" | "ArrayBuffer" | "Buffer" | "require" | "#dynamicImport") {
            return Ok(V::Builtin(name.into()));
        }
        if allow_missing { return Ok(V::Undefined); }
        Err(fault(
            "name",
            format!("Unknown identifier: {name}"),
            usize::MAX,
            false,
        ))
    }
    fn set(&self, mut env: usize, name: &str, value: V) -> R<()> {
        let mut s = self.state.lock().unwrap();
        loop {
            if let Some((v, constant)) = s.envs[env].vars.get_mut(name) {
                if *constant {
                    return Err(fault(
                        "binding",
                        format!("Cannot assign const {name}"),
                        usize::MAX,
                        false,
                    ));
                }
                *v = value;
                return Ok(());
            }
            match s.envs[env].parent {
                Some(p) => env = p,
                None => break,
            }
        }
        Err(fault(
            "name",
            format!("Assignment to unknown binding: {name}"),
            usize::MAX,
            false,
        ))
    }
    fn charge_json_clone(&self, root: &Value, _: usize) -> R<()> {
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            self.step(0, 0)?;
            self.reserve(64)?;
            match node {
                Value::String(s) => self.reserve(s.len())?,
                Value::Array(items) => {
                    self.reserve(items.len().saturating_mul(64))?;
                    pending.extend(items);
                }
                Value::Object(fields) => {
                    self.reserve(fields.len().saturating_mul(128))?;
                    for key in fields.keys() { self.reserve(key.len())?; }
                    pending.extend(fields.values());
                }
                _ => {}
            }
        }
        Ok(())
    }
    // Host trees have no cycles or aliases. Check depth once on the way in,
    // without recursive evaluator frames or re-walking every subtree.
    fn import_host_tree(&self, root: &Value) -> R<V> {
        enum Visit<'a> { Enter(&'a Value, usize), Array(usize), Object(&'a serde_json::Map<String, Value>) }
        let limit = self.limits.value_depth();
        let mut work = vec![Visit::Enter(root, 0)];
        let mut values = Vec::new();
        while let Some(visit) = work.pop() {
            self.step(0, 0)?;
            let value = match visit {
                Visit::Enter(node, depth) => {
                    if depth >= limit && (node.is_array() || node.is_object()) {
                        return Err(fault("type", format!("Host JSON exceeds {limit} container levels"), 0, false));
                    }
                    match node {
                        Value::Array(a) => {
                            self.reserve(a.len().saturating_mul(128))?;
                            work.push(Visit::Array(a.len()));
                            work.extend(a.iter().rev().map(|v| Visit::Enter(v, depth + 1)));
                            continue;
                        }
                        Value::Object(o) => {
                            self.reserve(o.len().saturating_mul(192))?;
                            work.push(Visit::Object(o));
                            for (key, v) in o.iter().rev() {
                                if blocked(key) { return Err(fault("security", "Prototype keys are forbidden", usize::MAX, false)); }
                                self.reserve(key.len())?;
                                work.push(Visit::Enter(v, depth + 1));
                            }
                            continue;
                        }
                        scalar => self.from_json(scalar, 0)?,
                    }
                }
                Visit::Array(n) => self.store_array(values.split_off(values.len() - n))?,
                Visit::Object(o) => {
                    let fields = o.keys().cloned().zip(values.drain(values.len() - o.len()..)).collect();
                    self.store_object(fields)?
                }
            };
            values.push(value);
        }
        Ok(values.pop().expect("host tree root"))
    }
    fn from_json(&self, j: &Value, depth: usize) -> R<V> {
        self.step(0, depth)?;
        Ok(match j {
            Value::Null => V::Null,
            Value::Bool(b) => V::Bool(*b),
            Value::Number(n) => {
                let f = n.as_f64().ok_or_else(|| {
                    fault("type", "JSON number outside finite range", 0, false)
                })?;
                if !f.is_finite() || (f.fract() == 0.0 && f.abs() > MAX_SAFE_INTEGER) {
                    return Err(fault("type","Unsafe integer JSON value exceeds JavaScript Number's exact range",0,false));
                }
                V::Num(f)
            }
            Value::String(s) => {
                self.reserve(s.len() + 32)?;
                V::Str(Arc::new(s.clone()))
            }
            Value::Array(_) | Value::Object(_) => self.import_host_tree(j)?,
        })
    }
    fn json(&self, v: &V, depth: usize) -> R<Value> {
        self.json_mode(v, depth, false)
    }
    fn json_mode(&self, v: &V, depth: usize, stringify: bool) -> R<Value> {
        self.json_filtered(v, depth, stringify, None)
    }

    fn json_filtered(&self, v: &V, depth: usize, stringify: bool, keys: Option<&json_allowlist::Keys>) -> R<Value> {
        self.step(0, depth)?;
        self.export_tree(v, stringify, keys, if stringify { "range" } else { "type" })
    }

    fn export_tree(&self, root: &V, stringify: bool, keys: Option<&json_allowlist::Keys>, depth_error: &'static str) -> R<Value> {
        enum Visit { Enter(V, usize), Array(usize), Object(Vec<String>) }
        let mut work = vec![Visit::Enter(root.clone(), 0)];
        let mut values = Vec::new();
        let limit = self.limits.value_depth();
        let mut remaining = self.limits.allocation_limit();
        while let Some(visit) = work.pop() {
            self.step(0, 0)?;
            let value = match visit {
                Visit::Enter(node, depth) => {
                    if depth >= limit && matches!(node, V::Array(_) | V::Object(_)) {
                        return Err(fault(depth_error, format!("JSON value exceeds {limit} container levels"), usize::MAX, false));
                    }
                    let cost = match &node { V::Str(s) => s.len(), _ => 0 }.saturating_add(64);
                    remaining = remaining.checked_sub(cost).ok_or_else(|| fault("limit", "Expanded JSON value too large", 0, true))?;
                    match node {
                        V::Array(id) => {
                            let items = self.array_snapshot(id)?;
                            self.reserve(items.len().saturating_mul(64))?;
                            work.push(Visit::Array(items.len()));
                            work.extend(items.into_iter().rev().map(|v| Visit::Enter(v, depth + 1)));
                            continue;
                        }
                        V::Object(id) => {
                            let fields: Vec<_> = if let Some(keys) = keys {
                                keys.snapshot(self, id, 0)?.into_iter().map(|(k,v)| (k.to_owned(),v)).collect()
                            } else {
                                let mut fields = Vec::new();
                                for (k,v) in self.object_snapshot(id)? {
                                    if !self.state.lock().unwrap().enumerable(id,&k) {
                                        if stringify { continue; }
                                        return Err(fault("type", "Non-enumerable properties are not host JSON data", usize::MAX, false));
                                    }
                                    if stringify && matches!(v, V::Undefined) { continue; }
                                    self.reserve(k.len())?;
                                    fields.push((k,v));
                                }
                                fields
                            };
                            self.reserve(fields.len().saturating_mul(128))?;
                            let (names, children): (_, Vec<_>) = fields.into_iter().unzip();
                            work.push(Visit::Object(names));
                            work.extend(children.into_iter().rev().map(|v| Visit::Enter(v, depth + 1)));
                            continue;
                        }
                        other => self.json_scalar(&other, stringify)?,
                    }
                }
                Visit::Array(len) => Value::Array(values.split_off(values.len() - len)),
                Visit::Object(names) => {
                    let children = values.split_off(values.len() - names.len());
                    Value::Object(names.into_iter().zip(children).collect())
                }
            };
            values.push(value);
        }
        Ok(values.pop().expect("one exported root"))
    }

    fn json_scalar(&self, v: &V, stringify: bool) -> R<Value> {
        Ok(match v {
            V::Undefined if stringify => Value::Null,
            V::Collection(id) if stringify && self.state.lock().unwrap().collections.is_weak(*id) => {
                self.reserve(64)?;
                Value::Object(Default::default())
            }
            V::ScriptError(id) if stringify => {
                let e = self.state.lock().unwrap().script_errors[*id].clone();
                self.reserve(128 + e.message.as_ref().map_or(0, |s| s.len()))?;
                serde_json::json!({"name": e.name, "message": e.message.as_deref().map(String::as_str).unwrap_or("")})
            }
            V::ScriptError(_) => return Err(fault("type", "Error is not host JSON data", usize::MAX, false)),
            V::BigInt(_) => return Err(fault("type", "BigInt is not JSON data; convert it explicitly with String(value)", usize::MAX, false)),
            V::RegExp(_) => return Err(fault("type", "RegExp values cannot be serialized", usize::MAX, false)),
            V::Date(date) if stringify => match self.date_millis(*date) {
                Some(ms) => {
                    self.reserve(date::MAX_ISO_LEN)?;
                    Value::String(date::iso_string(ms))
                }
                None => Value::Null,
            },
            V::Date(_) => return Err(fault("type", "Date is not JSON data; convert it explicitly with toJSON()", usize::MAX, false)),
            V::ByteCodec(_) | V::ArrayBuffer(_) => return Err(fault("type", "Native byte-codec values are not JSON data; convert bytes explicitly with decode() or toHex()", usize::MAX, false)),
            V::Url(id) if stringify => Value::String(self.url_href(*id)?),
            V::Url(_) => return Err(fault("type", "URL is not host JSON data; convert it explicitly with .href or .toJSON()", usize::MAX, false)),
            V::SearchParams(_) if stringify => Value::Object(serde_json::Map::new()),
            V::SearchParams(_) => return Err(fault("type", "URLSearchParams is not JSON data; convert it explicitly with .toString()", usize::MAX, false)),
            V::Collection(_) => return Err(fault("type", "Map and Set values cannot be serialized; return their data explicitly", usize::MAX, false)),
            V::CollectionIterator(_) => return Err(fault("type", "Collection iterators cannot be serialized; return their data explicitly", usize::MAX, false)),
            V::Undefined => {
                return Err(fault(
                    "type",
                    "Undefined is not JSON data; omit optional properties explicitly",
                    0,
                    false,
                ))
            }
            V::Null => Value::Null,
            V::Bool(b) => (*b).into(),
            V::Num(n) if n.is_finite() && n.fract() == 0.0 => {
                if n.abs() > MAX_SAFE_INTEGER {
                    return Err(fault("type","Unsafe integer JSON value exceeds JavaScript Number's exact range",0,false));
                }
                if *n >= 0.0 {
                    Value::from(*n as u64)
                } else {
                    Value::from(*n as i64)
                }
            }
            V::Num(n) => serde_json::Number::from_f64(*n)
                .ok_or_else(|| {
                    fault(
                        "type",
                        "Nonfinite JSON output is forbidden",
                        usize::MAX,
                        false,
                    )
                })?
                .into(),
            V::Str(s) => {
                self.reserve(s.len())?;
                s.as_ref().clone().into()
            }
            V::Str16(_) => return Err(utf16::unrepresentable()),
            V::Object(_) | V::Array(_) => unreachable!("containers use the iterative JSON walk"),
            _ => {
                return Err(fault(
                    "type",
                    "Functions, generators, capabilities and unawaited promises cannot be serialized",
                    usize::MAX,
                    false,
                ))
            }
        })
    }
    fn member(&self, value: V, key: String) -> R<V> {
        if blocked(&key) {
            return Err(fault(
                "security",
                "Prototype access is forbidden",
                usize::MAX,
                false,
            ));
        }
        match value {
            V::Builtin(ref name) if name == "Iterator" && key == "from" => self.iterator_function(V::Undefined, "from"),
            ref iter if crate::members::iterator_helper(&key) && self.is_iterator_instance(iter) => self.iterator_function(value, &key),
            V::Builtin(ref name) if name == "Symbol" && key == "iterator" => Ok(V::IteratorSymbol),
            V::Builtin(ref name) if name == "Symbol" && key == "asyncIterator" => Ok(V::AsyncIteratorSymbol),
            V::Builtin(ref name) if name == "Symbol" && key == "toPrimitive" => Ok(V::ToPrimitiveSymbol),
            V::Builtin(ref name) if name == "Symbol" && key == "toStringTag" => Ok(V::ToStringTagSymbol),
            ref sym if realm_surface::symbol_name(sym).is_some() && key == "description" => self.string(realm_surface::symbol_name(sym).unwrap().into()),
            ref sym if realm_surface::symbol_name(sym).is_some() && matches!(key.as_str(), "toString" | "valueOf") => {
                self.reserve(key.len() + std::mem::size_of::<V>())?;
                Ok(V::Method(Box::new(value), key))
            }
            V::Builtin(ref n) if crate::members::error_constructor(n) && key == "isError" => Ok(V::Builtin("Error.isError".into())),
            V::ScriptError(id) => self.error_member(id, &key),
            V::Builtin(ref n) if matches!(key.as_str(), "name" | "length") && crate::members::global_arity(n).is_some() => {
                if key == "name" { self.string(n.strip_prefix("Number.").unwrap_or(n).to_owned()) }
                else { Ok(V::Num(f64::from(crate::members::global_arity(n).unwrap()))) }
            }
            ref f @ V::Function(..) if self.class_site(&self.state.lock().unwrap(),f).is_some() => Ok(self.static_value(f,&key).unwrap_or(V::Undefined)),
            V::Collection(id) => self.collection_member(id, key),
            V::Function(ref f, env, _) if matches!(key.as_str(), "name" | "length") => self.function_metadata(f, env, &key),
            V::Function(..) if function_surface::helper(&key) => Ok(V::Builtin(format!("#fn:{key}"))),
            V::CollectionIterator(id) => self.collection_iterator_member(id, key),
            V::RegExp(_) if crate::members::regexp_method(&key) => {
                self.reserve(key.len().saturating_add(std::mem::size_of::<V>()))?;
                Ok(V::Method(Box::new(value), key))
            }
            V::RegExp(id) => self.regexp_property(id, &key),
            V::ByteCodec(id) => self.codec_member(id, key, false),
            V::ArrayBuffer(_) if key == "slice" => {
                self.reserve(key.len() + std::mem::size_of::<V>())?;
                Ok(V::Method(Box::new(value), key))
            }
            V::ArrayBuffer(id) if key == "byteLength" => Ok(V::Num(self.state.lock().unwrap().byte_codecs.bytes(id).ok_or_else(|| fault("checkpoint", "Invalid buffer handle", usize::MAX, true))?.len() as f64)),
            V::Date(_) if crate::members::allowed(crate::members::Receiver::Date, &key) => {
                self.reserve(key.len().saturating_add(std::mem::size_of::<V>()))?;
                Ok(V::Method(Box::new(value), key))
            }
            V::Url(id) => self.url_member(id, key),
            V::SearchParams(id) => self.search_params_member(id, key),
            V::Array(id) if regex::is_match_property(&key) => self.regexp_match_property(id, &key),
            V::ToolNamespace(prefix) => {
                // Resolve a search result as data, never by evaluating source.
                if prefix.is_empty() && (key.starts_with("tools.") || key.starts_with("tools[")) {
                    for descriptor in self.catalog.iter() {
                        self.step(0, 0)?;
                        if tool_expression(&descriptor.path) == key {
                            return Ok(V::Tool(descriptor.path.clone()));
                        }
                    }
                }
                let path = if prefix.is_empty() {
                    key
                } else {
                    format!("{prefix}.{key}")
                };
                if self.catalog.iter().any(|d| d.path == path) {
                    Ok(V::Tool(path))
                } else if self
                    .catalog
                    .iter()
                    .any(|d| d.path.starts_with(&format!("{path}.")))
                {
                    Ok(V::ToolNamespace(path))
                } else {
                    Err(fault(
                        "tool",
                        format!("Tool is not in catalog: tools.{path}"),
                        usize::MAX,
                        false,
                    ))
                }
            }
            V::GetterRecord(_) | V::Object(_) if self.own_getter(&value, &key)?.is_some() => Err(getters::unsupported()),
            V::GetterRecord(id) | V::Object(id) if self.is_accessor(id, &key) => Ok(V::Undefined),
            V::Object(id) | V::GetterRecord(id) => self.class_lookup(id, &key),
            V::Array(id) if key == "length" => {
                Ok(V::Num(self.state.lock().unwrap().arrays[id].len() as f64))
            }
            V::Array(id) if key == "raw" => self.template_raw(id),
            V::Str(s) if key == "length" => Ok(V::Num(s.encode_utf16().count() as f64)),
            V::Str16(s) if key == "length" => Ok(V::Num(s.len() as f64)),
            V::Array(id) if key.parse::<usize>().is_ok() => {
                if key.parse::<usize>().unwrap().to_string() != key { return Ok(V::Undefined); }
                Ok(self.state.lock().unwrap().arrays[id]
                    .get(key.parse::<usize>().unwrap())
                    .cloned()
                    .unwrap_or(V::Undefined))
            }
            ref s if s.units().is_some() && key.parse::<usize>().is_ok() => {
                let index = key.parse::<usize>().unwrap();
                if key != index.to_string() { return Ok(V::Undefined); }
                match s.units().unwrap().nth(index) {
                    Some(unit) => self.unit_string([unit].into_iter(), 1),
                    None => Ok(V::Undefined),
                }
            }
            V::Array(_) if array_method(&key) => Ok(V::Method(Box::new(value), key)),
            V::Str(_) | V::Str16(_) if string_method(&key) => Ok(V::Method(Box::new(value), key)),
            V::Num(_) if crate::members::allowed(crate::members::Receiver::Number, &key) => {
                Ok(V::Method(Box::new(value), key))
            }
            V::Bool(_) if crate::members::allowed(crate::members::Receiver::Boolean, &key) => {
                self.reserve(key.len().saturating_add(std::mem::size_of::<V>()))?;
                Ok(V::Method(Box::new(value), key))
            }
            V::BigInt(_) if crate::members::allowed(crate::members::Receiver::BigInt, &key) => {
                self.reserve(key.len().saturating_add(std::mem::size_of::<V>()))?;
                Ok(V::Method(Box::new(value), key))
            }
            V::Promise(_) if scheduler::Reaction::supports(&key) => Ok(V::Method(Box::new(value), key)),
            V::Generator(_) if matches!(key.as_str(), "next" | "return" | "throw") => Ok(V::Method(Box::new(value), key)),
            V::Builtin(ref b) if crate::members::Wide::named(b).is_some() || matches!(b.as_str(), "Math" | "Number" | "Uint8Array" | "Buffer") => {
                if let Some(value) = crate::members::numeric_constant(b, &key) {
                    Ok(V::Num(value))
                } else if builtin_member(b, &key) {
                    Ok(V::Builtin(format!("{b}.{key}")))
                } else {
                    Err(fault("unsupported", format!("Unsupported member operation: {key}"), usize::MAX, false))
                }
            }
            V::Builtin(ref b) if builtin_member(b, &key) => Ok(V::Builtin(format!("{b}.{key}"))),
            _ => Err(fault(
                "unsupported",
                format!("Unsupported member operation: {key}"),
                usize::MAX,
                false,
            )),
        }
    }
    fn spawn<F>(&self, future: F) -> R<V>
    where
        F: std::future::Future<Output = R<V>> + Send + 'static,
    {
        self.spawn_indexed(move |_| future)
    }

    fn spawn_indexed<F, Fut>(&self, run: F) -> R<V>
    where
        F: FnOnce(usize) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = R<V>> + Send + 'static,
    {
        let engine = self.clone();
        self.spawn_with(move |id, tx| async move {
            let result = run(id).await.map_err(|error| engine.retain_fault_details(error));
            if let Err(error) = &result {
                if error.fatal {
                    engine.note_fatal(&mut engine.state.lock().unwrap(), error);
                }
            }
            let _ = tx.send(result);
        })
    }

    // Polls share message storage, but checkpoints encode each retained fault
    // independently. Charge each explicit fault that settles a new slot.
    fn retain_fault_details(&self, error: Fault) -> Fault {
        if !error.fatal && error.has_retained_details() {
            if let Err(limit) = self.reserve(error.retained_bytes()) {
                return limit;
            }
        }
        error
    }

    fn note_fatal(&self, state: &mut State, error: &Fault) {
        if state.fatal.is_none() {
            state.fatal = Some(error.clone());
        }
        self.local.store(true, Ordering::Relaxed);
    }

    fn track_task(state: &mut State, task: JoinHandle<()>) {
        state.aborts.push(task.abort_handle());
        state.tasks.push(task);
    }

    fn spawn_with<F, T>(&self, run: F) -> R<V>
    where
        F: FnOnce(usize, PromiseSender) -> T,
        T: std::future::Future<Output = ()> + Send + 'static,
    {
        let (id, tx) = self.promise_slot()?;
        Self::track_task(&mut self.state.lock().unwrap(), tokio::spawn(run(id, tx)));
        Ok(V::Promise(id))
    }

    fn promise_slot(&self) -> R<(usize, PromiseSender)> {
        self.promise_slot_locked(&mut self.state.lock().unwrap())
    }

    fn promise_slot_locked(&self, s: &mut State) -> R<(usize, PromiseSender)> {
        self.admit(s, PROMISE_BYTES)?;
        let (tx, promise) = promise_channel();
        if s.promises.len() >= crate::MAX_PENDING_PROMISES
            && s.promises.iter().filter(|p| p.peek().is_none()).take(crate::MAX_PENDING_PROMISES).count() == crate::MAX_PENDING_PROMISES {
            let error = fault("limit", "Promise count limit exceeded", usize::MAX, true);
            s.fatal = Some(error.clone());
            self.local.store(true, Ordering::Relaxed);
            return Err(error);
        }
        let id = s.promises.len();
        s.promises.push(promise);
        Ok((id, tx))
    }
    fn resolve(&self, value: V, depth: usize) -> BoxFuture<'_, R<V>> {
        async move {
            self.step(0, depth)?;
            if let V::Promise(id) = value {
                if self.sync_turn { return Err(fault("unsupported", "Synchronous generator calls cannot wait on a promise", 0, false)); }
                let promise = self.state.lock().unwrap().promises[id].clone();
                let v = self.wait(promise).await?;
                self.resolve(v, depth + 1).await
            } else {
                Ok(value)
            }
        }
        .boxed()
    }
    async fn wait<T>(&self, future: impl std::future::Future<Output = R<T>>) -> R<T> {
        self.wait_checked(future, || self.step(0, 0)).await
    }
    async fn wait_checked<T>(
        &self, future: impl std::future::Future<Output = R<T>>, mut check: impl FnMut() -> R<()>,
    ) -> R<T> {
        tokio::pin!(future);
        loop {
            check()?;
            tokio::select! { result = &mut future => return result, _ = tokio::time::sleep(Duration::from_millis(5)) => {} }
        }
    }
    async fn eval(&self, e: &Expr, env: usize, depth: usize) -> R<V> {
        Ok(self.eval_chain_step(e, env, depth).await?.unwrap_or(V::Undefined))
    }

    // None is an in-flight short circuit, distinct from an actual undefined lookup.
    fn eval_chain_step<'a>(&'a self, e: &'a Expr, env: usize, depth: usize) -> BoxFuture<'a, R<Option<V>>> {
        self.eval_operand(e, env, depth, false)
    }

    fn eval_operand<'a>(&'a self, e: &'a Expr, env: usize, depth: usize, callee: bool) -> BoxFuture<'a, R<Option<V>>> {
        async move {
            self.checkpoint(e.at, depth).await?;
            let result: R<Option<V>> = async {
                Ok(Some(match &e.kind {
                    E::ClassInstance(site) => self.class_instance(*site, env)?,
                    E::Elision => V::Undefined,
                    E::TemplateSite(segments) => self.template_site(e.at, segments)?,
                    E::Literal(j) => self.from_json(j, depth + 1)?,
                    E::BigInt(big) => V::BigInt(big.clone()),
                    E::RegExp(source, flags) => self.regexp_literal(source, flags, depth + 1)?,
                    E::Name(n) => self.get(env, n)?,
                    E::Array(a) => {
                        self.reserve(a.len().saturating_mul(64))?;
                        let mut out = Vec::with_capacity(a.len());
                        for e in a {
                            out.push(self.eval(e, env, depth + 1).await?);
                        }
                        self.array(out)?
                    }
                    E::Template { quasis, substitutions } => {
                        self.reserve(substitutions.len().saturating_mul(64))?;
                        let mut values = Vec::with_capacity(substitutions.len());
                        for substitution in substitutions {
                            let value = self.eval(substitution, env, depth + 1).await?;
                            values.push(self.template_substitution(value)?);
                        }
                        self.finish_template(quasis, &values)?
                    }
                    E::KeyedGetterObject(items) => {
                        self.reserve(items.len().saturating_mul(64))?;
                        let mut values = Vec::with_capacity(items.len());
                        for item in items { values.push(self.eval(item, env, depth + 1).await?); }
                        self.keyed_getter_record(values.into_iter())?
                    }
                    E::GetterObject(o) => {
                        self.reserve(o.len().saturating_mul(128))?;
                        let mut entries = Vec::with_capacity(o.len());
                        for (key, expr) in o {
                            self.reserve(key.len())?;
                            entries.push((key.clone(), self.eval(expr, env, depth + 1).await?));
                        }
                        self.getter_record(entries)?
                    }
                    E::Object(o) => {
                        self.reserve(o.len().saturating_mul(128))?;
                        let mut out = BTreeMap::new();
                        for (k, e) in o {
                            self.reserve(k.len())?;
                            out.insert(k.clone(), self.eval(e, env, depth + 1).await?);
                        }
                        self.object(out)?
                    }
                    E::SpreadArray(_) | E::SpreadObject(_) | E::ComputedObject(_) => {
                        let mut draft = SpreadDraft::new(&e.kind).expect("literal draft");
                        while let Some(operand) = e.kind.draft_child(draft.next()) {
                            let value = self.eval(operand, env, depth + 1).await?;
                            draft.accept(self, &e.kind, value, operand.at, depth)?;
                        }
                        draft.finish(self)?
                    }
                    E::Chain(step) => self.eval(step, env, depth + 1).await?,
                    E::Construct(callee, _) | E::SpreadConstruct(callee, _) => {
                        let callee = self.eval(callee, env, depth + 1).await?;
                        let factory = self.class_factory(&callee);
                        let mut leading: [V; 7] = std::array::from_fn(|_| V::Undefined);
                        let argc = if let E::Construct(_, args) = &e.kind {
                            if factory.is_some() || matches!(&callee, V::Builtin(name) if name == "Array") {
                                self.reserve(args.len().saturating_mul(64))?;
                                let mut values = Vec::with_capacity(args.len());
                                for arg in args { values.push(self.eval(arg, env, depth + 1).await?); }
                                if let Some(f)=factory {return self.call(f,values,depth+1).await.map(Some);}
                                return self.array_construct(values, depth + 1).map(Some);
                            }
                            for (index, arg) in args.iter().enumerate() {
                                let value = self.eval(arg, env, depth + 1).await?;
                                if let Some(slot) = leading.get_mut(index) { *slot = value; }
                            }
                            args.len()
                        } else {
                            let mut draft = SpreadDraft::new(&e.kind).expect("constructor argument draft");
                            while let Some(arg) = e.kind.draft_child(draft.next()) {
                                let value = self.eval(arg, env, depth + 1).await?;
                                draft.accept(self, &e.kind, value, arg.at, depth)?;
                            }
                            let args = draft.finish_arguments();
                            if let Some(f)=factory {return self.call(f,args,depth+1).await.map(Some);}
                            if matches!(&callee, V::Builtin(name) if name == "Array") {
                                return self.array_construct(args, depth + 1).map(Some);
                            }
                            let argc = args.len();
                            for (slot, value) in leading.iter_mut().zip(args) { *slot = value; }
                            argc
                        };
                        if matches!(&callee, V::Builtin(name) if name == "Date") {
                            return self.date_construct(&leading[..argc.min(leading.len())], depth + 1).map(Some);
                        }
                        let [first, second, third, ..] = leading;
                        if matches!(&callee, V::Builtin(name) if name == "Promise") {
                            let (slot, resolvers) = self.prepare_promise_executor(&e.kind, &first, depth + 1)?;
                            let outcome = self.call(first, Vec::from(resolvers), depth + 2).await;
                            scheduler::finish_executor(self, slot, outcome.map(drop))?
                        } else {
                            self.construct(callee, first, second, third, argc, depth + 1).await?
                        }
                    }
                    E::Member(a, k) | E::ChainMember(a, k, _) => {
                        let Some(a) = self.eval_chain_step(a, env, depth + 1).await? else {
                            return Ok(None);
                        };
                        if e.kind.is_optional_step() && matches!(a, V::Null | V::Undefined) {
                            return Ok(None);
                        }
                        let raw = self.eval(k, env, depth + 1).await?;
                        if let Some(sym)=getters::symbol(&raw) {
                            if let Some(h)=self.symbol_holder(&a,sym) {if let Some(f)=self.own_getter(&h,getters::symbol_name(sym))?{return Ok(Some(self.call(f,vec![a],depth+1).await?));}}
                            return Ok(Some(self.iterator_member(&a,callee,sym)?));
                        }
                        let key = self.text(&raw)?;
                        let receiver=self.accessor_base(&a,&key);
                        match self.own_getter(&receiver, &key)? {
                            Some(getter) => self.call(getter, vec![receiver], depth + 1).await?,
                            None => self.class_member(a, key, callee)?,
                        }
                    }
                    E::Call(f, args) | E::ChainCall(f, args, _) => {
                        let Some(f) = self.eval_operand(f, env, depth + 1, true).await? else {
                            return Ok(None);
                        };
                        if e.kind.is_optional_step() && matches!(f, V::Null | V::Undefined) {
                            return Ok(None);
                        }
                        self.reserve(args.len().saturating_mul(64))?;
                        let mut out = Vec::with_capacity(args.len());
                        for e in args {
                            out.push(self.eval(e, env, depth + 1).await?);
                        }
                        self.call(f, out, depth + 1).await?
                    }
                    E::SpreadCall(f, _, _) => {
                        let Some(f) = self.eval_operand(f, env, depth + 1, true).await? else {
                            return Ok(None);
                        };
                        if e.kind.is_optional_step() && matches!(f, V::Null | V::Undefined) {
                            return Ok(None);
                        }
                        let mut draft = SpreadDraft::new(&e.kind).expect("spread call");
                        while let Some(operand) = e.kind.draft_child(draft.next()) {
                            let value = self.eval(operand, env, depth + 1).await?;
                            draft.accept(self, &e.kind, value, operand.at, depth)?;
                        }
                        self.call(f, draft.finish_arguments(), depth + 1).await?
                    }
                    E::Await(e) => {
                        if self.sync_turn { return Err(fault("unsupported", "Synchronous generator calls cannot await", e.at, false)); }
                        let v = self.eval(e, env, depth + 1).await?;
                        let v = scheduler::adopt_thenable(self, v, depth + 1, false)?;
                        self.resolve(v, depth + 1).await?
                    }
                    E::TypeofName(name) => self.unary("typeof", self.lookup_name(env, name, true)?)?,
                    E::Unary(..) | E::Binary(..) => {
                        // Follow the left spine in source evaluation order without
                        // reassociation. Each node still pays its own checkpoint.
                        let mut pending = Vec::new();
                        let mut node = e;
                        loop {
                            let (op, left, right) = match &node.kind {
                                E::Unary(op, a) => (op.as_str(), a.as_ref(), None),
                                E::Binary(op, a, b) => (op.as_str(), a.as_ref(), Some(b.as_ref())),
                                _ => break,
                            };
                            if !pending.is_empty() { self.checkpoint(node.at, depth + 1).await?; }
                            pending.push((op, right));
                            node = left;
                        }
                        let mut v = self.eval(node, env, depth + 1).await?;
                        for (op, right) in pending.into_iter().rev() {
                            let Some(rhs) = right else { v = self.unary(op, v)?; continue; };
                            if (op == "&&" && !v.truthy()) || (op == "||" && v.truthy())
                                || (op == "??" && !matches!(v, V::Undefined | V::Null)) { continue; }
                            let b = self.eval(rhs, env, depth + 1).await?;
                            v = if matches!(op, "&&" | "||" | "??") { b } else { self.binary(op, v, b)? };
                        }
                        v
                    }
                    E::Conditional(t, a, b) => {
                        let t = self.eval(t, env, depth + 1).await?;
                        self.eval(if t.truthy() { a } else { b }, env, depth + 1)
                            .await?
                    }
                    E::Sequence(items) => {
                        let mut value = V::Undefined;
                        for item in items {
                            value = self.eval(item, env, depth + 1).await?;
                        }
                        value
                    }
                    E::Assign(t, op, e) => {
                        let reference = self.reference(t, env, depth + 1).await?;
                        let previous = if op != "=" {
                            Some(self.read_for_write(&reference, depth + 1).await?)
                        } else {
                            None
                        };
                        if let Some(previous) = previous.as_ref().filter(|v| skips_assignment(op, v)) {
                            previous.clone()
                        } else {
                            let value = self.eval(e, env, depth + 1).await?;
                            let value = if let Some(previous) = previous {
                                self.assignment_value(op, previous, value)?
                            } else {
                                value
                            };
                            self.write_result(reference, value.clone(), depth + 1).await?;
                            value
                        }
                    }
                    E::Delete(base, key) => {
                        let base = self.eval(base, env, depth + 1).await?;
                        let key = self.eval(key, env, depth + 1).await?;
                        self.delete_member(e.at, depth, base, key)?
                    }
                    E::DestructureAssign(pattern, rhs) => {
                        let rhs = self.eval(rhs, env, depth + 1).await?;
                        self.reserve(literal_spread::owned_clone_bytes(&rhs))?;
                        let mut input = rhs.clone();
                        let mut walk = binding::Walk::new(pattern, depth + 1);
                        while let Some((expr, depth)) = walk.advance_with_mode(self, env, input, PatternMode::Assign, e.at)? {
                            input = self.eval(expr, env, depth).await?;
                        }
                        rhs
                    }
                    E::Update(t, increment, prefix) => {
                        let reference = self.reference(t, env, depth + 1).await?;
                        let old = self.read_for_write(&reference, depth + 1).await?;
                        let (write, result) = self.update_values(old, *increment, *prefix)?;
                        self.write_result(reference, write, depth + 1).await?;
                        result
                    }
                    E::Function(f) => {
                        let env = if classes::method(f) { self.receiver_env(env, V::Undefined)? } else { env };
                        self.reserve(64)?;
                        let mut state = self.state.lock().unwrap();
                        let id = state.function_ids;
                        state.function_ids += 1;
                        V::Function(f.clone(), env, id)
                    }
                }))
            }
            .await;
            result.map_err(|mut f| {
                if f.at.is_none() {
                    f.at = Some(e.at);
                }
                f
            })
        }
        .boxed()
    }
    fn reference<'a>(
        &'a self,
        t: &'a Expr,
        env: usize,
        depth: usize,
    ) -> BoxFuture<'a, R<Reference>> {
        async move {
            self.checkpoint(t.at,depth).await?;
            match &t.kind {
                E::Name(name) => { self.reserve(name.len().saturating_add(64))?; Ok(Reference::Binding(env,name.clone())) },
                E::Member(base,key) => {
                    let container = self.eval(base,env,depth+1).await?;
                    let key = self.eval(key,env,depth+1).await?;
                    self.member_reference(t.at, container, key)
                },
                _ => Err(fault("unsupported","Invalid assignment target",t.at,false)),
            }
        }.boxed()
    }
    fn member_reference(&self, at: usize, base: V, key: V) -> R<Reference> {
        self.member_mutation_reference(at, base, key, true)
    }
    fn member_mutation_reference(&self, at: usize, base: V, key: V, assignment: bool) -> R<Reference> {
        if let Some(sym) = getters::symbol(&key) {
            let (V::Object(id) | V::GetterRecord(id)) = base else { return Err(fault("security","Symbol mutation requires a script record",at,false)); };
            return Ok(Reference::Symbol(id,sym));
        }
        let key = self.text(&key)?;
        if blocked(&key) {
            return Err(fault("security", "Prototype mutation forbidden", at, false));
        }
        match base {
            V::Object(id) | V::GetterRecord(id) => Ok(Reference::Object(id, key)),
            ref f @ V::Function(..) if self.static_store(f).is_some() => Ok(Reference::Object(self.static_store(f).unwrap(),key)),
            V::Array(id) if assignment && key == "length" => Ok(Reference::ArrayLength(id)),
            V::Array(id) => {
                let index = key.parse::<usize>().map_err(|_| fault("unsupported", "Array updates require integer indices", at, false))?;
                if index.to_string() != key { return Err(fault("unsupported", "Array updates require canonical indices", at, false)); }
                if index >= u32::MAX as usize { return Err(fault("unsupported", "Array assignment requires an index below 4294967295", at, false)); }
                Ok(Reference::Array(id, index))
            }
            V::Url(id) if assignment && crate::members::url_setter(&key) => {
                self.reserve(key.len() + std::mem::size_of::<Reference>())?;
                Ok(Reference::UrlProperty(id, key))
            }
            V::RegExp(id) if assignment && key == "lastIndex" => Ok(Reference::RegExpIndex(id)),
            V::ArrayBuffer(_) if assignment && key == "byteLength" => Err(fault("type", "ArrayBuffer.byteLength is read-only", at, false)),
            V::ByteCodec(id) if assignment && self.state.lock().unwrap().byte_codecs.elements(id).is_some() => {
                if matches!(key.as_str(), "length" | "byteLength" | "byteOffset" | "buffer") {
                    return Err(fault("type", "Uint8Array property is read-only", at, false));
                }
                if !crate::members::byte_index(&key) {
                    return Err(fault("security", "Cannot assign named Uint8Array properties", at, false));
                }
                Ok(Reference::ByteIndex(id, key.parse::<u32>().ok().filter(|i| *i != u32::MAX)))
            }
            V::Url(_) if assignment && matches!(key.as_str(), "origin" | "searchParams") => {
                Err(fault("type", "URL property is read-only", at, false))
            }
            _ => Err(fault("security", "Cannot mutate capabilities, globals or non-data values", at, false)),
        }
    }
    fn delete_member(&self, at: usize, depth: usize, base: V, key: V) -> R<V> {
        if getters::symbol(&key).is_some() { return Err(fault("unsupported","Symbol deletion is not supported",at,false)); }
        if let V::Array(id) = base {
            let key = self.text(&key)?;
            if blocked(&key) { return Err(fault("security", "Prototype mutation forbidden", at, false)); }
            let i = crate::members::canonical_index(&key)
                .ok_or_else(|| fault("unsupported", "Array deletion requires a canonical index", at, false))?;
            self.step(at, depth)?;
            self.delete_index(id, i)?;
            return Ok(V::Bool(true));
        }
        let Reference::Object(id, key) = self.member_mutation_reference(at, base, key, false)? else {
            unreachable!("only object references support deletion");
        };
        self.step(at, depth)?;
        let mut state = self.state.lock().unwrap();
        if state.caught_errors.contains(&id) {
            return Err(fault("unsupported", "Cannot delete properties from a caught diagnostic", at, false));
        }
        // Removing an edge cannot create a cycle or increase depth. Key conversion
        // was already charged, and the cumulative allocation budget is not refunded.
        state.delete_property(id, &key)?;
        Ok(V::Bool(true))
    }
    fn read_reference(&self, reference: &Reference) -> R<V> {
        self.step(usize::MAX, 0)?;
        match reference {
            Reference::Symbol(id, sym) => self.iterator_member(&self.record_value(*id),false,*sym),
            Reference::Binding(env, name) => self.get(*env, name),
            Reference::ArrayLength(id) => Ok(V::Num(self.state.lock().unwrap().arrays[*id].len() as f64)),
            Reference::Array(id, index) => {
                Ok(self.state.lock().unwrap().arrays[*id].get(*index).cloned().unwrap_or(V::Undefined))
            }
            Reference::Object(id, key) if self.is_accessor(*id, key) => Err(getters::unsupported()),
            Reference::Object(id, key) => self.class_lookup(*id,key),
            Reference::UrlProperty(id, key) => self.url_member(*id, key.clone()),
            Reference::RegExpIndex(id) => self.regexp_property(*id, "lastIndex"),
            Reference::ByteIndex(id, index) => Ok(index.and_then(|i| self.state.lock().unwrap().byte_codecs.element(*id,i as usize)).map_or(V::Undefined,V::Num)),
        }
    }
    fn put_reference(&self, reference: Reference, value: V) -> R<()> {
        match reference {
            Reference::Symbol(..) => Err(fault("unsupported","Symbol data writes are unsupported",0,false)),
            Reference::Binding(env, name) => self.set(env, &name, value),
            Reference::ArrayLength(id) => self.set_array_length(id, &value),
            Reference::Array(id, index) => {
                self.mutate(Mutation::Array(id, index, value)).map(|_| ())
            }
            Reference::Object(id, ref key) if self.is_accessor(id, key) => Err(getters::unsupported()),
            Reference::Object(id, key) => {
                self.mutate(Mutation::Object(id, key, value)).map(|_| ())
            }
            Reference::UrlProperty(id, key) => self.url_set(id, &key, &value),
            Reference::RegExpIndex(id) => self.regexp_set_last_index(id, &value),
            Reference::ByteIndex(id, index) => self.write_byte(id, index, &value),
        }
    }
    fn update_values(&self, value: V, increment: bool, prefix: bool) -> R<(V,V)> {
        if let V::BigInt(big) = &value {
            let new = self.bigint_adjust(big, increment)?;
            return Ok((new.clone(), if prefix { new } else { value }));
        }
        let old = value.number()?;
        let new = old + if increment { 1.0 } else { -1.0 };
        Ok((V::Num(new), V::Num(if prefix { new } else { old })))
    }
    fn unary(&self, op: &str, v: V) -> R<V> {
        if op == "#spread-array" {
            return match v {
                V::Array(_) => Ok(V::Bool(true)),
                V::Str(_) | V::Collection(_) | V::CollectionIterator(_) | V::ByteCodec(_) | V::SearchParams(_) => Ok(V::Bool(false)),
                V::Generator(id) if !generator::is_async(self, id)? => Ok(V::Bool(false)),
                _ if self.script_factory(&v, false).is_some() => Ok(V::Bool(false)),
                _ => self.function_type_error("Spread requires a synchronous iterable."),
            };
        }
        if op == "#arguments-values" {
            let V::Object(id)=v else{return Err(fault("type","Invalid arguments iterator receiver",0,false))};
            let mut s=self.state.lock().unwrap();
            if !s.iterator_methods.get(&id).is_some_and(|slot|slot.at==lower::ARGUMENTS_FACTORY){return Err(fault("type","Expected an arguments object",0,false));}
            let len=s.objects[id].get("length").map(V::number).transpose()?.unwrap_or(0.) as usize;
            self.charge_steps(&mut s,0,0,len as u64)?;self.admit(&mut s,len.saturating_mul(128))?;
            let mut out=Vec::with_capacity(len);for i in 0..len{let k=i.to_string();if let Some(v)=s.objects[id].get(&k){let bytes=literal_spread::owned_clone_bytes(v);self.admit(&mut s,bytes)?;}out.push(s.objects[id].get(&k).cloned().unwrap_or(V::Undefined));}
            drop(s);return self.array(out);
        }
        if op == "#spread-keys" {
            let (V::Object(id) | V::GetterRecord(id)) = v else { return Err(fault("type", "Spread requires a script record", 0, false)); };
            let mut keys:Vec<_>=self.literal_keys(id)?.into_iter().map(|k|V::Str(Arc::new(k))).collect();
            // 0.1.3 reflects all four symbols but copies only the iterator pair.
            {let s=self.state.lock().unwrap();if let Some(h)=s.symbol_records.get(&id){keys.extend(s.ordered_symbols(*h).into_iter().filter(|k|matches!(k,V::IteratorSymbol|V::AsyncIteratorSymbol)));}}
            return self.array(keys);
        }
        if op == "#script-call-target" { return if matches!(v, V::Function(..)) { Ok(v) } else { Err(fault("type", "Expected a script function", 0, false)) }; }
        // Argument/expansion slots have already run. Only inspect the saved
        // value here; the checks must never perform a lookup or dispatch.
        if let Some(label) = op.strip_prefix("#park-call:") {
            return if matches!(v,V::Function(..)|V::Builtin(_)|V::Method(..)|V::Resolver{..}|V::Tool(_)) {Ok(v)}
                else {self.function_type_error(&format!("{label} is not a function."))};
        }
        if let Some(label) = op.strip_prefix("#park-class:") {
            return match self.class_factory(&v) {Some(factory)=>Ok(factory), None=>self.function_type_error(&format!("{label} is not a constructor."))};
        }
        if let Some(label) = op.strip_prefix("#park-constructor:") {
            // Construct dispatch still has to recognize this native or class.
            return if matches!(&v, V::Builtin(_)) || self.class_factory(&v).is_some() { Ok(v) }
                else { self.function_type_error(&format!("{label} is not a constructor.")) };
        }
        if op == "#argument-count" {
            let count = (self.builtin_number(&v, 0)? as usize).min(10_000_000);
            self.reserve(count.saturating_mul(std::mem::size_of::<V>()))?;
            return Ok(V::Num(count as f64));
        }
        if op=="#hide-accessors" {return self.hide_accessors(v);}
        if op == "#accessor-key" && getters::symbol(&v).is_some() { return Ok(v); }
        if matches!(op,"#class-key" | "#accessor-key") {let key=self.text(&v)?;if blocked(&key){return Err(fault("security","Prototype keys are forbidden",usize::MAX,false));}return self.string(key);}
        if op=="#super-once" {return if matches!(v,V::Undefined){Ok(v)}else{Err(fault("type","super() already initialized this receiver",usize::MAX,false))};}
        if op=="#class-target" {return self.class_factory(&v).ok_or_else(||fault("type","Expected script class",usize::MAX,false));}
        if let V::BigInt(big) = &v {
            if matches!(op, "+" | "-" | "~") {
                return self.bigint_unary(op, big);
            }
        }
        Ok(match op {
            "#object-result" | "#derived-result" => {
                let primitive = realm_surface::symbol_name(&v).is_some() || matches!(v, V::Undefined | V::Null | V::Num(_) | V::BigInt(_) | V::Str(_) | V::Str16(_) | V::Bool(_));
                if op == "#derived-result" && primitive && !matches!(v,V::Undefined) { return Err(fault("type","Derived constructor must return an object or undefined",usize::MAX,false)); }
                V::Bool(!primitive)
            }
            "!" => V::Bool(!v.truthy()),
            "+" => V::Num(v.number()?),
            "-" => V::Num(-v.number()?),
            "~" => V::Num(f64::from((!v.bitword()?) as i32)),
            "void" => V::Undefined,
            "typeof" => self.string(match v {
                V::IteratorSymbol | V::AsyncIteratorSymbol | V::ToPrimitiveSymbol | V::ToStringTagSymbol => "symbol",
                V::Undefined => "undefined",
                V::Bool(_) => "boolean",
                V::Num(_) => "number",
                V::BigInt(_) => "bigint",
                V::Str(_) | V::Str16(_) => "string",
                V::Function(..) | V::Builtin(_) | V::Tool(_) | V::Resolver { .. } => "function",
                _ => "object",
            }.into())?,
            _ => unreachable!(),
        })
    }

    fn assignment_value(&self, op: &str, previous: V, value: V) -> R<V> {
        if matches!(op, "&&=" | "||=" | "??=") {
            Ok(value)
        } else {
            self.binary(&op[..op.len() - 1], previous, value)
        }
    }

    fn binary(&self, op: &str, a: V, b: V) -> R<V> {
        if op == "#spread-enumerable" {
            let (V::Object(id) | V::GetterRecord(id)) = a else { return Err(fault("type", "Spread requires a script record", 0, false)); };
            if let Some(sym)=getters::symbol(&b){let s=self.state.lock().unwrap();return Ok(V::Bool(s.symbol_records.get(&id).is_some_and(|h|s.objects[*h].contains_key(getters::symbol_name(sym)) && s.enumerable(*h,getters::symbol_name(sym)))));}
            let key = self.text(&b)?;
            let s = self.state.lock().unwrap();
            return Ok(V::Bool(!blocked(&key) && s.objects[id].contains_key(&key) && s.enumerable(id,&key)));
        }
        self.step(0, 0)?;
        if op == "instanceof" {
            if let V::Builtin(n) = &b {
                if matches!(n.as_str(), "Map" | "Set" | "WeakMap" | "WeakSet") {
                    return Ok(V::Bool(matches!(a, V::Collection(id) if self.state.lock().unwrap().collections.instance_of(id, n))));
                }
                if crate::members::error_constructor(n) { return Ok(V::Bool(matches!(a, V::ScriptError(id) if n == "Error" || self.state.lock().unwrap().script_errors[id].name == *n))); }
            }
        }
        if matches!(op,"instanceof" | "#extends" | "#bind-method") || op.starts_with("#super-method:") || op.starts_with("#lookup:") { return self.class_operator(op,a,b); }
        if op == "+" && (matches!(a, V::Str16(_)) || matches!(b, V::Str16(_))) {
            let as_string = |v: V| if v.units().is_some() { Ok(v) } else { self.string(self.text(&v)?) };
            let (a, b) = (as_string(a)?, as_string(b)?);
            let len = a.unit_len() + b.unit_len();
            return self.unit_string(a.units().unwrap().chain(b.units().unwrap()), len);
        }
        if (matches!(a, V::BigInt(_)) || matches!(b, V::BigInt(_)))
            && !matches!(op, "===" | "!==" | "in")
            && !(op == "+" && (matches!(a, V::Str(_)) || matches!(b, V::Str(_))))
        {
            return self.bigint_binary(op, &a, &b);
        }
        Ok(match op {
            "+" if matches!(a, V::Str(_)) || matches!(b, V::Str(_)) => {
                let a = self.text(&a)?;
                let b = self.text(&b)?;
                self.reserve(a.len().saturating_add(b.len()))?;
                self.string(a + &b)?
            }
            "+" => V::Num(a.number()? + b.number()?),
            "-" => V::Num(a.number()? - b.number()?),
            "*" => V::Num(a.number()? * b.number()?),
            "/" => V::Num(a.number()? / b.number()?),
            "%" => V::Num(a.number()? % b.number()?),
            "**" => V::Num(number_format::pow(a.number()?, b.number()?)),
            "&" | "|" | "^" | "<<" | ">>" | ">>>" => {
                let a = a.bitword()?;
                let b = b.bitword()?;
                let shift = b & 31;
                let value = match op {
                    "&" => (a & b) as i32,
                    "|" => (a | b) as i32,
                    "^" => (a ^ b) as i32,
                    "<<" => (a << shift) as i32,
                    ">>" => (a as i32) >> shift,
                    ">>>" => return Ok(V::Num(f64::from(a >> shift))),
                    _ => unreachable!(),
                };
                V::Num(f64::from(value))
            }
            "==" | "!=" => V::Bool(self.loose_equal(&a, &b)? == (op == "==")),
            "===" => V::Bool(equal(&a, &b)),
            "!==" => V::Bool(!equal(&a, &b)),
            "in" => V::Bool(self.has_own(b, &a, None)?),
            "<" | "<=" | ">" | ">=" => {
                let cmp = if let (Some(a), Some(b)) = (a.units(), b.units()) {
                    Some(a.cmp(b))
                } else {
                    a.number()?.partial_cmp(&b.number()?)
                };
                V::Bool(match op {
                    "<" => cmp == Some(std::cmp::Ordering::Less),
                    ">" => cmp == Some(std::cmp::Ordering::Greater),
                    "<=" => matches!(
                        cmp,
                        Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
                    ),
                    _ => matches!(
                        cmp,
                        Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
                    ),
                })
            }
            _ => {
                return Err(fault(
                    "unsupported",
                    format!("Unsupported operator {op}"),
                    usize::MAX,
                    false,
                ))
            }
        })
    }
    fn list<'a>(
        &'a self,
        body: &'a [Stmt],
        env: usize,
        depth: usize,
    ) -> BoxFuture<'a, R<Flow>> {
        async move {
            self.step(0, depth)?;
            let mut last = V::Undefined;
            for s in body {
                match self.stmt(s, env, depth + 1).await? {
                    Flow::Next(v) => last = v,
                    f => return Ok(f),
                }
            }
            Ok(Flow::Next(last))
        }
        .boxed()
    }
    async fn apply_pattern(&self, pattern: &Pattern, env: usize, mut value: V, mode: PatternMode, at: usize, depth: usize) -> R<()> {
        let mut walk = binding::Walk::new(pattern, depth);
        while let Some((expr, depth)) = walk.advance_with_mode(self, env, value, mode, at)? {
            value = self.eval(expr, env, depth).await?;
        }
        Ok(())
    }

    fn stmt<'a>(
        &'a self,
        s: &'a Stmt,
        env: usize,
        depth: usize,
    ) -> BoxFuture<'a, R<Flow>> {
        async move {
            self.checkpoint(s.at, depth).await?;
            Ok(match &s.kind {
                S::Empty => Flow::Next(V::Undefined),
                S::Yield(_) | S::YieldStar(_) | S::YieldBind(..) | S::YieldStarBind(..) => return Err(fault("syntax", "Yield outside a generator turn", s.at, true)),
                S::Expr(e) => Flow::Next(self.eval(e, env, depth + 1).await?),
                S::Bind(_) | S::Destructure(..) => {
                    for (target, constant, e) in s.kind.declarations() {
                        let v = if let Some(e) = e {
                            self.eval(e, env, depth + 1).await?
                        } else {
                            V::Undefined
                        };
                        match target {
                            BindingTarget::Name(name) => self.bind(env, name, v, constant)?,
                            BindingTarget::Pattern(pattern) => {
                                self.apply_pattern(pattern, env, v, PatternMode::Declare(constant), s.at, depth + 1).await?;
                            }
                        }
                    }
                    Flow::Next(V::Undefined)
                }
                S::Block(body) => self.list(body, self.env(env)?, depth + 1).await?,
                S::Label(body) => self.stmt(body, env, depth + 1).await?.at_label(s.at),
                S::If(t, a, b) => {
                    if self.eval(t, env, depth + 1).await?.truthy() {
                        self.stmt(a, env, depth + 1).await?
                    } else if let Some(b) = b {
                        self.stmt(b, env, depth + 1).await?
                    } else {
                        Flow::Next(V::Undefined)
                    }
                }
                S::While(test, body) => {
                    loop {
                        self.step(s.at, depth)?;
                        if !self.eval(test, env, depth + 1).await?.truthy() {
                            break;
                        }
                        match self.stmt(body, env, depth + 1).await?.at_loop(s.at) {
                            Flow::Break => break,
                            Flow::Next(_) | Flow::Continue => {}
                            flow => return Ok(flow),
                        }
                    }
                    Flow::Next(V::Undefined)
                }
                S::DoWhile(test, body) => {
                    self.step(s.at, depth)?;
                    loop {
                        match self.stmt(body, env, depth + 1).await?.at_loop(s.at) {
                            Flow::Break => break,
                            Flow::Next(_) | Flow::Continue => {}
                            flow => return Ok(flow),
                        }
                        self.step(s.at, depth)?;
                        if !self.eval(test, env, depth + 1).await?.truthy() {
                            break;
                        }
                    }
                    Flow::Next(V::Undefined)
                }
                S::Switch(discriminant, cases) => {
                    let discriminant = self.eval(discriminant, env, depth + 1).await?;
                    let scope = self.env(env)?;
                    let mut start = None;
                    let mut default = None;
                    for (index, case) in cases.iter().enumerate() {
                        self.step(case.at, depth + 1)?;
                        if let Some(test) = &case.test {
                            if equal(&discriminant, &self.eval(test, scope, depth + 2).await?) {
                                start = Some(index);
                                break;
                            }
                        } else {
                            default = Some(index);
                        }
                    }
                    if let Some(start) = start.or(default) {
                        for case in &cases[start..] {
                            match self.list(&case.body, scope, depth + 1).await? {
                                Flow::Break => break,
                                Flow::Next(_) => {}
                                flow => return Ok(flow),
                            }
                        }
                    }
                    Flow::Next(V::Undefined)
                }
                S::For(init, test, update, body) => {
                    let initial = self.env(env)?;
                    if let Some(init) = init {
                        self.stmt(init, initial, depth + 1).await?;
                    }
                    let bindings = mutable_declarations(init.as_deref());
                    let mut env = if let Some(bindings) = bindings {
                        self.iteration_env(initial, initial, bindings, depth + 1)?
                    } else {
                        initial
                    };
                    loop {
                        self.step(s.at, depth)?;
                        if let Some(test) = test {
                            if !self.eval(test, env, depth + 1).await?.truthy() {
                                break;
                            }
                        }
                        match self.stmt(body, env, depth + 1).await?.at_loop(s.at) {
                            Flow::Break => break,
                            Flow::Next(_) | Flow::Continue => {}
                            flow => return Ok(flow),
                        }
                        // The update runs in the NEXT environment, so closures from
                        // this body retain the pre-update binding (also on continue).
                        if let Some(bindings) = bindings {
                            env = self.iteration_env(initial, env, bindings, depth + 1)?;
                        }
                        if let Some(update) = update {
                            self.eval(update, env, depth + 1).await?;
                        }
                    }
                    Flow::Next(V::Undefined)
                }
                S::GeneratorForAwait(..) | S::GeneratorForOf(..) | S::GeneratorForPattern(..) | S::GeneratorForInit(..) => return Err(fault("checkpoint", "Generator loop outside producer", s.at, true)),
                S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..) | S::ForIn(..) => {
                    if self.sync_turn && matches!(s.kind, S::ForAwaitOf(..)) { return Err(fault("unsupported", "Synchronous generator calls cannot use for await", s.at, false)); }
                    let (target, mode, right, body) = s.kind.item_loop().unwrap();
                    let value = self.eval(right, env, depth + 1).await?;
                    let mut script = self.iterator_open(s, &value);
                    let mut collection = match value {
                        V::Collection(id) if !matches!(s.kind, S::ForIn(..)) => Some((id, 0)),
                        _ => None,
                    };
                    let collection_iterator = match value {
                        V::CollectionIterator(id) if !matches!(s.kind, S::ForIn(..)) => Some(id),
                        V::ByteCodec(id) if !matches!(s.kind, S::ForIn(..)) =>
                            Some(self.byte_cursor(id, collection::Projection::Values, depth + 1)?),
                        V::SearchParams(id) if !matches!(s.kind, S::ForIn(..)) =>
                            Some(self.params_iterator(id, collection::Projection::Entries, depth + 1)?),
                        _ => None,
                    };
                    let (generator, mut items) = match value {
                        V::Generator(id) if !matches!(s.kind, S::ForIn(..)) => {
                            let asynchronous = generator::check_consumer(self, id, matches!(s.kind, S::ForAwaitOf(..)), s.at)?;
                            (Some((id, asynchronous)), Vec::new().into_iter())
                        }
                        _ if script.is_some() || collection.is_some() || collection_iterator.is_some() => (None, Vec::new().into_iter()),
                        other => (None, self.item_snapshot(&s.kind, other, s.at, depth)?.into_iter()),
                    };
                    let mut close_generator = false;
                    let result: R<Flow> = async {
                        loop {
                            close_generator = false;
                            let item = if let Some((protocol,phase)) = script.take() {
                                let Some(script_iterator::Phase::Body(r,f,item)) = self.iterator_turn(protocol,phase,depth+1).await? else { break; };
                                script = Some((protocol,script_iterator::Phase::Next(r,f)));
                                close_generator = true;
                                item
                            } else if let Some((id, asynchronous)) = generator {
                                let (value, done) = generator::advance(self, id, depth + 1, asynchronous).await?;
                                if done { break; }
                                close_generator = true;
                                value
                            } else if let Some((id, index)) = &mut collection {
                                let Some(value) = self.collection_next(*id, index, depth + 1)? else { break; };
                                value
                            } else if let Some(id) = collection_iterator {
                                let Some(value) = self.collection_iterator_advance(id, depth + 1)? else { break; };
                                value
                            } else if let Some(value) = items.next() {
                                value
                            } else {
                                break;
                            };
                            self.step(s.at, depth)?;
                            let value = if script.is_none() && matches!(s.kind, S::ForAwaitOf(..)) {
                                let item = scheduler::adopt_thenable(self, item, depth + 1, false)?;
                                self.resolve(item, depth + 1).await?
                            } else {
                                item
                            };
                            let scope = match mode {
                                PatternMode::Declare(_) => self.env(env)?,
                                PatternMode::Assign => env,
                            };
                            match (target, mode) {
                                (BindingTarget::Name(name), PatternMode::Declare(constant)) => self.bind(scope, name, value, constant)?,
                                (BindingTarget::Pattern(pattern), _) => {
                                    self.apply_pattern(pattern, scope, value, mode, s.at, depth + 1).await?;
                                }
                                _ => unreachable!(),
                            }
                            match self.stmt(body, scope, depth + 1).await?.at_loop(s.at) {
                                Flow::Break => break,
                                Flow::Next(_) | Flow::Continue => {}
                                flow => return Ok(flow),
                            }
                        }
                        Ok(Flow::Next(V::Undefined))
                    }.await;
                    if let Some((protocol,script_iterator::Phase::Next(r,_))) = script.filter(|_| close_generator && !matches!(&result,Err(e) if e.fatal)) {
                        let closed = self.iterator_turn(protocol,script_iterator::Phase::ReturnMethod(r),depth+1).await;
                        generator::complete_loop_close(result,closed.map(|_| ()))?
                    } else if let Some((id, _)) = generator.filter(|_| close_generator) {
                        generator::close_loop(self, id, depth + 1, result).await?
                    } else {
                        result?
                    }
                }
                S::Return(e) => Flow::Return(if let Some(e) = e {
                    self.eval(e, env, depth + 1).await?
                } else {
                    V::Undefined
                }),
                S::Break => Flow::Break,
                S::Continue => Flow::Continue,
                S::BreakTo(target) => Flow::BreakTo(*target),
                S::ContinueTo(target) => Flow::ContinueTo(*target),
                S::Throw(e) => {
                    let v = self.eval(e, env, depth + 1).await?;
                    return Err(self.thrown(v, s.at)?);
                }
                S::Try(body, ..) | S::TryFinally(body, ..) | S::TryPattern(body, ..) => {
                    let prior = match (self.list(body, self.env(env)?, depth + 1).await, s.kind.catch_handler()) {
                        (Err(error), Some((target, handler))) if !error.fatal => {
                            // Binding and handler share a scope. A binding fault becomes the
                            // catch completion, so it can unwind through finally below.
                            async {
                                let (child, pattern) = self.catch_env(env, target, error)?;
                                if let Some((pattern, value)) = pattern {
                                    self.apply_pattern(pattern, child, value, PatternMode::Declare(true), s.at, depth + 1).await?;
                                }
                                self.list(handler, child, depth + 1).await
                            }.await
                        }
                        (prior, _) => prior,
                    };
                    let Some(cleanup) = s.kind.finally_body() else { return prior; };
                    if matches!(&prior, Err(error) if error.fatal) {
                        return prior;
                    }
                    let cleaned = self.list(cleanup, self.env(env)?, depth + 1).await;
                    complete_finally(prior, cleaned)?
                }
            })
        }
        .boxed()
    }
    fn thrown(&self, value: V, at: usize) -> R<Fault> {
        self.explicit_fault("throw", value, at)
    }

    fn explicit_fault(&self, kind: &'static str, value: V, at: usize) -> R<Fault> {
        let explicit_value = match value {
            V::Undefined => ThrownValue::Undefined,
            V::Null => ThrownValue::Null,
            V::Bool(value) => ThrownValue::Bool(value),
            V::Num(value) => ThrownValue::Num(value),
            V::BigInt(ref value) => ThrownValue::BigInt(value.clone()),
            V::Str(_) => ThrownValue::String,
            V::Array(id) => ThrownValue::Array(id),
            V::Object(id) => ThrownValue::Object(id),
            V::ScriptError(id) => ThrownValue::ScriptError(id),
            _ if kind == "throw" => return Ok(fault(
                "type", "throw requires a primitive, array or object", at, false,
            )),
            _ => {
                self.reserve(64)?;
                return Err(fault("type", "Expected primitive string conversion", at, false));
            }
        };
        let message = match explicit_value {
            // Never inspect array entries or invoke conversion hooks. Keep the
            // existing guarded kind/message conversion for rejected diagnostics.
            ThrownValue::Array(_) => { self.reserve(64)?; "[object Array]".into() }
            ThrownValue::Object(_) if kind == "throw" => { self.reserve(64)?; "[object Object]".into() }
            _ => self.text(&value)?,
        };
        self.reserve(explicit_value.payload_bytes())?;
        let mut error = fault(kind, message, at, false);
        error.explicit_value = Some(explicit_value);
        Ok(error)
    }

    fn caught_error(&self, error: Fault) -> R<V> {
        if error.fatal {
            return Err(error);
        }
        if self.raw_reasons {
            if let Some(value) = error.explicit_value {
                return Ok(value.materialize(&V::Str(error.message)));
            }
        }
        if let Some(ThrownValue::ScriptError(id)) = error.explicit_value { return Ok(V::ScriptError(id)); }
        let mut obj = self.caught_fields(&error.kind, &error.message, error.at, error.explicit_value)?;
        if let Some(details) = error.any_rejection {
            self.reserve(64 * details.errors.len())?;
            let mut errors = Vec::with_capacity(details.errors.len());
            for (index, reason) in &details.errors {
                let mut entry = self.caught_fields(&reason.kind, &reason.message, reason.at, reason.explicit_value.clone())?;
                entry.insert("index".into(), V::Num(*index as f64));
                entry.insert("truncated".into(), V::Bool(reason.truncated));
                errors.push(self.caught_diagnostic(entry)?);
            }
            obj.insert("errorCount".into(), V::Num(details.count as f64));
            obj.insert("errorsOmitted".into(), V::Num((details.count - errors.len()) as f64));
            obj.insert("errors".into(), self.array(errors)?);
        }
        self.caught_diagnostic(obj)
    }

    fn caught_fields(&self, kind: &str, message: &Arc<String>, at: Option<usize>, value: Option<ThrownValue>) -> R<BTreeMap<String, V>> {
        self.reserve(message.len().saturating_add(32))?;
        // Saved offsets must not slice the source inside a UTF-8 character.
        let (line, column) = at.map(|at| at.min(self.source.len()))
            .filter(|at| self.source.is_char_boundary(*at))
            .map_or((None, None), |at| {
                let origin = lower::diagnostic(&self.source, at, "", String::new());
                (origin.line, origin.column)
            });
        let message = V::Str(message.clone());
        let mut obj = BTreeMap::from([
            ("line".into(), line.map_or(V::Null, |n| V::Num(n as f64))),
            ("column".into(), column.map_or(V::Null, |n| V::Num(n as f64))),
            ("kind".into(), self.string(kind.into())?),
        ]);
        if let Some(value) = value {
            obj.insert("value".into(), value.materialize(&message));
        }
        obj.insert("message".into(), message);
        Ok(obj)
    }

    fn caught_diagnostic(&self, obj: BTreeMap<String, V>) -> R<V> {
        let V::Object(id) = self.object(obj)? else { unreachable!() };
        self.reserve(128)?;
        self.state.lock().unwrap().caught_errors.insert(id);
        Ok(V::Object(id))
    }

    fn settled_record(&self, result: R<V>) -> R<V> {
        let (status, key, value, payload) = match result {
            Ok(value) => ("fulfilled", "value", value, None),
            Err(error) if !error.fatal => {
                self.reserve(error.message.len().saturating_add(32))?;
                let message = V::Str(error.message);
                let payload = error.explicit_value.map(|value| value.materialize(&message));
                if self.raw_reasons {
                    ("rejected", "reason", payload.unwrap_or(message), None)
                } else {
                    ("rejected", "reason", message, payload)
                }
            }
            Err(error) => return Err(error),
        };
        let mut obj = BTreeMap::from([
            ("status".into(), self.string(status.into())?),
            (key.into(), value),
        ]);
        if let Some(payload) = payload {
            obj.insert("value".into(), payload);
        }
        self.object(obj)
    }

    fn catch_env<'a>(
        &self, env: usize, target: Option<BindingTarget<'a>>, error: Fault,
    ) -> R<(usize, Option<(&'a Pattern, V)>)> {
        let child = self.env(env)?;
        let Some(target) = target else { return Ok((child, None)); };
        let value = self.caught_error(error)?;
        match target {
            BindingTarget::Name(name) => {
                self.bind(child, name, value, true)?;
                Ok((child, None))
            }
            BindingTarget::Pattern(pattern) => Ok((child, Some((pattern, value)))),
        }
    }

    fn function<'a>(
        &'a self,
        f: Arc<Function>,
        captured: usize,
        args: Vec<V>,
        depth: usize,
    ) -> BoxFuture<'a, R<V>> {
        async move {
            if f.generator {
                return generator::start(self, f, captured, args, depth);
            }
            let args = self.bound_args(captured, args)?;
            let env = self.function_env(&f, captured, &args, depth)?;
            if let Some(parameters) = &f.parameter_patterns {
                let mut args = binding::parameter_args(parameters, args);
                for pattern in &parameters.items {
                    let value = args.pop_front().unwrap_or(V::Undefined);
                    self.apply_pattern(pattern, env, value, PatternMode::Declare(false), usize::MAX, depth).await?;
                }
                if let Some(name) = &parameters.rest {
                    binding::bind_parameter_rest(self, env, name, args, depth)?;
                }
            }
            match self.list(&f.body, env, depth + 1).await? {
                Flow::Return(v) => Ok(v),
                Flow::Next(_) => Ok(V::Undefined),
                _ => Err(fault(
                    "syntax",
                    "break/continue outside loop",
                    usize::MAX,
                    false,
                )),
            }
        }
        .boxed()
    }

    fn function_env(&self, function: &Function, captured: usize, args: &[V], depth: usize) -> R<usize> {
        self.step(0, depth)?;
        let captured = if function.arguments {
            // Accessor dispatch supplies the receiver as a private first parameter.
            let actual = if function.params.first().is_some_and(|p| p == "this") { args.get(1..).unwrap_or_default() } else { args };
            let bytes = actual.iter().fold(262usize, |n,v| n.saturating_add(160).saturating_add(literal_spread::owned_clone_bytes(v)));
            self.reserve(bytes)?;
            let mut fields: BTreeMap<_,_> = actual.iter().enumerate().map(|(i,v)| (i.to_string(),v.clone())).collect();
            fields.insert("length".into(), V::Num(actual.len() as f64));
            let obj = self.object(fields)?;
            let V::Object(id) = obj else { unreachable!() };
            self.reserve(128)?;
            {let mut s=self.state.lock().unwrap();let n=s.function_ids;s.function_ids+=1;s.hide_accessor(id,"length".into());s.iterator_methods.insert(id,literal_spread::ScriptSlot{at:lower::ARGUMENTS_FACTORY,env:0,id:n});}
            let home = self.env(captured)?;
            self.bind(home,"arguments",obj,false)?;
            home
        } else { captured };
        let env = self.env(captured)?;
        for (index, name) in function.params.iter().enumerate() {
            self.bind(env, name, args.get(index).cloned().unwrap_or(V::Undefined), false)?;
        }
        Ok(env)
    }
    fn call(&self, f: V, args: Vec<V>, depth: usize) -> BoxFuture<'_, R<V>> {
        self.call_impl(f, args, depth, None)
    }

    fn call_impl<'a>(&'a self, f: V, args: Vec<V>, depth: usize, pause: Option<&'a PauseHandle>) -> BoxFuture<'a, R<V>> {
        async move {
            self.step(0, depth)?;
            let (f, args) = match self.prepare_function_helper(f, args)? {
                function_surface::Dispatch::Bound(v) => return Ok(v),
                function_surface::Dispatch::Call(f, args) => (f, args),
            };
            if self.sync_turn {
                // Inspect the resolved target, including aliases and bound calls.
                // Never dispatch a tool, host builtin, async worker or resolver.
                let local = match &f {
                    V::Function(fun, ..) => !fun.asynchronous,
                    V::Builtin(n) => matches!(n.as_str(), "Number" | "String" | "Boolean" | "Array" | "BigInt") || n.starts_with("Math.") || n.starts_with("Number."),
                    V::Method(receiver, _) => matches!(receiver.as_ref(), V::Array(_) | V::Str(_) | V::Str16(_) | V::Num(_) | V::Collection(_) | V::CollectionIterator(_)),
                    _ => false,
                };
                if !local { return Err(fault("unsupported", "Synchronous generator requires a synchronous script or local native call target", 0, false)); }
            }
            match f {
                V::Function(f, env, _) if f.asynchronous && !f.generator => {
                    let engine = self.clone();
                    self.spawn_indexed(move |id| async move {
                        let v = engine.function(f, env, args, depth + 1).await?;
                        let v = scheduler::adopt_async_return(&engine, id, v, depth + 1, false)?;
                        engine.resolve(v, depth + 1).await
                    })
                }
                V::Function(f, env, _) => self.function(f, env, args, depth + 1).await,
                V::Tool(path) => self.tool(path, args),
                V::Resolver { slot, reject } => scheduler::settle_resolver(
                    self, slot, reject, args.into_iter().next().unwrap_or(V::Undefined), depth,
                ),
                V::Builtin(name) => self.builtin(&name, args, depth + 1, pause.is_some()).await,
                V::Method(receiver, name) => {
                    match *receiver {
                        V::Promise(input) => scheduler::Reaction::register(self, input, &name, args, depth + 1, pause.is_some()),
                        V::Generator(id) if name == "next" => generator::next(self, id, args, depth + 1, pause.is_some()).await,
                        V::Generator(id) if matches!(name.as_str(), "return" | "throw") =>
                            generator::terminate(self, id, &name, args.into_iter().next().unwrap_or(V::Undefined), depth + 1, pause.is_some()).await,
                        V::RegExp(id) => self.regexp_call(id, &name, args.first(), depth + 1),
                        receiver @ (V::Collection(_) | V::SearchParams(_)) if name == "forEach" => {
                            let mut iteration = array_callbacks::Iteration::collection_for_each(self, receiver, args, depth + 1)?;
                            while let Some(args) = iteration.next_args(self, depth + 1).await? {
                                self.call(iteration.callback.clone(), args, depth + 1).await?;
                            }
                            Ok(V::Undefined)
                        }
                        V::Collection(id) if name == "getOrInsertComputed" => {
                            let mut iteration = match array_callbacks::Iteration::map_compute(self, id, args, depth + 1)? {
                                Ok(value) => return Ok(value),
                                Err(iteration) => iteration,
                            };
                            let args = iteration.next_args(self, depth + 1).await?.expect("computed insertion has one callback");
                            let result = self.call(iteration.callback.clone(), args, depth + 1).await?;
                            Ok(iteration.accept(self, result, depth + 1)?.expect("computed insertion returns its value"))
                        }
                        V::Collection(id) => self.collection_call(id, &name, &args, depth + 1),
                        V::CollectionIterator(id) if name == "next" => self.collection_iterator_next(id, depth + 1),
                        receiver => self.method(receiver, &name, args, depth + 1).await,
                    }
                }
                _ => Err(fault("type", "Value is not callable", usize::MAX, false)),
            }
        }
        .boxed()
    }
    fn object_construct(&self, value: V) -> R<V> {
        match value {
            V::Undefined | V::Null => self.object(BTreeMap::new()),
            V::Object(_) | V::ScriptError(_) | V::Array(_) | V::Function(..) | V::Promise(_) | V::Generator(_)
            | V::RegExp(_) | V::Date(_) | V::ByteCodec(_) | V::ArrayBuffer(_) | V::Url(_) | V::SearchParams(_)
            | V::Collection(_) | V::CollectionIterator(_) => Ok(value),
            _ => Err(fault("type", "Object requires a native object, null, or undefined; wrappers are unsupported", usize::MAX, false)),
        }
    }

    async fn construct(&self, callee: V, first: V, second: V, third: V, argc: usize, depth: usize) -> R<V> {
        match &callee {
            V::Builtin(n) if n == "Function" => self.function_type_error(function_surface::REJECTION),
            V::Builtin(name) if crate::members::error_constructor(name) => self.script_error(name, &[first, second, third], depth),
            V::Builtin(name) if name == "Object" => {
                self.step(0, depth)?;
                self.object_construct(first)
            }
            V::Builtin(name) if name == "RegExp" => {
                self.step(0, depth)?;
                self.regexp_construct(first, Some(&second), depth, true)
            }
            V::Builtin(name) if matches!(name.as_str(), "Map" | "Set" | "WeakMap" | "WeakSet") => match first {
                V::Generator(id) => self.collection_construct_generator(callee, id, depth).await,
                source => self.collection_construct(callee, source, depth),
            },
            V::Builtin(name) if name == "Buffer" => self.buffer_static("Buffer.from", &[first,second], depth),
            V::Builtin(name) if crate::members::Wide::named(name).is_some() && matches!(first, V::Generator(_)) => {
                self.call(V::Builtin(format!("{name}.from")), vec![first], depth).await
            }
            V::Builtin(name) if crate::members::Wide::named(name).is_some() || matches!(name.as_str(), "TextEncoder" | "TextDecoder" | "Uint8Array" | "ArrayBuffer") => self.codec_construct(name, &first, &second, &third, depth),
            V::Builtin(name) if name == "URL" => self.url_create(web_url::Operation::Construct, &first, &second, argc, depth),
            V::Builtin(name) if matches!(name.as_str(), "URLSearchParams" | "Headers") => self.search_params_create(first, depth, name == "Headers"),
            _ => Err(fault("type", "Only supported native constructors can be constructed with 'new'", usize::MAX, false)),
        }
    }

    fn prepare_promise_executor(&self, kind: &E, executor: &V, depth: usize) -> R<(usize, [V; 2])> {
        self.step(0, depth)?;
        // PsychoScript marks the Promise statics NOT_CALLBACK and excludes namespaces.
        match executor {
            _ if self.sync_turn => return Err(fault("unsupported", "Synchronous generator calls cannot start a Promise executor", usize::MAX, false)),
            _ if matches!(kind, E::Construct(target, _) | E::SpreadConstruct(target, _) if !matches!(target.kind, E::Name(_))) => return Err(fault("unsupported", "Computed construction cannot start a Promise executor", usize::MAX, false)),
            V::Tool(_) if matches!(kind, E::SpreadConstruct(..)) => return Err(fault("type", "Spread construction cannot dispatch a host executor", usize::MAX, false)),
            V::Builtin(name) if name.starts_with("Promise.") => return Err(fault(
                "type", "new Promise(...) cannot use this callable as an executor; wrap it in an arrow function, e.g. (resolve, reject) => fn(resolve, reject).", usize::MAX, false,
            )),
            V::Builtin(name) if !matches!(name.as_str(), "Math" | "JSON" | "console") => {}
            V::Function(..) | V::Method(..) | V::Tool(_) | V::Resolver { .. } => {}
            _ => return Err(fault(
                "type", "new Promise(...) expects an executor function (e.g. new Promise((resolve, reject) => { ... })).", usize::MAX, false,
            )),
        }
        scheduler::open_resolver(self)
    }

    fn has_own(&self, receiver: V, key: &V, primitive_depth: Option<usize>) -> R<bool> {
        if let Some(sym)=getters::symbol(key).filter(|_|matches!(receiver, V::Object(_) | V::GetterRecord(_))) {
            let s = self.state.lock().unwrap();
            let (V::Object(id) | V::GetterRecord(id)) = receiver else { unreachable!() };
            let map = if matches!(key,V::AsyncIteratorSymbol) { &s.async_iterator_methods } else { &s.iterator_methods };
            let k=getters::symbol_name(sym);
            return Ok(prototype::chain(&s.prototypes,id).take(if primitive_depth.is_none() { usize::MAX } else { 1 }).any(|i| matches!(key,V::IteratorSymbol|V::AsyncIteratorSymbol) && map.contains_key(&i) || s.symbol_records.get(&i).is_some_and(|h|s.objects[*h].contains_key(k))));
        }
        if !matches!(receiver, V::Object(_) | V::GetterRecord(_) | V::Array(_) | V::ScriptError(_))
            && !(primitive_depth.is_some() && matches!(receiver, V::Str(_) | V::Bool(_) | V::Num(_) | V::BigInt(_))) {
            let message = if primitive_depth.is_some() { "Object.hasOwn requires a native record, array, or non-null primitive" }
                else { "in requires an object or array on the right" };
            return Err(fault("type", message, usize::MAX, false));
        }
        let key = self.text(key)?;
        if blocked(&key) {
            return Err(fault("security", "Prototype access is forbidden", usize::MAX, false));
        }
        let index = || {
            (key.len() <= 3 * std::mem::size_of::<usize>()
                && key.as_bytes().first().is_some_and(u8::is_ascii_digit)
                && (key.len() == 1 || !key.starts_with('0')))
                .then(|| key.parse::<usize>().ok()).flatten()
        };
        Ok(match receiver {
            V::ScriptError(id) => {
                let state = self.state.lock().unwrap();
                let e = &state.script_errors[id];
                match key.as_str() {
                    "message" => e.message.is_some() || primitive_depth.is_none(),
                    "cause" => e.cause.is_some(), "errors" => e.errors.is_some(),
                    "name" | "toString" => primitive_depth.is_none(), _ => false,
                }
            }
            V::Object(id) | V::GetterRecord(id) => {
                let s = self.state.lock().unwrap();
                s.objects[id].contains_key(&key) || (primitive_depth.is_none() && (prototype::owner(&s.prototypes,&s.objects,id,&key).is_some() || self.inherited(&s,id,&key).is_some() || s.default_record_method(id,&key)))
            }
            V::Array(id) if key == "raw" => !matches!(self.template_raw(id)?, V::Undefined),
            V::Array(id) => key == "length" || index().is_some_and(|i| { let s = self.state.lock().unwrap(); i < s.arrays[id].len() && !s.hole(id, i) }),
            V::Str(text) => {
                if key == "length" { return Ok(true); }
                let Some(i) = index().filter(|i| *i < text.len()) else { return Ok(false); };
                self.charge_steps(&mut self.state.lock().unwrap(), 0, primitive_depth.expect("primitive receiver"), text.len() as u64)?;
                text.encode_utf16().nth(i).is_some()
            }
            V::Bool(_) | V::Num(_) | V::BigInt(_) => false,
            _ => unreachable!(),
        })
    }

    fn native_module(&self, specifier: &V, namespace: bool) -> R<V> {
        let V::Str(specifier) = specifier else { return Err(fault("type", "Expected a native module name string", usize::MAX, false)); };
        let module = specifier.strip_prefix("node:").unwrap_or(specifier);
        let exports = lower::native_module_exports(module);
        if exports.is_empty() { return Err(fault("unsupported", "Unavailable native module", usize::MAX, false)); }
        let cached = |key: &str| self.state.lock().unwrap().envs[0].vars.get(key).map(|(v, _)| v.clone());
        let key = format!("#module:{module}");
        let record = match cached(&key) {
            Some(v) => v,
            None => {
                let record = self.object(exports.iter().map(|&name| (name.into(), V::Builtin(name.into()))).collect())?;
                self.bind(0, &key, record.clone(), true)?;
                record
            }
        };
        if !namespace { return Ok(record); }
        let key = format!("#namespace:{module}");
        if let Some(v) = cached(&key) { return Ok(v); }
        let V::Object(id) = record else { return Err(fault("checkpoint", "Invalid native module cache", 0, true)); };
        let mut properties = self.object_snapshot(id)?;
        properties.insert("default".into(), record);
        let ns = self.object(properties)?;
        self.bind(0, &key, ns.clone(), true)?;
        Ok(ns)
    }

    fn finish_promise_try(&self, outcome: R<V>, depth: usize, native: bool) -> R<V> {
        let outcome = outcome.and_then(|value| scheduler::adopt_thenable(self, value, depth, native));
        if let Ok(V::Promise(input)) = outcome {
            return scheduler::Reaction::register(self, input, "then", Vec::new(), depth, native);
        }
        if let Err(error) = &outcome {
            if error.fatal {
                return outcome;
            }
            self.reserve(error.retained_bytes())?;
        }
        let (id, sender) = self.promise_slot()?;
        let _ = sender.send(outcome);
        Ok(V::Promise(id))
    }

    fn builtin(&self, name: &str, args: Vec<V>, depth: usize, native: bool) -> BoxFuture<'_, R<V>> {
        let name = name.to_owned();
        async move {
            self.step(0, depth)?;
            let first = args.first().cloned().unwrap_or(V::Undefined);
            match name.as_str() {
                n if n.starts_with("#iterator:") => self.iterator_primitive(n, first, args.get(1), depth),
                "#set:callback" => match first {
                    V::Function(f, env, id) if classes::method(&f) && self.bound_prefix(env).is_none() =>
                        Ok(V::Function(f, self.receiver_env(env, args.get(1).cloned().unwrap_or(V::Undefined))?, id)),
                    V::Function(..) => Ok(first),
                    _ => self.function_type_error("Set-like callbacks must be script functions."),
                },
                "#set:iterator" => match first {
                    V::Array(id) => self.array_iterator(id, collection::Projection::Values, depth),
                    V::CollectionIterator(_) | V::Object(_) | V::GetterRecord(_) => Ok(first),
                    V::Generator(_) if self.is_iterator_instance(&first) => Ok(first),
                    _ => self.function_type_error("Set-like keys must return a synchronous iterator."),
                },
                "#set:native" => Ok(V::Bool(matches!(first, V::CollectionIterator(_) | V::Generator(_)))),
                "#set:noReturn" => Ok(V::Bool(matches!(first, V::CollectionIterator(_)))),
                n if n.strip_prefix("#typed-values:").is_some_and(|c| c == "Uint8Array" || crate::members::Wide::named(c).is_some()) =>
                    self.function_type_error(&format!("{}.prototype.values called on incompatible receiver undefined.", &n["#typed-values:".len()..])),
                n if n.starts_with("#uint8:") => Err(fault("type", "Uint8Array method requires a Uint8Array receiver", usize::MAX, false)),
                "search" => self.search(first).await,
                n if crate::members::error_constructor(n) => self.script_error(n, &args, depth),
                "Error.isError" => Ok(V::Bool(matches!(first, V::ScriptError(_)))),
                "describe" => self.describe(first),
                "require" => self.native_module(&first, false),
                realm_surface::SELF => Ok(V::Undefined),
                n if n=="#unbound-symbol-primitive" || n.strip_prefix("#record:").is_some_and(realm_surface::record_method) => self.function_type_error("Method requires a receiver"),
                "#dynamicImport" => {
                    let result = self.native_module(&first, true);
                    if let Err(error) = &result {
                        if error.fatal { return result; }
                        self.reserve(error.retained_bytes())?;
                    }
                    let (id, sender) = self.promise_slot()?;
                    let _ = sender.send(result);
                    Ok(V::Promise(id))
                }
                "Object.freeze" | "Object.seal" | "Object.preventExtensions" | "Object.isFrozen" | "Object.isSealed" | "Object.isExtensible" => self.integrity(&name, first),
                "Object.hasOwn" => self.has_own(first, args.get(1).unwrap_or(&V::Undefined), Some(depth)).map(V::Bool),
                "Object.defineProperty" | "Object.defineProperties" | "Object.getOwnPropertyDescriptor" | "Object.getOwnPropertyDescriptors" => self.descriptor_op(&name,first,&args,depth).await,
                "Object" => self.object_construct(first),
                "Object.create" | "Object.getPrototypeOf" => self.prototype_op(name == "Object.create",first,&args,depth).await,
                "Object.is" => {
                    let other = args.get(1).unwrap_or(&V::Undefined);
                    Ok(V::Bool(match (&first, other) {
                        (V::Num(a), V::Num(b)) => (a.is_nan() && b.is_nan()) || a.to_bits() == b.to_bits(),
                        (V::Builtin(a), V::Builtin(b)) => a == b,
                        (a, b) => equal(a, b),
                    }))
                }
                n if crate::members::Wide::from_static(n).is_some() || matches!(n,"Object.groupBy" | "Map.groupBy" | "Array.from" | "Uint8Array.from") => {
                    let mut iteration = if crate::members::Wide::from_static(&name).is_some() || matches!(name.as_str(), "Array.from" | "Uint8Array.from") {
                        match array_callbacks::Iteration::from_source(self, args, depth, &name)? {
                            array_callbacks::ArrayFrom::Copy(value) => return Ok(value),
                            array_callbacks::ArrayFrom::Map(iteration) => iteration,
                        }
                    } else { array_callbacks::Iteration::group_by(self, args, depth, name == "Map.groupBy")? };
                    while let Some(args) = iteration.next_args(self, depth).await? {
                        let result = if iteration.copies_generator() {
                            Ok(args.into_iter().next().expect("generator supplied item"))
                        } else {
                            self.call(iteration.callback.clone(), args, depth + 1).await
                        };
                        if let Err(error) = result.and_then(|value| iteration.accept(self, value, depth)) {
                            return Err(iteration.close_source(self, depth, error).await);
                        }
                    }
                     iteration.finish(self, depth)
                }
                "String" => {
                    if let Some(name) = realm_surface::symbol_name(&first) { return self.string(format!("Symbol({name})")); }
                    if matches!(first, V::Str16(_)) { return Ok(first); }
                    if args.is_empty() {
                        self.string(String::new())
                    } else if let V::SearchParams(id) = first {
                        if matches!(id, web_url::ParamsId::Headers(_)) { return self.string("[object Headers]".into()); }
                        self.search_params_call(id, "toString", &[], depth)
                    } else {
                        self.string(self.text(&first)?)
                    }
                }
                "String.raw" => {
                    let raw = match first {
                        V::Object(template) => self.state.lock().unwrap().objects[template].get("raw").cloned().unwrap_or(V::Undefined),
                        V::Array(id) => self.template_raw(id)?,
                        _ => return Err(fault("type", "String.raw requires a template object", usize::MAX, false)),
                    };
                    let literals = match raw {
                        V::Array(id) => self.array_snapshot(id)?,
                        V::Object(id) => array_callbacks::snapshot_array_like(self, id, depth)?,
                        V::Str(text) => self.characters(&text, 0, depth)?,
                        _ => return Err(fault("type", "String.raw requires array-like raw literals", usize::MAX, false)),
                    };
                    let len = literals.len();
                    let mut output = String::new();
                    for (index, literal) in literals.iter().enumerate() {
                        for value in Some(literal).into_iter().chain(
                            (index + 1 < len).then(|| args.get(index + 1)).flatten(),
                        ) {
                            self.checkpoint(0, depth).await?;
                            let text = self.text(value)?;
                            self.reserve(text.len().saturating_mul(2))?;
                            output.push_str(&text);
                        }
                    }
                    self.string(output)
                }
                "String.fromCodePoint" | "String.fromCharCode" => {
                    let capacity = args.len().saturating_mul(4);
                    self.reserve(capacity)?;
                    let mut output = String::with_capacity(capacity);
                    if name == "String.fromCodePoint" {
                        for arg in &args {
                            self.step(0, depth)?;
                            let value = self.builtin_number(arg, depth)?;
                            if !(0.0..=0x10ffff as f64).contains(&value) || value.fract() != 0.0 {
                                return Err(fault("range", "Invalid Unicode code point", usize::MAX, false));
                            }
                            output.push(char::from_u32(value as u32).ok_or_else(||
                                fault("range", "SillyScript strings cannot represent lone surrogates", usize::MAX, false))?);
                        }
                    } else {
                        self.reserve(args.len().saturating_mul(std::mem::size_of::<u16>()))?;
                        let mut units = Vec::with_capacity(args.len());
                        for arg in &args {
                            self.step(0, depth)?;
                            let unit = V::Num(self.builtin_number(arg, depth)?).bitword()?;
                            units.push(unit as u16);
                        }
                        return self.unit_string(units.into_iter(), args.len());
                    }
                    self.string(output)
                }
                "Number" => Ok(V::Num(match &first {
                    _ if args.is_empty() => 0.0,
                    V::BigInt(big) => big.as_number(),
                    _ => self.builtin_number(&first, depth)?,
                })),
                "isNaN" => Ok(V::Bool(self.builtin_number(&first, depth)?.is_nan())),
                "isFinite" => Ok(V::Bool(self.builtin_number(&first, depth)?.is_finite())),
                "BigInt" => self.bigint_call(first),
                "structuredClone" => self.structured_clone(args.first(), depth),
                "Boolean" => Ok(V::Bool(first.truthy())),
                "Function" => self.function_type_error(function_surface::REJECTION),
                n if n.strip_prefix("#fn:").is_some_and(function_surface::helper) => self.function_type_error(&format!("Function.prototype.{} called on incompatible receiver undefined.", &n[4..])),
                n if crate::members::Wide::named(n).is_some() || matches!(n,"TextEncoder" | "TextDecoder" | "Uint8Array" | "ArrayBuffer") => Err(fault("type", format!("{name} constructor cannot be invoked without 'new'"), usize::MAX, false)),
                "ArrayBuffer.isView" => Ok(V::Bool(matches!(first, V::ByteCodec(id) if self.state.lock().unwrap().byte_codecs.elements(id).is_some()))),
                "Buffer" => self.buffer_static("Buffer.from", &args, depth),
                "Buffer.fromHex" | "Buffer.fromBase64" => self.codec_from_text(if name == "Buffer.fromHex" { "Uint8Array.fromHex" } else { "Uint8Array.fromBase64" }, &first, args.get(1), depth),
                "Buffer.byteLength" | "Buffer.isEncoding" | "Buffer.isBuffer" | "Buffer.from" | "Buffer.alloc" | "Buffer.of" | "Buffer.allocUnsafe" | "Buffer.allocUnsafeSlow" | "Buffer.copyBytesFrom" | "Buffer.concat" | "Buffer.compare" => self.buffer_static(&name, &args, depth),
                "Uint8Array.fromHex" | "Uint8Array.fromBase64" => self.codec_from_text(&name, &first, args.get(1), depth),
                n if n.strip_suffix(".of").and_then(crate::members::Wide::named).is_some() => self.wide_values(crate::members::Wide::named(n.trim_end_matches(".of")).unwrap(), &args, depth),
                "Uint8Array.of" => self.codec_from_values(&args, depth),
                "atob" | "btoa" => {
                    use base64::{alphabet, engine::{general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD}, DecodePaddingMode}, Engine as _};
                    let V::Str(text) = first else {
                        return Err(fault("type", "Base64 codecs require a string", usize::MAX, false));
                    };
                    let invalid = || fault("type", "Invalid character or padding in Base64 conversion", usize::MAX, false);
                    self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
                    let size = text.len();
                    if name == "btoa" {
                        self.reserve(size.saturating_add(size.div_ceil(3).saturating_mul(4)))?;
                        let bytes: Vec<u8> = text.chars().map(|ch| u8::try_from(u32::from(ch)).map_err(|_| invalid())).collect::<R<_>>()?;
                        self.string(STANDARD.encode(bytes))
                    } else {
                        self.reserve(size.saturating_mul(4).saturating_add(3))?;
                        let mut bytes: Vec<u8> = text.bytes().filter(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')).collect();
                        if bytes.len() % 4 == 0 && bytes.last() == Some(&b'=') {
                            bytes.pop();
                            if bytes.last() == Some(&b'=') { bytes.pop(); }
                        }
                        let decoder = GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new()
                            .with_decode_padding_mode(DecodePaddingMode::RequireNone)
                            .with_decode_allow_trailing_bits(true));
                        let decoded = decoder.decode(bytes).map_err(|_| invalid())?;
                        self.string(decoded.into_iter().map(char::from).collect())
                    }
                }
                "encodeURI" | "decodeURI" | "encodeURIComponent" | "decodeURIComponent" => {
                    let V::Str(text) = first else {
                        return Err(fault("type", "URI codecs require a string", usize::MAX, false));
                    };
                    let reserved = b";/?:@&=+$,#";
                    self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
                    if matches!(name.as_str(), "encodeURI" | "encodeURIComponent") {
                        let capacity = text.len().saturating_mul(3);
                        self.reserve(capacity)?;
                        let mut output = String::with_capacity(capacity);
                        let hex = b"0123456789ABCDEF";
                        for byte in text.bytes() {
                            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte)
                                || (name == "encodeURI" && reserved.contains(&byte)) {
                                output.push(char::from(byte));
                            } else {
                                output.push('%');
                                output.push(char::from(hex[(byte >> 4) as usize]));
                                output.push(char::from(hex[(byte & 15) as usize]));
                            }
                        }
                        self.string(output)
                    } else {
                        self.reserve(text.len())?;
                        let invalid = || fault("uri", "Malformed URI escape or encoding", usize::MAX, false);
                        let mut output = Vec::with_capacity(text.len());
                        let mut bytes = text.bytes();
                        while let Some(byte) = bytes.next() {
                            if byte == b'%' {
                                let high = bytes.next().ok_or_else(invalid)?;
                                let low = bytes.next().ok_or_else(invalid)?;
                                let high_value = char::from(high).to_digit(16).ok_or_else(invalid)?;
                                let low_value = char::from(low).to_digit(16).ok_or_else(invalid)?;
                                let decoded = (high_value * 16 + low_value) as u8;
                                if name == "decodeURI" && reserved.contains(&decoded) {
                                    output.extend_from_slice(&[b'%', high, low]);
                                } else {
                                    output.push(decoded);
                                }
                            } else {
                                output.push(byte);
                            }
                        }
                        self.string(String::from_utf8(output).map_err(|_| invalid())?)
                    }
                }
                "BigInt.asIntN" | "BigInt.asUintN" => self.bigint_wrap(&first, args.get(1).unwrap_or(&V::Undefined), name == "BigInt.asIntN", depth),
                "RegExp" => self.regexp_construct(first, args.get(1), depth, false),
                "RegExp.escape" => self.regexp_escape(first, depth),
                "Date" => Err(fault("unsupported", "Date() would read the host clock; use new Date(value)", usize::MAX, false)),
                "Date.parse" => self.date_parse(&first, depth),
                "Date.UTC" => self.date_utc(&args, depth),
                "URL" => Err(fault("type", "URL constructor cannot be invoked without 'new'", usize::MAX, false)),
                "URLSearchParams" => Err(fault("type", "URLSearchParams constructor cannot be invoked without 'new'", usize::MAX, false)),
                "Headers" => Err(fault("type", "Headers constructor cannot be invoked without 'new'", usize::MAX, false)),
                "URL.canParse" | "URL.parse" => self.url_create(
                    if name == "URL.canParse" { web_url::Operation::CanParse } else { web_url::Operation::Parse },
                    &first, args.get(1).unwrap_or(&V::Undefined), args.len(), depth,
                ),
                "Map" | "Set" | "WeakMap" | "WeakSet" => Err(fault("type", "Collection constructors require 'new'", usize::MAX, false)),
                "Promise" => Err(fault("type", "Promise constructor cannot be invoked without 'new'", usize::MAX, false)),
                "JSON.parse" => {
                    let mut iteration = match json_reviver::prepare(self, first, args.get(1), depth)? {
                        json_reviver::Parse::Value(value) => return Ok(value),
                        json_reviver::Parse::Revive(iteration) => iteration,
                    };
                    loop {
                        let args = iteration.next_args(self, depth)?;
                        let value = self.call(iteration.callback.clone(), args, depth + 1).await?;
                        if let Some(result) = iteration.accept(self, value)? {
                            return Ok(result);
                        }
                    }
                }
                "JSON.stringify" => {
                    let mut iteration = match json_stringify::prepare(self, first, args.get(1), args.get(2), depth)? {
                        json_stringify::Stringify::Value(value) => return Ok(value),
                        json_stringify::Stringify::Replace(iteration) => iteration,
                    };
                    loop {
                        let args = iteration.next_args(self, depth)?;
                        let value = self.call(iteration.callback.clone(), args, depth + 1).await?;
                        if let Some(result) = iteration.accept(self, value, depth)? {
                            return Ok(result);
                        }
                    }
                }
                n if n.starts_with("console.") => self.console(&n[8..], &args, depth),
                "Object.assign" => {
                    let V::Object(target) = first else {
                        return Err(fault("type", "Object.assign requires a plain object target", usize::MAX, false));
                    };
                    for source in args.into_iter().skip(1) {
                        self.checkpoint(0, depth).await?;
                        match source {
                            V::Object(id) => {
                                for (key, value) in self.object_snapshot(id)? {
                                    if !self.state.lock().unwrap().enumerable(id,&key) { continue; }
                                    self.checkpoint(0, depth).await?;
                                    if blocked(&key) {
                                        return Err(fault("security", "Object.assign cannot copy a prototype key", usize::MAX, false));
                                    }
                                    self.mutate(Mutation::Object(target, key, value))?;
                                }
                            }
                            V::Str(text) => {
                                for (index, unit) in text.encode_utf16().enumerate() {
                                    self.checkpoint(0, depth).await?;
                                    let value = self.unit_string([unit].into_iter(), 1)?;
                                    self.mutate(Mutation::Object(target, index.to_string(), value))?;
                                }
                            }
                            V::Array(id) => {
                                for (index, value) in self.array_snapshot(id)?.into_iter().enumerate() {
                                    self.checkpoint(0, depth).await?;
                                    if self.state.lock().unwrap().hole(id, index) { continue; }
                                    self.mutate(Mutation::Object(target, index.to_string(), value))?;
                                }
                            }
                            V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) => {},
                            _ => return Err(fault("type", "Unsupported Object.assign source", usize::MAX, false)),
                        }
                    }
                    Ok(V::Object(target))
                }
                "Object.getOwnPropertySymbols" => {
                    let mut symbols = Vec::new();
                    match first {
                        V::Object(id) | V::GetterRecord(id) => {
                            let state = self.state.lock().unwrap();
                            if let Some(slot) = state.iterator_methods.get(&id) { symbols.push((slot.id, V::IteratorSymbol)); }
                            if let Some(slot) = state.async_iterator_methods.get(&id) { symbols.push((slot.id, V::AsyncIteratorSymbol)); }
                            if let Some(h)=state.symbol_records.get(&id){symbols.extend(state.ordered_symbols(*h).into_iter().enumerate());}
                            symbols.sort_by_key(|(order, _)| *order);
                        }
                        V::Undefined | V::Null => return Err(fault("type", "Cannot enumerate symbol keys of null or undefined", usize::MAX, false)),
                        V::ToolNamespace(_) | V::Tool(_) => return Err(fault("security", "Cannot reflect on tool capabilities", usize::MAX, false)),
                        _ => (),
                    }
                    self.array(symbols.into_iter().map(|(_, value)| value).collect())
                }
                "Object.getOwnPropertyNames" => {
                    let (len, length_property) = match first {
                        V::Array(_) => {
                            let mut keys = self.own_key_snapshot(first, 0, depth)?;
                            keys.push(self.string("length".into())?);
                            return self.array(keys);
                        }
                        V::Str(text) => {
                            self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
                            (text.encode_utf16().count(), true)
                        }
                        V::Object(id) | V::GetterRecord(id) => {
                            let mut state = self.state.lock().unwrap();
                            let record = &state.objects[id];
                            let count = record.len();
                            let bytes = record.keys().fold(count.saturating_mul(96), |sum, key| sum.saturating_add(key.len()));
                            self.charge_steps(&mut state, 0, depth, count as u64)?;
                            self.admit(&mut state, bytes)?;
                            let keys = state.objects[id].keys().map(|key| V::Str(Arc::new(key.clone()))).collect();
                            drop(state);
                            return self.array(keys);
                        }
                        V::Bool(_) | V::Num(_) | V::BigInt(_) => (0, false),
                        _ => return Err(fault("type", "Object.getOwnPropertyNames requires a native record, array, or non-null primitive", usize::MAX, false)),
                    };
                    let count = len.saturating_add(usize::from(length_property));
                    self.reserve(count.saturating_mul(64))?;
                    let mut keys = Vec::with_capacity(count);
                    for index in 0..len {
                        self.checkpoint(0, depth).await?;
                        keys.push(self.string(index.to_string())?);
                    }
                    if length_property { keys.push(self.string("length".into())?); }
                    self.array(keys)
                }
                "Object.keys" | "Object.values" | "Object.entries" => {
                    if let V::GetterRecord(id) = first {
                        let mut out = Vec::new();
                        for key in self.literal_keys(id)? {
                            self.step(0,depth)?;
                            if !self.state.lock().unwrap().enumerable(id,&key) { continue; }
                            if name == "Object.keys" { out.push(self.string(key)?); continue; }
                            let Some(value) = self.descriptor_field(&first,&key,true,depth).await? else {continue};
                            out.push(if name == "Object.values" {value} else {self.array(vec![self.string(key)?,value])?});
                        }
                        return self.array(out);
                    }
                    if matches!(first, V::ScriptError(_)) { return self.array(Vec::new()); }
                    if let V::Str(text) = &first {
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
                        let len = text.encode_utf16().count();
                        self.reserve(len.saturating_mul(64))?;
                        let mut out = Vec::with_capacity(len);
                        for (index, unit) in text.encode_utf16().enumerate() {
                            self.checkpoint(0, depth).await?;
                            if name == "Object.values" { out.push(self.unit_string([unit].into_iter(), 1)?); continue; }
                            let key = self.string(index.to_string())?;
                            out.push(if name == "Object.keys" { key } else {
                                self.reserve(128)?;
                                self.array(vec![key, self.unit_string([unit].into_iter(), 1)?])?
                            });
                        }
                        return self.array(out);
                    }
                    if matches!(first, V::Bool(_) | V::Num(_) | V::BigInt(_)) {
                        return self.array(Vec::new());
                    }
                    if let V::Array(id) = first {
                        let items = self.array_snapshot(id)?;
                        self.reserve(items.len().saturating_mul(64))?;
                        let mut out = Vec::with_capacity(items.len());
                        for (index, item) in items.into_iter().enumerate() {
                            self.checkpoint(0, depth).await?;
                            if self.state.lock().unwrap().hole(id, index) { continue; }
                            if name == "Object.values" { out.push(item); continue; }
                            let key = self.string(index.to_string())?;
                            out.push(if name == "Object.keys" { key } else { self.array(vec![key, item])? });
                        }
                        return self.array(out);
                    }
                    let V::Object(o) = first else {
                        return Err(fault(
                            "type",
                            "Object operation requires a native record, array, or non-null primitive",
                            usize::MAX,
                            false,
                        ));
                    };
                    let id = o;
                    let o = self.object_snapshot(id)?;
                    self.reserve(
                        o.len()
                            .saturating_mul(128)
                            .saturating_add(o.keys().map(String::len).sum::<usize>()),
                    )?;
                    let mut out = Vec::with_capacity(o.len());
                    for (k, v) in o.iter() {
                        self.step(0, depth)?;
                        if !self.state.lock().unwrap().enumerable(id,k) { continue; }
                        out.push(match name.as_str() {
                            "Object.keys" => self.string(k.clone())?,
                            "Object.values" => v.clone(),
                            _ => self.array(vec![self.string(k.clone())?, v.clone()])?,
                        });
                    }
                    self.array(out)
                }
                "Object.fromEntries" => {
                    let mut array = match first {
                        V::Array(id) => Some(self.array_snapshot(id)?.into_iter()),
                        V::SearchParams(_) => Some(self.collect_native_items(first.clone(), depth)?.into_iter()),
                        V::Collection(_) | V::CollectionIterator(_) => None,
                        V::Generator(id) => {
                            generator::check_consumer(self, id, false, usize::MAX)?;
                            None
                        }
                        _ => return Err(fault(
                            "type",
                            "fromEntries requires an array, URLSearchParams, native collection or cursor, or synchronous generator",
                            usize::MAX,
                            false,
                        )),
                    };
                    let mut index = 0;
                    let mut out = BTreeMap::new();
                    loop {
                        self.checkpoint(0, depth).await?;
                        let pair = match first {
                            V::Array(_) | V::SearchParams(_) => array.as_mut().and_then(Iterator::next),
                            V::Collection(id) => self.collection_next(id, &mut index, depth)?,
                            V::CollectionIterator(id) => self.collection_iterator_advance(id, depth)?,
                            V::Generator(id) => {
                                let (value, done) = generator::advance(self, id, depth + 1, false).await?;
                                (!done).then_some(value)
                            }
                            _ => unreachable!(),
                        };
                        let Some(pair) = pair else { break; };
                        let result = (|| -> R<()> {
                            self.reserve(128)?;
                            let (key, value) = self.collection_pair(pair)?;
                            let key = self.text(&key)?;
                            if blocked(&key) {
                                return Err(fault("security", "Prototype key forbidden", usize::MAX, false));
                            }
                            out.insert(key, value);
                            Ok(())
                        })();
                        if let Err(error) = result {
                            if let V::Generator(id) = first {
                                return Err(self.close_generator_after_error(id, depth, error).await);
                            }
                            return Err(error);
                        }
                    }
                    self.object(out)
                }
                "Promise.withResolvers" => scheduler::with_resolvers(self),
                "Promise.try" => {
                    let mut args = args.into_iter();
                    let callback = args.next().unwrap_or(V::Undefined);
                    let outcome = self.call(callback, args.collect(), depth + 1).await;
                    self.finish_promise_try(outcome, depth, native)
                }
                "Promise.resolve" => scheduler::promise_resolve(self, first, depth, native),
                "Promise.reject" => {
                    let error = self.explicit_fault("reject", first, usize::MAX)?;
                    self.reserve(error.retained_bytes())?;
                    let (id, sender) = self.promise_slot()?;
                    let _ = sender.send(Err(error));
                    Ok(V::Promise(id))
                }
                "Promise.all" | "Promise.allSettled" | "Promise.race" | "Promise.any" => {
                    let mut a = match first {
                        V::Array(id) => self.array_snapshot(id)?,
                        V::Str(text) => self.characters(&text, 0, depth)?,
                        source @ (V::ByteCodec(_) | V::SearchParams(_) | V::Collection(_) | V::CollectionIterator(_)) => {
                            match self.collect_native_items(source, depth) {
                                Ok(items) => items,
                                Err(error) => return self.finish_promise_try(Err(error), depth, native),
                            }
                        }
                        V::Generator(id) => {
                            if let Err(error) = generator::check_consumer(self, id, false, usize::MAX) {
                                return self.finish_promise_try(Err(error), depth, native);
                            }
                            let mut items = Vec::new();
                            loop {
                                match generator::advance(self, id, depth + 1, false).await {
                                    Ok((_, true)) => break,
                                    Ok((value, false)) => {
                                        self.reserve(64usize.saturating_add(literal_spread::owned_clone_bytes(&value)))?;
                                        items.push(value);
                                    }
                                    Err(error) => return self.finish_promise_try(Err(error), depth, native),
                                }
                            }
                            items
                        }
                        _ => return self.finish_promise_try(Err(fault(
                            "type",
                            "Promise aggregate requires an array, string, native iterable or cursor, or synchronous generator",
                            usize::MAX,
                            false,
                        )), depth, native),
                    };
                    // Normalize each occurrence once, before the aggregate can
                    // settle. Durable jobs save these slots rather than the records.
                    for value in &mut a {
                        *value = scheduler::adopt_thenable(self, std::mem::replace(value, V::Undefined), depth + 1, native)?;
                    }
                    let selection = match name.as_str() {
                        "Promise.race" => Some(scheduler::SelectKind::Race),
                        "Promise.any" => Some(scheduler::SelectKind::Any),
                        _ => None,
                    };
                    if let Some(kind) = selection {
                        return scheduler::select(self, a, depth + 1, kind, native);
                    }
                    let settled = name == "Promise.allSettled";
                    if native {
                        return scheduler::aggregate(self, a, depth + 1, settled);
                    }
                    let engine = self.clone();
                    self.spawn(async move {
                        engine.reserve(a.len().saturating_mul(128))?;
                        if !settled {
                            use futures::{stream::FuturesUnordered, StreamExt};
                            // Keep result positions, but don't hold a rejection
                            // behind a pending earlier input (even for large lists).
                            let mut values = vec![V::Undefined; a.len()];
                            let runner = &engine;
                            let mut pending: FuturesUnordered<_> = a.into_iter().enumerate().map(|(index, value)| async move {
                                (index, runner.resolve(value, depth + 1).await)
                            }).collect();
                            while let Some((index, result)) = pending.next().await {
                                values[index] = result?;
                            }
                            return engine.array(values);
                        }
                        let results = futures::future::join_all(
                            a.iter().cloned().map(|v| engine.resolve(v, depth + 1)),
                        )
                        .await;
                        let mut out = Vec::with_capacity(results.len());
                        for result in results {
                            out.push(engine.settled_record(result)?);
                        }
                        engine.array(out)
                    })
                }
                "Math.random" => {
                    use std::hash::{BuildHasher, Hasher};
                    let mut state = self.state.lock().unwrap();
                    let mut x = state.rng.map_or_else(|| std::collections::hash_map::RandomState::new().build_hasher().finish() | 1, |s| s.get());
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    state.rng = std::num::NonZeroU64::new(x);
                    Ok(V::Num((x >> 11) as f64 / (1u64 << 53) as f64))
                }
                "Math.sumPrecise" => self.sum_precise(first, depth).await,
                n if n.starts_with("Math.") => {
                    let op = &n[5..];
                    let b = args.get(1).unwrap_or(&V::Undefined);
                    let number = |v: &V| if matches!(v, V::Str(_) | V::Undefined) { self.builtin_number(v, depth) } else { v.number() };
                    let a = number(&first)?;
                    let n = match op {
                        "abs" => a.abs(),
                        "floor" => a.floor(),
                        "ceil" => a.ceil(),
                        "round" if a == 0.0 => a,
                        "round" if (-0.5..0.0).contains(&a) => -0.0,
                        "round" => {
                            let lower = a.floor();
                            if a - lower >= 0.5 { lower + 1.0 } else { lower }
                        }
                        "trunc" => a.trunc(),
                        "sqrt" => a.sqrt(),
                        "pow" => number_format::pow(a, number(b)?),
                        "sign" if a == 0.0 || a.is_nan() => a,
                        "sign" => a.signum(),
                        "cbrt" => a.cbrt(),
                        "sin" => a.sin(),
                        "cos" => a.cos(),
                        "tan" => a.tan(),
                        "asin" => a.asin(),
                        "acos" => a.acos(),
                        "atan" => a.atan(),
                        "atan2" => a.atan2(number(b)?),
                        "sinh" => a.sinh(),
                        "cosh" => a.cosh(),
                        "tanh" => a.tanh(),
                        "asinh" => a.asinh(),
                        "acosh" => a.acosh(),
                        "atanh" => a.atanh(),
                        "log" => a.ln(),
                        "log2" => a.log2(),
                        "log10" => a.log10(),
                        "log1p" => a.ln_1p(),
                        "exp" => a.exp(),
                        "expm1" => a.exp_m1(),
                        "fround" => (a as f32) as f64,
                        "f16round" => {
                            let magnitude = a.abs();
                            if !a.is_finite() {
                                a
                            } else if magnitude >= 65_520.0 {
                                f64::INFINITY.copysign(a)
                            } else {
                                // The binary16 spacing is 2^-24 for subnormals, then
                                // grows with each normal exponent. Use exact powers of two.
                                let exponent = (magnitude.to_bits() >> 52) as i32 - 1023;
                                let spacing = f64::from_bits(((1023 + (exponent - 10).max(-24)) as u64) << 52);
                                ((magnitude / spacing).round_ties_even() * spacing).copysign(a)
                            }
                        }
                        "hypot" => {
                            self.reserve(args.len().saturating_mul(std::mem::size_of::<f64>()))?;
                            let mut values = Vec::with_capacity(args.len());
                            if !args.is_empty() { values.push(a); }
                            for value in args.iter().skip(1) {
                                self.step(0, depth)?;
                                values.push(number(value)?);
                            }
                            number_format::hypot(&values)
                        }
                        "clz32" => V::Num(a).bitword()?.leading_zeros() as f64,
                        "imul" => {
                            let left = V::Num(a).bitword()? as i32;
                            let right = V::Num(number(b)?).bitword()? as i32;
                            left.wrapping_mul(right) as f64
                        }
                        "min" | "max" => {
                            let min = op == "min";
                            let mut n = if args.is_empty() {
                                if min { f64::INFINITY } else { f64::NEG_INFINITY }
                            } else { a };
                            for v in args.iter().skip(1) {
                                self.step(0, depth)?;
                                let v = number(v)?;
                                if n.is_nan() || v.is_nan() {
                                    n = f64::NAN;
                                } else if (min && v < n) || (!min && v > n)
                                    || (n == 0.0 && v == 0.0 && v.is_sign_negative() == min) {
                                    n = v;
                                }
                            }
                            n
                        }
                        _ => {
                            return Err(fault(
                                "unsupported",
                                "Unsupported Math operation",
                                usize::MAX,
                                false,
                            ))
                        }
                    };
                    Ok(V::Num(n))
                }
                "Number.isFinite" => {
                    Ok(V::Bool(matches!(first,V::Num(n) if n.is_finite())))
                }
                "Array.isArray" => Ok(V::Bool(matches!(first, V::Array(_)))),
                "Array" => self.array_construct(args, depth),
                "Array.of" => self.array(args),
                "Array.fromAsync" => {
                    let mut args = args;
                    if let (Some(V::Function(f, env, id)), Some(receiver)) = (args.get(1), args.get(2)) {
                        if classes::method(f) && self.bound_prefix(*env).is_none() {
                            let captured = self.receiver_env(*env, receiver.clone())?;
                            args[1] = V::Function(f.clone(), captured, *id);
                        }
                    }
                    if let Some(f) = array_from_async::script_consumer(self,&args) {
                        if native { return scheduler::start(self,f,0,args,depth,&PauseHandle::default()).await; }
                        let runner = self.clone();
                        return self.spawn(async move { runner.function(f,0,args,depth+1).await });
                    }
                    scheduler::from_async(self,args,depth,native)
                }
                "Number.isInteger" => Ok(V::Bool(
                    matches!(first,V::Num(n) if n.is_finite() && n.fract()==0.0),
                )),
                "Number.isNaN" => Ok(V::Bool(matches!(first, V::Num(n) if n.is_nan()))),
                "Number.isSafeInteger" => Ok(V::Bool(matches!(first, V::Num(n)
                    if n.abs() <= MAX_SAFE_INTEGER && n.fract() == 0.0))),
                "Number.parseInt" | "Number.parseFloat" => {
                    let input = self.text(&first)?;
                    let radix = if name == "Number.parseInt" {
                        let radix = self.builtin_number(args.get(1).unwrap_or(&V::Undefined), depth)?;
                        Some(V::Num(radix).bitword()? as i32)
                    } else { None };
                    self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, input.len() as u64)?;
                    Ok(V::Num(parse_number_prefix(&input, radix)))
                }
                _ => Err(fault(
                    "unsupported",
                    format!("Unsupported builtin: {name}"),
                    usize::MAX,
                    false,
                )),
            }
        }
        .boxed()
    }
    fn describe(&self, path: V) -> R<V> {
        let V::Str(path) = path else {
            return Err(fault(
                "type",
                "describe expects a tool path string",
                usize::MAX,
                false,
            ));
        };
        let prefixed = path.strip_prefix("tools.");
        let mut found = None;
        for descriptor in self.catalog.iter() {
            self.step(0, 0)?;
            if prefixed == Some(descriptor.path.as_str())
                || (path.starts_with("tools") && path.contains('[') && tool_expression(&descriptor.path) == path.as_str())
            {
                found = Some(descriptor);
                break;
            }
            if path.as_str() == descriptor.path {
                found = Some(descriptor);
                if prefixed.is_none() {
                    break;
                }
            }
        }
        let Some(descriptor) = found else {
            return Ok(V::Null);
        };
        let schema = if let Some(schema) = self.host.input_schema(&descriptor.path) {
            // JSON text is lossless even for prototype keys and numbers the
            // interpreter cannot represent as JavaScript values.
            let bytes = bounded_json(schema, 256 * 1024).map_err(|_| {
                fault(
                    "discovery",
                    "Input schema exceeds the 256 KiB discovery limit",
                    usize::MAX,
                    false,
                )
            })?;
            self.string(String::from_utf8(bytes).expect("serde_json emits UTF-8"))?
        } else {
            V::Null
        };
        let mut item = self.discovery_summary(descriptor)?;
        item.insert("inputSchemaJson".into(), schema);
        self.object(item)
    }
    fn discovery_summary(&self, descriptor: &ToolDescriptor) -> R<BTreeMap<String, V>> {
        let mut item = BTreeMap::new();
        item.insert("path".into(), self.string(tool_expression(&descriptor.path))?);
        item.insert("description".into(), self.string(descriptor.description.clone())?);
        item.insert("signature".into(), self.string(descriptor.signature.clone())?);
        Ok(item)
    }
    async fn search(&self, options: V) -> R<V> {
        let V::Object(o) = options else {
            return Err(fault(
                "type",
                "search expects {query, namespace, limit, offset}",
                usize::MAX,
                false,
            ));
        };
        let o = self.object_snapshot(o)?;
        self.reserve(
            o.values()
                .filter_map(|v| {
                    if let V::Str(s) = v {
                        Some(s.len().saturating_mul(3))
                    } else {
                        None
                    }
                })
                .sum(),
        )?;
        let query = match o.get("query") {
            Some(V::Str(s)) => s.to_lowercase(),
            None => String::new(),
            _ => return Err(fault("type", "query must be string", usize::MAX, false)),
        };
        let namespace = match o.get("namespace") {
            Some(V::Str(s)) => s.as_ref().clone(),
            None => String::new(),
            _ => {
                return Err(fault("type", "namespace must be string", usize::MAX, false))
            }
        };
        let limit = integer_option(o.get("limit"), 10)?;
        let offset = integer_option(o.get("offset"), 0)?;
        let mut matches = Vec::new();
        for d in self.catalog.iter() {
            self.checkpoint(0, 0).await?;
            self.reserve(
                d.path
                    .len()
                    .saturating_add(d.description.len())
                    .saturating_add(d.signature.len())
                    .saturating_add(namespace.len())
                    .saturating_mul(3)
                    .saturating_add(64),
            )?;
            if (namespace.is_empty() || d.path.starts_with(&format!("{namespace}.")))
                && (query.is_empty()
                    || d.path.to_lowercase().contains(&query)
                    || d.description.to_lowercase().contains(&query))
            {
                matches.push(d);
            }
        }
        let total = matches.len();
        let mut items = Vec::new();
        for d in matches.into_iter().skip(offset).take(limit) {
            items.push(self.object(self.discovery_summary(d)?)?);
        }
        let next = offset.saturating_add(items.len());
        let mut out = BTreeMap::new();
        out.insert("tools".into(), self.array(items)?);
        out.insert("total".into(), V::Num(total as f64));
        out.insert("offset".into(), V::Num(offset as f64));
        out.insert("limit".into(), V::Num(limit as f64));
        out.insert(
            "nextOffset".into(),
            if next < total {
                V::Num(next as f64)
            } else {
                V::Null
            },
        );
        self.object(out)
    }
    async fn string_index_of(
        &self,
        haystack: &str,
        needle: &str,
        from: &V,
        last: bool,
        depth: usize,
    ) -> R<V> {
        let position = match from {
            V::Undefined => f64::NAN,
            V::Null => 0.0,
            V::Bool(value) => {
                if *value {
                    1.0
                } else {
                    0.0
                }
            }
            V::Num(value) => *value,
            V::Str(value) => {
                if value.trim().is_empty() {
                    0.0
                } else {
                    value.trim().parse::<f64>().unwrap_or(f64::NAN)
                }
            }
            _ => {
                return Err(fault(
                    "type",
                    "String search fromIndex must be a primitive",
                    usize::MAX,
                    false,
                ))
            }
        };
        let from = if position.is_nan() && last {
            usize::MAX
        } else if position.is_nan() || position <= 0.0 {
            0
        } else {
            position.trunc() as usize
        };
        if needle.is_empty() {
            let mut index = 0usize;
            for _ in haystack.encode_utf16() {
                self.checkpoint(usize::MAX, depth).await?;
                if index == from {
                    break;
                }
                index += 1;
            }
            return Ok(V::Num(index as f64));
        }
        let mut count = 0usize;
        for _ in needle.encode_utf16() {
            self.checkpoint(usize::MAX, depth).await?;
            count += 1;
        }
        self.reserve(
            count
                .saturating_mul(
                    std::mem::size_of::<u16>() + std::mem::size_of::<usize>(),
                )
                .saturating_add(64),
        )?;
        let mut pattern = Vec::with_capacity(count);
        for ch in needle.encode_utf16() {
            self.checkpoint(usize::MAX, depth).await?;
            pattern.push(ch);
        }
        let mut prefix = Vec::with_capacity(count);
        prefix.push(0usize);
        for i in 1..count {
            self.checkpoint(usize::MAX, depth).await?;
            let mut matched = prefix[i - 1];
            while matched > 0 && pattern[i] != pattern[matched] {
                self.checkpoint(usize::MAX, depth).await?;
                matched = prefix[matched - 1];
            }
            if pattern[i] == pattern[matched] {
                matched += 1;
            }
            prefix.push(matched);
        }
        let mut matched = 0usize;
        let mut found = None;
        for (index, ch) in haystack.encode_utf16().enumerate() {
            self.checkpoint(usize::MAX, depth).await?;
            if last && index.saturating_sub(count - 1) > from {
                break;
            }
            if !last && index < from {
                continue;
            }
            while matched > 0 && ch != pattern[matched] {
                self.checkpoint(usize::MAX, depth).await?;
                matched = prefix[matched - 1];
            }
            if ch == pattern[matched] {
                matched += 1;
            }
            if matched == count {
                let start = index + 1 - count;
                if !last {
                    return Ok(V::Num(start as f64));
                }
                found = Some(start);
                matched = prefix[matched - 1];
            }
        }
        Ok(V::Num(found.map_or(-1.0, |i| i as f64)))
    }
    fn method<'a>(
        &'a self,
        receiver: V,
        name: &str,
        args: Vec<V>,
        depth: usize,
    ) -> BoxFuture<'a, R<V>> {
        let name = name.to_owned();
        async move {
            self.step(0, depth)?;
            let first = args.first().cloned().unwrap_or(V::Undefined);
            match receiver {
                V::Num(_) | V::BigInt(_) if name == "toLocaleString" => self.number_locale(&receiver, &args, depth).await,
                V::Num(value) if name == "toFixed" => self.number_to_fixed(value, &first, depth),
                V::Num(value) if name == "toString" => self.number_to_string(value, &first, depth),
                V::Num(value) if matches!(name.as_str(), "toExponential" | "toPrecision") =>
                    self.number_significant(value, &first, name == "toExponential", depth),
                V::Num(value) if name == "valueOf" => Ok(V::Num(value)),
                V::Bool(value) if name == "valueOf" => Ok(V::Bool(value)),
                V::Bool(value) if name == "toString" => self.string(value.to_string()),
                ref sym if realm_surface::symbol_name(sym).is_some() && name == "valueOf" => Ok(receiver),
                ref sym if realm_surface::symbol_name(sym).is_some() && name == "toString" => self.string(format!("Symbol({})",realm_surface::symbol_name(sym).unwrap())),
                V::Object(id) | V::GetterRecord(id) if realm_surface::record_method(&name) => self.record_intrinsic(id,&name,&first),
                V::CollectionIterator(_) | V::Generator(_) if name == realm_surface::SELF => Ok(receiver),
                V::BigInt(big) => self.bigint_method(big, &name, &first, depth),
                V::Date(date) if matches!(name.as_str(), "toLocaleString" | "toLocaleDateString" | "toLocaleTimeString") => self.date_locale(date, &name, &args, depth).await,
                V::Date(date) => self.date_method(date, &name, &args, depth),
                V::Array(id) if name == "toLocaleString" => self.array_locale(id, &args, depth).await,
                V::ScriptError(id) if name == "toString" => self.string(self.error_text(id)?),
                V::ByteCodec(id) if self.uint8_iteration(id, &name, args.first()) => {
                    let mut iteration = array_callbacks::Iteration::uint8(self, id, &name, &args, depth)?;
                    while let Some(args) = iteration.next_args(self, depth).await? {
                        let value = self.call(iteration.callback.clone(), args, depth + 1).await?;
                        if let Some(done) = iteration.accept(self, value, depth)? { return Ok(done); }
                    }
                    iteration.finish(self, depth)
                }
                V::ByteCodec(id) if name == "toSorted" && !matches!(first, V::Undefined) => {
                    let mut iteration = array_callbacks::Iteration::sort_bytes(self, id, first, depth)?;
                    while let Some(args) = iteration.next_args(self, depth).await? {
                        let value = self.call(iteration.callback.clone(), args, depth + 1).await?;
                        iteration.accept(self, value, depth)?;
                    }
                    iteration.finish(self, depth)
                }
                V::ByteCodec(id) if name == "set" && matches!(first, V::Generator(_)) && self.state.lock().unwrap().byte_codecs.is_uint8(id) => {
                    let offset = args.get(1).cloned().unwrap_or(V::Undefined);
                    self.builtin_number(&offset, depth)?;
                    let values = self.call(V::Builtin("Array.from".into()), vec![first], depth).await?;
                    self.codec_method(id, "set", &[values, offset], depth)
                }
                V::ByteCodec(id) if name == "set" && matches!(first, V::Generator(_)) => self.wide_set_generator(id, &args, depth).await,
                V::ByteCodec(id) => self.codec_method(id, &name, &args, depth),
                V::ArrayBuffer(id) if name == "slice" => self.buffer_slice(id, &args, depth),
                V::Url(id) if crate::members::url_method(&name) => Ok(V::Str(Arc::new(self.url_href(id)?))),
                V::SearchParams(id) => self.search_params_call(id, &name, &args, depth),
                V::Array(array_id) => {
                    if let Some(projection) = match name.as_str() {
                        "keys" => Some(collection::Projection::Keys),
                        "values" => Some(collection::Projection::Values),
                        "entries" => Some(collection::Projection::Entries),
                        _ => None,
                    } {
                        return self.array_iterator(array_id, projection, depth);
                    }
                    if name == "splice" {
                        let mut state = self.state.lock().unwrap();
                        let array = &state.arrays[array_id];
                        let old_len = array.len();
                        let range = splice_range(&args, old_len)?;
                        let insert_len = args.len().saturating_sub(2);
                        state.check_array_method(array_id, Some(insert_len as i64 - range.len() as i64))?;
                        let new_len = (old_len - range.len()).checked_add(insert_len)
                            .filter(|len| (*len as f64) <= MAX_SAFE_INTEGER)
                            .ok_or_else(|| fault("limit", "Array length overflow", usize::MAX, true))?;
                        let growth = if new_len > array.capacity() { new_len.saturating_mul(64) } else { 0 };
                        self.admit(&mut state, growth.saturating_add(range.len().saturating_add(insert_len).saturating_mul(64)).saturating_add(32))?;
                        if insert_len != 0 || !range.is_empty() {
                            self.charge_steps(&mut state, 0, depth, (old_len - range.start).saturating_add(insert_len) as u64)?;
                        }
                        let mutation = Mutation::SpliceArray(array_id, range, args.into_iter().skip(2).collect());
                        if insert_len != 0 { self.validate_mutation(&mut state, &mutation)?; }
                        let Mutation::SpliceArray(_, range, replacement) = mutation else { unreachable!() };
                        let array = &mut state.arrays[array_id];
                        array.try_reserve_exact(new_len.saturating_sub(old_len))
                            .map_err(|_| fault("limit", "Array capacity allocation failed", usize::MAX, true))?;
                        let removed = array.splice(range.clone(), replacement).collect();
                        let result = state.arrays.len();
                        if let Some(mask) = state.holes.get_mut(&array_id) {
                            let removed = mask.splice(range, std::iter::repeat_n(false, insert_len)).collect();
                            state.holes.insert(result, removed);
                        }
                        state.arrays.push(removed);
                        return Ok(V::Array(result));
                    }
                    if name == "pop" {
                        let mut s = self.state.lock().unwrap();
                        s.check_array_method(array_id, Some(-1))?;
                        if let Some(mask) = s.holes.get_mut(&array_id) { mask.pop(); }
                        return Ok(s.arrays[array_id].pop().unwrap_or(V::Undefined));
                    }
                    if matches!(name.as_str(), "shift" | "reverse") {
                        let mut state = self.state.lock().unwrap();
                        let len = state.arrays[array_id].len();
                        if len > 1 || name == "shift" { state.check_array_method(array_id, (name == "shift").then_some(-1))?; }
                        self.charge_steps(&mut state, 0, depth, len as u64)?;
                        if let Some(mask) = state.holes.get_mut(&array_id) {
                            if name == "reverse" { mask.reverse(); } else if len != 0 { mask.remove(0); }
                        }
                        let array = &mut state.arrays[array_id];
                        return Ok(if name == "reverse" {
                            array.reverse();
                            V::Array(array_id)
                        } else if array.is_empty() {
                            V::Undefined
                        } else {
                            array.remove(0)
                        });
                    }
                    if name == "at" {
                        let offset = array_offset(&first)?;
                        let state = self.state.lock().unwrap();
                        let items = &state.arrays[array_id];
                        let i = relative_array_index(offset, items.len());
                        return Ok(if i >= 0.0 && i < items.len() as f64 {
                            items[i as usize].clone()
                        } else {
                            V::Undefined
                        });
                    }
                    if matches!(name.as_str(), "fill" | "copyWithin") {
                        let mut state = self.state.lock().unwrap();
                        state.check_array_method(array_id, None)?;
                        let len = state.arrays[array_id].len();
                        let bound = |arg: usize, default: usize| -> R<usize> {
                            match args.get(arg) {
                                None | Some(V::Undefined) => Ok(default),
                                Some(value) => Ok(relative_array_index(array_offset(value)?, len)
                                    .clamp(0.0, len as f64) as usize),
                            }
                        };
                        let start = bound(1, 0)?;
                        let end = bound(2, len)?;
                        if name == "fill" && end > start {
                            self.charge_steps(&mut state, 0, depth, (end - start) as u64)?;
                            self.admit(&mut state, (end - start).saturating_mul(literal_spread::owned_clone_bytes(&first)))?;
                            let mutation = Mutation::FillArray(array_id, start..end, first);
                            self.validate_mutation(&mut state, &mutation)?;
                            let Mutation::FillArray(_, range, value) = mutation else { unreachable!() };
                            if let Some(mask) = state.holes.get_mut(&array_id) { mask[range.clone()].fill(false); }
                            state.arrays[array_id][range].fill(value);
                        } else if name == "copyWithin" {
                            let target = bound(0, 0)?;
                            let count = end.saturating_sub(start).min(len - target);
                            if target != start && count != 0 {
                                self.charge_steps(&mut state, 0, depth, count as u64)?;
                                let bytes = state.arrays[array_id][start..start + count].iter()
                                    .map(literal_spread::owned_clone_bytes).fold(0usize, usize::saturating_add);
                                self.admit(&mut state, bytes)?;
                                let slow = state.holes.get(&array_id).is_some_and(|m| m[start..start+count].contains(&true));
                                // Copy backwards for rightward moves so overlapping reads see the original values.
                                for i in 0..count {
                                    let i = if target > start && target < start+count { count - i - 1 } else { i };
                                    let hole = state.hole(array_id,start+i);
                                    if slow {
                                        let present = !state.hole(array_id,target+i);
                                        if hole && present { state.check_delete("array", array_id, &(target+i).to_string())?; }
                                        if !hole { state.check_write("array", array_id, &(target+i).to_string(), present)?; }
                                    }
                                    if let Some(mask) = state.holes.get_mut(&array_id) { mask[target+i] = hole; }
                                    state.arrays[array_id][target+i] = state.arrays[array_id][start+i].clone();
                                }
                            }
                        }
                        return Ok(V::Array(array_id));
                    }
                    if matches!(name.as_str(), "push" | "unshift") {
                        if args.is_empty() {
                            self.state.lock().unwrap().check_array_method(array_id, Some(0))?;
                            return Ok(V::Num(
                                self.state.lock().unwrap().arrays[array_id].len() as f64,
                            ));
                        }
                        let length = self
                            .mutate(Mutation::ExtendArray(array_id, args, name == "unshift"))?
                            .expect("array extension returns length");
                        return Ok(V::Num(length as f64));
                    }
                    if let Some(method) = array_callbacks::Method::named(&name) {
                        let mut iteration = array_callbacks::Iteration::new(self, method, array_id, args, depth)?;
                        while let Some(args) = iteration.next_args(self, depth).await? {
                            let value = self.call(iteration.callback.clone(), args, depth + 1).await?;
                            if let Some(value) = iteration.accept(self, value, depth)? {
                                return Ok(value);
                            }
                        }
                         return iteration.finish(self, depth);
                    }
                    let mut a = self.array_snapshot(array_id)?;
                    self.reserve(a.len().saturating_mul(64))?;
                    match name.as_str() {
                        "slice" => {
                            let start = index(&first, a.len(), 0)?;
                            let end = index(
                                args.get(1).unwrap_or(&V::Undefined),
                                a.len(),
                                a.len(),
                            )?;
                            let range = start..end.max(start);
                            let mask = self.state.lock().unwrap().holes.get(&array_id).map(|m| m[range.clone()].to_vec()).unwrap_or_default();
                            self.masked_array(a[range].to_vec(), mask)
                        }
                        "includes" | "indexOf" | "lastIndexOf" => {
                            let reverse = name == "lastIndexOf";
                            let len = a.len();
                            let mut found = None;
                            if len != 0 {
                                let start = match args.get(1) {
                                    None if reverse => (len - 1) as f64,
                                    offset => relative_array_index(
                                        array_offset(offset.unwrap_or(&V::Undefined))?,
                                        len,
                                    ),
                                };
                                let count = if reverse {
                                    (start + 1.0).clamp(0.0, len as f64) as usize
                                } else {
                                    len - start.clamp(0.0, len as f64) as usize
                                };
                                for j in 0..count {
                                    self.checkpoint(0, depth).await?;
                                    let i = if reverse { count - j - 1 } else { len - count + j };
                                    if name != "includes" && self.state.lock().unwrap().hole(array_id, i) { continue; }
                                    if equal(&a[i], &first)
                                        || (name == "includes" && matches!((&a[i], &first), (V::Num(a), V::Num(b)) if a.is_nan() && b.is_nan()))
                                    {
                                        found = Some(i);
                                        break;
                                    }
                                }
                            }
                            Ok(if name == "includes" {
                                V::Bool(found.is_some())
                            } else {
                                V::Num(found.map_or(-1.0, |i| i as f64))
                            })
                        }
                        "toReversed" => {
                            for i in 0..a.len() / 2 {
                                self.checkpoint(0, depth).await?;
                                let j = a.len() - i - 1;
                                a.swap(i, j);
                            }
                            self.array(a)
                        }
                        "with" => {
                            let i = relative_array_index(array_offset(&first)?, a.len());
                            if i < 0.0 || i >= a.len() as f64 {
                                return Err(fault("range", "Array index out of bounds", 0, false));
                            }
                            a[i as usize] = args.into_iter().nth(1).unwrap_or(V::Undefined);
                            self.array(a)
                        }
                        "toSpliced" => {
                            if args.is_empty() {
                                return self.array(a);
                            }
                            let range = splice_range(&args, a.len())?;
                            let start = range.start;
                            let omit = range.len();
                            let len = a.len().saturating_sub(omit).saturating_add(args.len().saturating_sub(2));
                            self.reserve(len.saturating_mul(64).saturating_add(32))?;
                            let mut result = Vec::with_capacity(len);
                            for value in a.drain(..start).chain(args.into_iter().skip(2)) {
                                self.checkpoint(0, depth).await?;
                                result.push(value);
                            }
                            for value in a.into_iter().skip(omit) {
                                self.checkpoint(0, depth).await?;
                                result.push(value);
                            }
                            self.array(result)
                        }
                        "join" | "toString" => {
                            let sep = if name == "toString" || matches!(first, V::Undefined) {
                                ",".into()
                            } else {
                                self.text(&first)?
                            };
                            let mut out = String::new();
                            self.append_array_text(&a, &sep, &mut out, depth)?;
                            self.string(out)
                        }
                        "concat" => {
                            let mut mask = self.state.lock().unwrap().holes.get(&array_id).cloned().unwrap_or_default();
                            let mut out = a.clone();
                            for v in args {
                                self.step(0, depth)?;
                                if let V::Array(id) = v {
                                    let a = self.array_snapshot(id)?;
                                    self.reserve(a.len().saturating_mul(64))?;
                                    if let Some(other) = self.state.lock().unwrap().holes.get(&id) {
                                        mask.resize(out.len(), false);
                                        mask.extend_from_slice(other);
                                    }
                                    out.extend(a.iter().cloned());
                                } else {
                                    self.reserve(64)?;
                                    out.push(v);
                                }
                            }
                            if !mask.is_empty() { mask.resize(out.len(), false); }
                            self.masked_array(out, mask)
                        }
                        "flat" => {
                            let levels = if matches!(first, V::Undefined) { 1 } else {
                                array_offset(&first)?.clamp(0.0, self.limits.max_depth as f64) as usize
                            };
                            self.reserve(64)?;
                            let mut stack = vec![(levels, array_id, a.into_iter().enumerate())];
                            let mut out = Vec::new();
                            while let Some((levels, source, items)) = stack.last_mut() {
                                let levels = *levels;
                                let Some((index, value)) = items.next() else {
                                    stack.pop();
                                    continue;
                                };
                                self.checkpoint(0, depth).await?;
                                if self.state.lock().unwrap().hole(*source, index) { continue; }
                                match value {
                                    V::Array(id) if levels > 0 => {
                                        self.reserve(64)?;
                                        stack.push((levels - 1, id, self.array_snapshot(id)?.into_iter().enumerate()));
                                    }
                                    value => {
                                        self.reserve(64)?;
                                        out.push(value);
                                    }
                                }
                            }
                            self.array(out)
                        }
                        _ => Err(fault(
                            "unsupported",
                            "Unsupported array method",
                            usize::MAX,
                            false,
                        )),
                    }
                }
                ref s if s.units().is_some() && matches!(name.as_str(), "charCodeAt" | "codePointAt" | "at" | "charAt" | "substring" | "substr" | "slice") => self.unit_method(s, &name, &args, depth),
                V::Str16(_) if name == "isWellFormed" => Ok(V::Bool(false)),
                V::Str16(_) if name == "toString" || name == "valueOf" => Ok(receiver),
                V::Str16(_) => Err(utf16::unrepresentable()),
                V::Str(s) => match name.as_str() {
                    // Native strings are valid UTF-8 and cannot contain lone surrogates.
                    "isWellFormed" => Ok(V::Bool(true)),
                    "toWellFormed" => Ok(V::Str(s)),
                    "normalize" => {
                        use unicode_normalization::{char::decompose_compatible, UnicodeNormalization};
                        let form = if matches!(first, V::Undefined) { "NFC".into() } else { self.text(&first)? };
                        if !matches!(form.as_str(), "NFC" | "NFD" | "NFKC" | "NFKD") {
                            return Err(fault("range", "Expected NFC, NFD, NFKC or NFKD", usize::MAX, false));
                        }
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, s.len() as u64)?;
                        // Count the fully expanded compatibility form before allocating the
                        // library's combining-sequence buffer or the result.
                        let mut expanded = 0usize;
                        for ch in s.chars() {
                            decompose_compatible(ch, |_| expanded += 1);
                        }
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth,
                            (expanded as u64).saturating_mul(u64::from(expanded.max(1).ilog2()) + 1))?;
                        self.reserve(expanded.saturating_mul(32))?;
                        let output = match form.as_str() {
                            "NFC" => s.nfc().collect(),
                            "NFD" => s.nfd().collect(),
                            "NFKC" => s.nfkc().collect(),
                            _ => s.nfkd().collect(),
                        };
                        self.string(output)
                    }
                    "search" | "match" => self.regexp_string_match(first, s, name == "search", depth),
                    "matchAll" => self.regexp_match_all(first, s, depth),
                    "indexOf" | "lastIndexOf" => {
                        let needle = self.text(&first)?;
                        self.string_index_of(
                            &s,
                            &needle,
                            args.get(1).unwrap_or(&V::Undefined),
                            name == "lastIndexOf",
                            depth,
                        )
                        .await
                    }
                    "trim" | "trimStart" | "trimEnd" | "trimLeft" | "trimRight" => {
                        let trimmed = match name.as_str() {
                            "trimStart" | "trimLeft" => s.trim_start_matches(js_whitespace),
                            "trimEnd" | "trimRight" => s.trim_end_matches(js_whitespace),
                            _ => s.trim_matches(js_whitespace),
                        };
                        self.reserve(trimmed.len().saturating_add(32))?;
                        self.string(trimmed.to_owned())
                    }
                    "padStart" | "padEnd" => {
                        let target = self.builtin_number(&first, depth)?.trunc().max(0.0) as usize;
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, s.len() as u64)?;
                        let padding = target.saturating_sub(s.encode_utf16().count());
                        if padding == 0 { return Ok(V::Str(s)); }
                        let fill = match args.get(1) {
                            None | Some(V::Undefined) => " ".to_owned(),
                            Some(value) => self.text(value)?,
                        };
                        if fill.is_empty() { return Ok(V::Str(s)); }
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, fill.len() as u64)?;
                        let fill_len = fill.encode_utf16().count();
                        let repetitions = padding / fill_len;
                        let remainder = padding % fill_len;
                        let end = utf16_boundary(&fill, remainder)?;
                        let bytes = s.len().saturating_add(fill.len().saturating_mul(repetitions)).saturating_add(end);
                        self.reserve(bytes.saturating_add(32))?;
                        let mut output = String::with_capacity(bytes);
                        if name == "padEnd" { output.push_str(&s); }
                        for _ in 0..repetitions {
                            self.checkpoint(0, depth).await?;
                            output.push_str(&fill);
                        }
                        output.push_str(&fill[..end]);
                        if name == "padStart" { output.push_str(&s); }
                        self.string(output)
                    }
                    "toString" | "valueOf" => Ok(V::Str(s)),
                    "localeCompare" => self.locale_compare(&s, &args, depth),
                    "toLowerCase" | "toLocaleLowerCase" => {
                        self.reserve(s.len().saturating_mul(3))?;
                        self.string(s.to_lowercase())
                    }
                    "toUpperCase" | "toLocaleUpperCase" => {
                        self.reserve(s.len().saturating_mul(3))?;
                        self.string(s.to_uppercase())
                    }
                    "repeat" => {
                        let count = self.builtin_number(&first, depth)?;
                        if !count.is_finite() || count < 0.0 {
                            return Err(fault("range", "String.repeat expects a finite non-negative count", usize::MAX, false));
                        }
                        let n = count.trunc() as usize;
                        let bytes = s.len().checked_mul(n).ok_or_else(|| {
                            fault("limit", "repeat size overflow", usize::MAX, true)
                        })?;
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, n as u64)?;
                        self.reserve(bytes)?;
                        self.string(s.repeat(n))
                    }
                    "includes" | "startsWith" | "endsWith" => {
                        if matches!(first, V::RegExp(_)) {
                            return Err(fault("type", "String search does not accept RegExp here", usize::MAX, false));
                        }
                        let needle = self.text(&first)?;
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth,
                            s.len().saturating_add(needle.len()) as u64)?;
                        let position = match args.get(1) {
                            None | Some(V::Undefined) if name == "endsWith" => usize::MAX,
                            value => self.builtin_number(value.unwrap_or(&V::Undefined), depth)?.trunc() as usize,
                        };
                        let mut units = 0;
                        let mut boundary = s.len();
                        for (offset, ch) in s.char_indices() {
                            if units >= position { boundary = offset; break; }
                            units += ch.len_utf16();
                        }
                        if units > position && name != "includes" { return Ok(V::Bool(needle.is_empty())); }
                        Ok(V::Bool(match name.as_str() {
                            "includes" => s[boundary..].contains(&needle),
                            "startsWith" => s[boundary..].starts_with(&needle),
                            _ => s[..boundary].ends_with(&needle),
                        }))
                    }
                    "concat" => {
                        if args.is_empty() {
                            return Ok(V::Str(s));
                        }
                        self.reserve(s.len())?;
                        let mut output = s.as_str().to_owned();
                        for arg in &args {
                            self.checkpoint(0, depth).await?;
                            let text = self.text(arg)?;
                            self.reserve(text.len())?;
                            output.push_str(&text);
                        }
                        self.string(output)
                    }
                    "split" => {
                        // At most one match per boundary; each result is metered separately.
                        let limit = integer_option(args.get(1), s.len() + 1)?.min(s.len() + 1);
                        if limit == 0 { return self.array(Vec::new()); }
                        if matches!(first, V::Undefined) {
                            return self.array(vec![V::Str(s)]);
                        }
                        if let V::RegExp(id) = first {
                            return self.regexp_split(id, s, limit, depth).await;
                        }
                        let sep = self.text(&first)?;
                        let mut out = Vec::new();
                        if sep.is_empty() {
                            for unit in s.encode_utf16().take(limit) {
                                self.step(0, depth)?;
                                self.reserve(64)?;
                                out.push(self.unit_string([unit].into_iter(), 1)?);
                            }
                        } else {
                            for piece in s.split(&sep).take(limit) {
                                self.step(0, depth)?;
                                self.reserve(64)?;
                                out.push(self.string(piece.into())?);
                            }
                        }
                        self.array(out)
                    }
                    "replace" | "replaceAll" => {
                        let replacement = args.get(1).unwrap_or(&V::Undefined);
                        if regex::replacement_callable(replacement) {
                            let all = name == "replaceAll";
                            let iteration = if let V::RegExp(id) = first {
                                self.regexp_replacement(id, s.clone(), replacement, all, depth)?
                            } else { self.literal_replacement(s.clone(), &first, replacement, all, depth)? };
                            let Some(mut iteration) = iteration else { return Ok(V::Str(s)); };
                            loop {
                                let args = iteration.next_args(self)?;
                                let value = self.call(iteration.callback.clone(), args, depth + 1).await?;
                                if let Some(result) = iteration.accept(self, value, depth)? { return Ok(result); }
                            }
                        }
                        if let V::RegExp(id) = first {
                            return self.regexp_replace(id, s, replacement, name == "replaceAll", depth);
                        }
                        let count = if name == "replace" { 1 } else { usize::MAX };
                        let needle = self.text(&first)?;
                        let replacement = self.text(args.get(1).unwrap_or(&V::Undefined))?;
                        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, (s.len().saturating_add(needle.len())) as u64)?;
                        let mut out = String::new();
                        let append = |out: &mut String, text: &str| -> R<()> {
                            self.reserve(text.len())?;
                            out.push_str(text);
                            Ok(())
                        };
                        let mut previous = 0;
                        for (at, matched) in s.match_indices(needle.as_str()).take(count) {
                            self.checkpoint(0, depth).await?;
                            append(&mut out, &s[previous..at])?;
                            previous = at + matched.len();
                            self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, replacement.len() as u64)?;
                            let mut rest = replacement.as_str();
                            while let Some(dollar) = rest.find('$') {
                                append(&mut out, &rest[..dollar])?;
                                rest = &rest[dollar + 1..];
                                let substitution = match rest.as_bytes().first() {
                                    Some(b'$') => "$",
                                    Some(b'&') => matched,
                                    Some(b'`') => &s[..at],
                                    Some(b'\'') => &s[previous..],
                                    _ => {
                                        append(&mut out, "$")?;
                                        continue;
                                    }
                                };
                                append(&mut out, substitution)?;
                                rest = &rest[1..];
                            }
                            append(&mut out, rest)?;
                        }
                        append(&mut out, &s[previous..])?;
                        self.string(out)
                    }
                    _ => Err(fault(
                        "unsupported",
                        "Unsupported string method",
                        usize::MAX,
                        false,
                    )),
                },
                _ => Err(fault("type", "Invalid method receiver", usize::MAX, false)),
            }
        }
        .boxed()
    }
}

fn skips_assignment(op: &str, old: &V) -> bool {
    match op {
        "&&=" => !old.truthy(),
        "||=" => old.truthy(),
        "??=" => !matches!(old, V::Null | V::Undefined),
        _ => false,
    }
}
// First pass admits each DOM node, decoded string/key and map/vector capacity
// before serde_json is permitted to materialize any Value collection.
fn json_error<E: serde::de::Error>(engine: &Engine, error: Fault) -> E {
    if error.fatal {
        let mut state = engine.state.lock().unwrap();
        if state.fatal.is_none() {
            state.fatal = Some(error.clone());
        }
        engine.local.store(true, Ordering::Relaxed);
    }
    E::custom(error)
}
struct JsonSeed<'a> {
    engine: &'a Engine,
    depth: usize,
    key: bool,
}
impl<'de> serde::de::DeserializeSeed<'de> for JsonSeed<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<(), D::Error> {
        self.engine
            .step(usize::MAX, self.depth)
            .map_err(|error| json_error(self.engine, error))?;
        self.engine
            .reserve(if self.key { 512 } else { 64 })
            .map_err(|error| json_error(self.engine, error))?;
        if self.key {
            deserializer.deserialize_str(self)
        } else {
            deserializer.deserialize_any(self)
        }
    }
}
impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}
impl<'de> serde::de::Visitor<'de> for JsonSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("bounded JSON data")
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E: serde::de::Error>(self, n: i64) -> Result<(), E> {
        if n.unsigned_abs() > 9_007_199_254_740_991 {
            Err(E::custom(
                "Unsafe integer JSON value; use strings for large IDs",
            ))
        } else {
            Ok(())
        }
    }
    fn visit_u64<E: serde::de::Error>(self, n: u64) -> Result<(), E> {
        if n > 9_007_199_254_740_991 {
            Err(E::custom(
                "Unsafe integer JSON value; use strings for large IDs",
            ))
        } else {
            Ok(())
        }
    }
    fn visit_f64<E: serde::de::Error>(self, n: f64) -> Result<(), E> {
        if !n.is_finite() || (n.fract() == 0.0 && n.abs() > MAX_SAFE_INTEGER) {
            Err(E::custom("Nonfinite or unsafe integer JSON number"))
        } else {
            Ok(())
        }
    }
    fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<(), E> {
        if self.key && blocked(s) {
            return Err(E::custom("Prototype keys are forbidden"));
        }
        self.engine
            .reserve(s.len().saturating_mul(4).saturating_add(32))
            .map_err(|error| json_error(self.engine, error))
    }
    fn visit_borrowed_str<E: serde::de::Error>(self, s: &'de str) -> Result<(), E> {
        self.visit_str(s)
    }
    fn visit_string<E: serde::de::Error>(self, s: String) -> Result<(), E> {
        self.visit_str(&s)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.engine
            .reserve(64)
            .map_err(|error| json_error(self.engine, error))?;
        while seq
            .next_element_seed(JsonSeed {
                engine: self.engine,
                depth: self.depth + 1,
                key: false,
            })?
            .is_some()
        {}
        Ok(())
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.engine
            .reserve(1024)
            .map_err(|error| json_error(self.engine, error))?;
        while map
            .next_key_seed(JsonSeed {
                engine: self.engine,
                depth: self.depth + 1,
                key: true,
            })?
            .is_some()
        {
            map.next_value_seed(JsonSeed {
                engine: self.engine,
                depth: self.depth + 1,
                key: false,
            })?;
        }
        Ok(())
    }
}
fn validate_graph(
    engine: &Engine,
    state: &State,
    value: &V,
    mutation: Option<&Mutation>,
    depth: usize,
    used: &mut u64,
) -> R<()> {
    let mut path = Vec::new();
    let mut pending = vec![(value.clone(), depth)];
    let mut visited = std::collections::BTreeSet::new();
    let base = depth;
    while let Some((current, depth)) = pending.pop() {
        let value = &current;
        path.truncate(depth - base);
        *used = used.saturating_add(1);
        if engine.external.load(Ordering::Relaxed) || engine.local.load(Ordering::Relaxed) {
            return Err(fault("cancelled", "Execution cancelled", usize::MAX, true));
        }
        if engine.deadline.is_some_and(|end| Instant::now() >= end) {
            return Err(fault(
                "timeout",
                "Execution wall-clock limit exceeded",
                0,
                true,
            ));
        }
        let restricted_depth = engine.limits.max_depth < VALUE_DEPTH && depth >= engine.limits.max_depth;
        if restricted_depth
            || engine.limits.max_steps.is_some_and(|max| state.steps.saturating_add(*used) > max)
        {
            return Err(fault(
                "limit",
                if restricted_depth { "Data graph too deep; flatten nested values" } else { "Data walk exceeds host step policy" },
                usize::MAX,
                true,
            ));
        }
        let identity = match value {
            V::Array(id) => (1, *id),
            V::Object(id) | V::GetterRecord(id) => (2, *id),
            V::Collection(id) => (3, *id),
            V::ScriptError(id) => (4, *id),
            V::CollectionIterator(id) => {
                let target = collection::cursor_target(state, *id)?;
                pending.push((target, depth));
                continue;
            }
            V::Method(receiver, _) if matches!(receiver.as_ref(), V::Collection(_) | V::CollectionIterator(_) | V::ScriptError(_)) => {
                pending.push(((**receiver).clone(), depth));
                continue;
            }
            _ => continue,
        };
        if path.contains(&identity) {
            return Err(fault(
                "security",
                "Cyclic container insertion is unsupported",
                usize::MAX,
                false,
            ));
        }
        // A shared subtree can appear exponentially often in a small DAG.
        // Check active ancestors first, then skip already validated branches.
        if !visited.insert((identity, if engine.limits.max_depth < VALUE_DEPTH { depth } else { 0 })) {
            continue;
        }
        path.push(identity);
        let mut push = |child: &V| -> R<()> {
            if pending.len() >= engine.limits.allocation_limit() / std::mem::size_of::<(V, usize)>() {
                return Err(fault("limit", "Data graph worklist too large", usize::MAX, true));
            }
            pending.push((child.clone(), depth + 1));
            Ok(())
        };
        match value {
            V::ScriptError(id) => {
                let entry = &state.script_errors[*id];
                if let Some(v) = &entry.cause { push(v)?; }
                if let Some(id) = entry.errors { push(&V::Array(id))?; }
            }
            V::Array(id) => {
                for (index, v) in state.arrays[*id].iter().enumerate() {
                    let v = match mutation {
                        Some(Mutation::Array(target, i, replacement))
                            if target == id && *i == index =>
                        {
                            replacement
                        }
                        Some(Mutation::FillArray(target, range, replacement))
                            if target == id && range.contains(&index) => replacement,
                        Some(Mutation::SpliceArray(target, range, _))
                            if target == id && range.contains(&index) => continue,
                        _ => v,
                    };
                    push(v)?;
                }
                if let Some(Mutation::Array(target, index, value)) = mutation {
                    if target == id && *index >= state.arrays[*id].len() {
                        push(value)?;
                    }
                }
                if let Some(Mutation::ExtendArray(target, items, _) | Mutation::SpliceArray(target, _, items)) = mutation {
                    if target == id {
                        for value in items {
                            push(value)?;
                        }
                    }
                }
            }
            V::Object(id) | V::GetterRecord(id) => {
                let replacement = match mutation {
                    Some(Mutation::Object(target, key, value)) if target == id => {
                        Some((key, value))
                    }
                    _ => None,
                };
                for (key, v) in &state.objects[*id] {
                    let v = replacement.filter(|(k, _)| *k == key).map_or(v, |(_, v)| v);
                    push(v)?;
                }
                if let Some((key, v)) = replacement {
                    if !state.objects[*id].contains_key(key) {
                        push(v)?;
                    }
                }
            }
            V::Collection(id) => {
                state.collections.visit_edges(*id, mutation, |v| {
                    push(v.unwrap_or(&V::Undefined))
                })?;
            }
            _ => {}
        }
    }
    Ok(())
}
fn clip(s: &mut String, limit: usize) -> bool {
    if s.len() <= limit {
        return false;
    }
    let mut end = limit;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    true
}

pub(crate) fn saved_input<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
    json_reviver::parse_tree(raw.get(), None).map_err(serde::de::Error::custom)
}
fn equal(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::IteratorSymbol, V::IteratorSymbol) | (V::AsyncIteratorSymbol, V::AsyncIteratorSymbol) => true,
        (V::ToPrimitiveSymbol,V::ToPrimitiveSymbol) | (V::ToStringTagSymbol,V::ToStringTagSymbol) => true,
        (V::Builtin(a), V::Builtin(b)) => a == b,
        (V::Undefined, V::Undefined) | (V::Null, V::Null) => true,
        (V::Bool(a), V::Bool(b)) => a == b,
        (V::Num(a), V::Num(b)) => a == b,
        (V::BigInt(a), V::BigInt(b)) => a == b,
        (V::Str(a), V::Str(b)) => a == b,
        (V::Str16(a), V::Str16(b)) => a == b,
        (V::Array(a), V::Array(b)) => a == b,
        (V::Object(a), V::Object(b)) => a == b,
        (V::Function(_, _, a), V::Function(_, _, b)) => a == b,
        (V::GetterRecord(a), V::GetterRecord(b)) => a == b,
        (V::Promise(a), V::Promise(b)) => a == b,
        (V::Resolver { slot: a, reject: ar }, V::Resolver { slot: b, reject: br }) => a == b && ar == br,
        (V::Generator(a), V::Generator(b)) => a == b,
        (V::RegExp(a), V::RegExp(b)) => a == b,
        (V::Date(a), V::Date(b)) => a == b,
        (V::ScriptError(a), V::ScriptError(b)) => a == b,
        (V::ByteCodec(a), V::ByteCodec(b)) => a == b,
        (V::ArrayBuffer(a), V::ArrayBuffer(b)) => a == b,
        (V::Url(a), V::Url(b)) => a == b,
        (V::SearchParams(a), V::SearchParams(b)) => a == b,
        (V::Collection(a), V::Collection(b)) => a == b,
        (V::CollectionIterator(a), V::CollectionIterator(b)) => a == b,
        _ => false,
    }
}
fn integer_option(v: Option<&V>, default: usize) -> R<usize> {
    match v {
        None | Some(V::Undefined) => Ok(default),
        Some(V::Num(n))
            if n.is_finite()
                && *n >= 0.0
                && n.fract() == 0.0
                && *n < (usize::MAX as f64) =>
        {
            Ok(*n as usize)
        }
        _ => Err(fault(
            "type",
            "Expected bounded nonnegative integer",
            usize::MAX,
            false,
        )),
    }
}
fn index(v: &V, len: usize, default: usize) -> R<usize> {
    if matches!(v, V::Undefined) {
        return Ok(default);
    }
    let n = v.number()?;
    if !n.is_finite() {
        return Err(fault(
            "type",
            "Slice index must be finite",
            usize::MAX,
            false,
        ));
    }
    Ok(if n < 0.0 {
        (len as f64 + n.trunc()).max(0.0) as usize
    } else {
        (n.trunc() as usize).min(len)
    })
}
fn array_offset(value: &V) -> R<f64> {
    let value = if matches!(value, V::Undefined) { 0.0 } else { value.number()? };
    Ok(if value.is_nan() { 0.0 } else { value.trunc() })
}

fn utf16_boundary(text: &str, position: usize) -> R<usize> {
    let mut units = 0;
    for (offset, ch) in text.char_indices() {
        if units == position { return Ok(offset); }
        units += ch.len_utf16();
        if units > position { return Err(fault("range", "SillyScript strings cannot represent a lone surrogate", usize::MAX, false)); }
    }
    Ok(text.len())
}

fn js_whitespace(ch: char) -> bool {
    matches!(ch, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

impl Engine {
    // BigInt comparisons are handled by bigint_binary before this point. Do not
    // coerce two strings to numbers, even if they contain numeric text.
    fn loose_equal(&self, a: &V, b: &V) -> R<bool> {
        match (a, b) {
            (V::Null | V::Undefined, V::Null | V::Undefined) => Ok(true),
            (V::Str(_) | V::Str16(_), V::Str(_) | V::Str16(_)) => {
                Ok(a.units().unwrap().eq(b.units().unwrap()))
            }
            (V::Num(_) | V::Bool(_), V::Str(_) | V::Bool(_) | V::Num(_))
            | (V::Str(_), V::Num(_) | V::Bool(_)) => {
                Ok(self.builtin_number(a, 0)? == self.builtin_number(b, 0)?)
            }
            (V::Array(_) | V::Object(_), V::Str(_) | V::Bool(_) | V::Num(_)) => {
                self.loose_equal(&self.string(self.text(a)?)?, b)
            }
            (V::Str(_) | V::Bool(_) | V::Num(_), V::Array(_) | V::Object(_)) => {
                self.loose_equal(a, &self.string(self.text(b)?)?)
            }
            _ => Ok(equal(a, b)),
        }
    }

    fn builtin_number(&self, value: &V, depth: usize) -> R<f64> {
        match value {
            V::Undefined => Ok(f64::NAN),
            V::Str(text) => {
                self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
                let text = text.trim_matches(js_whitespace);
                if text.is_empty() { return Ok(0.0); }
                match text {
                    "Infinity" | "+Infinity" => return Ok(f64::INFINITY),
                    "-Infinity" => return Ok(f64::NEG_INFINITY),
                    _ => {}
                }
                let radix = match text.get(..2) {
                    Some("0x" | "0X") => Some(16),
                    Some("0o" | "0O") => Some(8),
                    Some("0b" | "0B") => Some(2),
                    _ => None,
                };
                if let Some(radix) = radix {
                    return Ok(if text.len() == 2 { f64::NAN } else {
                        text[2..].chars().try_fold(0.0, |value, ch| {
                            ch.to_digit(radix).map(|digit| value * f64::from(radix) + f64::from(digit))
                        }).unwrap_or(f64::NAN)
                    });
                }
                let sign = usize::from(text.starts_with(['+', '-']));
                Ok(if decimal_prefix_end(text, sign) == Some(text.len()) {
                    text.parse().unwrap_or(f64::NAN)
                } else { f64::NAN })
            }
            _ => value.number(),
        }
    }
}

fn parse_number_prefix(input: &str, radix: Option<i32>) -> f64 {
    let input = input.trim_start_matches(js_whitespace);
    let sign = usize::from(input.starts_with(['+', '-']));
    let unsigned = &input[sign..];
    if let Some(mut radix) = radix {
        let hex = unsigned.starts_with("0x") || unsigned.starts_with("0X");
        let digits = if hex && matches!(radix, 0 | 16) {
            radix = 16;
            &unsigned[2..]
        } else {
            if radix == 0 { radix = 10; }
            unsigned
        };
        if !(2..=36).contains(&radix) { return f64::NAN; }
        let mut digits = digits.chars().map_while(|ch| ch.to_digit(radix as u32));
        let Some(first) = digits.next() else { return f64::NAN; };
        let value = digits.fold(first as f64, |acc, digit| acc * radix as f64 + digit as f64);
        return if input.starts_with('-') { -value } else { value };
    }
    if unsigned.starts_with("Infinity") {
        return if input.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    decimal_prefix_end(input, sign).and_then(|end| input[..end].parse().ok()).unwrap_or(f64::NAN)
}

fn decimal_prefix_end(input: &str, sign: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let decimal = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_digit) { at += 1; }
        at
    };
    let mut end = decimal(sign);
    let mut digits = end - sign;
    if bytes.get(end) == Some(&b'.') {
        let fraction = end + 1;
        end = decimal(fraction);
        digits += end - fraction;
    }
    if digits == 0 { return None; }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let exponent = end + 1;
        let start = exponent + usize::from(matches!(bytes.get(exponent), Some(b'+' | b'-')));
        let candidate = decimal(start);
        if candidate != start { end = candidate; }
    }
    Some(end)
}

fn relative_array_index(offset: f64, len: usize) -> f64 {
    if offset < 0.0 { len as f64 + offset } else { offset }
}

fn splice_range(args: &[V], len: usize) -> R<std::ops::Range<usize>> {
    let Some(first) = args.first() else { return Ok(0..0); };
    let start = relative_array_index(array_offset(first)?, len).clamp(0.0, len as f64) as usize;
    let remaining = len - start;
    let omit = match args.get(1) {
        None => remaining,
        Some(value) => array_offset(value)?.clamp(0.0, remaining as f64) as usize,
    };
    Ok(start..start + omit)
}
fn bounded_json(value: &impl Serialize, limit: usize) -> Result<Vec<u8>, ()> {
    bounded_json_indent(value, limit, "")
}

fn bounded_json_indent(value: &impl Serialize, limit: usize, indent: &str) -> Result<Vec<u8>, ()> {
    struct Writer {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl std::io::Write for Writer {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if b.len() > self.limit.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other("JSON length limit"));
            }
            self.bytes.extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Writer {
        bytes: Vec::new(),
        limit,
    };
    if indent.is_empty() {
        serde_json::to_writer(&mut writer, value).map_err(|_| ())?;
    } else {
        let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
        value.serialize(&mut serde_json::Serializer::with_formatter(&mut writer, formatter)).map_err(|_| ())?;
    }
    Ok(writer.bytes)
}

pub(crate) async fn execute(
    code: &str,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
) -> ExecutionResult {
    execute_with_input(code, None, host, limits, cancel).await
}

pub(crate) async fn execute_with_input(
    code: &str,
    input: Option<&Value>,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
) -> ExecutionResult {
    execute_inner(ProgramInput::Source(code), input, host, limits, cancel, None, None).await
}

pub(crate) enum ProgramInput<'a> { Source(&'a str), Compiled(&'a CompiledProgram) }

pub(crate) async fn execute_program(program: &CompiledProgram, input: Option<&Value>, host: Arc<dyn ToolHost>, limits: Limits, cancel: Arc<AtomicBool>) -> ExecutionResult {
    execute_inner(ProgramInput::Compiled(program), input, host, limits, cancel, None, None).await
}

pub(crate) use checkpoint::{resume, start, validate_checkpoint};

async fn execute_inner(
    program: ProgramInput<'_>,
    input: Option<&Value>,
    host: Arc<dyn ToolHost>,
    mut limits: Limits,
    cancel: Arc<AtomicBool>,
    saved: Option<checkpoint::Snapshot>,
    suspended: Option<(&mut Option<Vec<u8>>, &Value, &PauseHandle)>,
) -> ExecutionResult {
    let mut result = ExecutionResult {
        ok: false,
        value: Value::Null,
        error: None,
        logs: Vec::new(),
        tool_calls: Vec::new(),
        truncated: false,
        warnings: Vec::new(),
    };
    let code = match program { ProgramInput::Source(s) => s, ProgramInput::Compiled(p) => p.source() };
    if cancel.load(Ordering::Relaxed) {
        result.error = Some(lower::diagnostic(
            code,
            0,
            "cancelled",
            "Execution cancelled",
        ));
        return result;
    }
    let start = Instant::now();
    if let Some(snapshot) = &saved { snapshot.retain_legacy_policy(&mut limits); }
    let owned;
    let program = match program {
        ProgramInput::Compiled(p) => p,
        ProgramInput::Source(s) => match lower::parse(s, &limits) {
            Ok(p) => { owned = p; &owned }
            Err(e) => { result.error = Some(e); return result; }
        },
    };
    let body = &program.body;
    let preflight_bytes = match program.preflight(&limits) {
        Ok(n) => n,
        Err(e) => { result.error = Some(e); return result; }
    };
    if limits.concurrency == 0 || limits.max_depth == 0 {
        result.error = Some(lower::diagnostic(
            code,
            0,
            "limit",
            "Concurrency and depth must be positive",
        ));
        return result;
    }
    let catalog = host.catalog();
    let mut paths = std::collections::BTreeSet::new();
    for descriptor in &catalog {
        if descriptor.path.split('.').any(|part| {
            part.is_empty()
                || blocked(part)
                || !part.bytes().all(|b| matches!(b, b'_' | b'$' | b'-') || b.is_ascii_alphanumeric())
        }) || !paths.insert(descriptor.path.as_str())
        {
            result.error = Some(lower::diagnostic(
                code,
                0,
                "catalog",
                "Catalog contains duplicate or invalid tool-expression paths",
            ));
            return result;
        }
    }
    drop(paths);
    let catalog_bytes = catalog.iter().try_fold(0usize, |n, d| {
        n.checked_add(d.path.len())?
            .checked_add(d.description.len())?
            .checked_add(d.signature.len())?
            .checked_add(128)
    });
    if catalog_bytes.is_none_or(|n| {
        n.saturating_add(code.len().saturating_mul(64))
            .saturating_add(preflight_bytes)
            > limits.allocation_limit()
    }) {
        result.error = Some(lower::diagnostic(
            code,
            0,
            "limit",
            "Catalog exceeds data allocation limit",
        ));
        return result;
    }
    let mut next = 0;
    let mut frames = None;
    let run_id = suspended.is_some().then(|| {
        saved.as_ref().and_then(|saved| saved.run_id).unwrap_or_else(uuid::Uuid::new_v4)
    });
    let raw_reasons = saved.as_ref().is_none_or(checkpoint::Snapshot::raw_reasons);
    let (state, host_workers) = if let Some(mut saved) = saved {
        if !saved.compatible(&catalog, &limits, body, &program.getters, &program.methods, &program.classes) {
            result.error = Some(lower::diagnostic(
                code,
                0,
                "checkpoint",
                "Checkpoint does not match this runtime, catalog or limits",
            ));
            return result;
        }
        next = saved.next;
        frames = saved.frames.take();
        limits.wall_clock = limits.wall_clock.into_iter().chain(saved.limits.wall_clock).min();
        limits.max_steps = limits.max_steps.or(saved.limits.max_steps);
        limits.max_data_bytes = limits.max_data_bytes.or(saved.limits.max_data_bytes);
        saved.restore()
    } else {
        (State {
            instances: Default::default(),
            fatal: None,
            function_ids: 0,
            byte_codecs: byte_codec::Heap::default(),
            arrays: Vec::new(),
            holes: Default::default(),
            template_sites: Default::default(),
            integrity: Default::default(),
            attributes: Default::default(),
            prototypes: Default::default(),
            null_prototypes: Default::default(),
            objects: Vec::new(),
            getters: Default::default(),
            iterator_methods: Default::default(),
            symbol_records: Default::default(),
            literal_order: Default::default(),
            async_iterator_methods: Default::default(),
            caught_errors: std::collections::BTreeSet::new(),
            script_errors: Vec::new(),
            envs: vec![Env {
                parent: None,
                vars: BTreeMap::new(),
            }],
            steps: 0,
            yield_at: 128,
            allocated: catalog_bytes.unwrap() + code.len().saturating_mul(64) + preflight_bytes,
            logs: Vec::new(),
            log_bytes: 0,
            console: Default::default(),
            records: Vec::new(),
            promises: Vec::new(),
            generators: Vec::new(),
            generator_pull_tails: BTreeMap::new(),
            running_generators: 0,
            regex: regex::Heap::default(),
            date_updates: BTreeMap::new(),
            rng: None,
            urls: web_url::Heap::default(),
            search_params: web_url::ParamsHeap::default(),
            headers: Default::default(),
            collections: collection::Heap::default(),
            collection_iterators: Vec::new(),
            pending_host_calls: BTreeMap::new(),
            jobs: BTreeMap::new(),
            tasks: Vec::new(),
            aborts: Vec::new(),
            truncated: false,
        }, Vec::new())
    };
    let state = Arc::new(Mutex::new(state));
    if let Some((_, _, pause)) = &suspended {
        *pause.observer.0.lock().unwrap() = Arc::downgrade(&state);
    }
    let deadline = limits.wall_clock.map(|budget| start.checked_add(budget).unwrap_or(start));
    let engine = Engine {
        sync_turn: false,
        raw_reasons,
        class_defs: program.classes.clone(),
        computed_methods: program.methods.clone(),
        source: program.source.clone(),
        state: state.clone(),
        host,
        catalog: Arc::new(catalog),
        semaphore: Arc::new(Semaphore::new(limits.concurrency.min(4096))),
        limits: Arc::new(limits),
        local: Arc::new(AtomicBool::new(false)),
        external: cancel,
        deadline,
        run_id,
        parked: suspended.is_some().then(|| Arc::new(Mutex::new(false))),
    };
    let _guard = ExecutionGuard {
        state: state.clone(),
        cancel: engine.local.clone(),
    };
    engine.restore_host_calls(host_workers);
    let run = async {
        if let Some(input) = input {
            bounded_json(input, MAX_INPUT_BYTES)
                .map_err(|_| fault("limit", "SillyScript input exceeds 16 MiB", 0, true))?;
            let input = engine.import_host_tree(input)?;
            engine.bind(0, "input", input, true)?;
        }
        let flow = if let Some((output, value, pause)) = suspended {
            let flow = continuation::run(&engine, body, next, frames, value, pause, output).await?;
            if output.is_some() {
                return Ok(Value::Null);
            }
            flow
        } else {
            engine.list(body, 0, 0).await?
        };
        finish(&engine, flow)
    };
    fn finish(engine: &Engine, flow: Flow) -> R<Value> {
        let v = match flow {
            Flow::Return(v) | Flow::Next(v) => v,
            _ => {
                return Err(fault(
                    "syntax",
                    "break/continue outside loop",
                    usize::MAX,
                    false,
                ))
            }
        };
        let value = if matches!(v, V::Undefined) {
            Value::Null
        } else {
            engine.export_tree(&v, false, None, "range")?
        };
        if bounded_json(&value, engine.limits.max_output_bytes).is_err() {
            engine.state.lock().unwrap().truncated = true;
            return Err(fault(
                "limit",
                "Retained JSON output limit exceeded",
                0,
                true,
            ));
        }
        Ok(value)
    }
    match engine.wait(run).await {
        Ok(v) => {
            result.ok = true;
            result.value = v;
        }
        Err(e) => result.error = Some(engine.diagnostic(&e)),
    }
    engine.host.execution_finishing();
    // Signal every host before cleanup. No spawned interpreter or tool future is detached.
    engine.local.store(true, Ordering::Relaxed);
    let parked = engine.parked.as_ref().is_some_and(|park| *park.lock().unwrap());
    let cleanup_deadline = tokio::time::Instant::now()
        + engine.limits.cleanup_timeout.min(Duration::from_secs(5));
    let cancel_remote = async {
        if parked {
            return;
        }
        let accepted = {
            let state = state.lock().unwrap();
            state.pending_host_calls.values().filter_map(|call| match call {
                PendingHostCall::Observe { record, handle } => {
                    Some((state.records[*record].path.clone(), handle.clone()))
                }
                PendingHostCall::Queued { .. } | PendingHostCall::Replay { .. } => None,
            }).collect::<Vec<_>>()
        };
        use futures::StreamExt;
        let host = &engine.host;
        let requests = futures::stream::iter(accepted).for_each_concurrent(
            engine.limits.concurrency.clamp(1, 4096),
            |(path, handle)| async move { host.cancel_durable_call(&path, &handle).await },
        );
        let _ = tokio::time::timeout_at(cleanup_deadline, requests).await;
    };
    let join_local = async {
        loop {
            let tasks = std::mem::take(&mut state.lock().unwrap().tasks);
            if tasks.is_empty() {
                break;
            }
            for mut task in tasks {
                if parked {
                    task.abort();
                    let _ = task.await;
                } else if tokio::time::timeout_at(cleanup_deadline, &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                    let _ = task.await;
                }
            }
        }
    };
    tokio::join!(biased; cancel_remote, join_local);
    let mut s = state.lock().unwrap();
    for r in &mut s.records {
        if r.status == "running" {
            r.status = "interrupted".into();
            r.error = Some("Execution finished before call completed".into());
        }
    }
    result.logs = std::mem::take(&mut s.logs);
    result.tool_calls = std::mem::take(&mut s.records);
    result.truncated = s.truncated;
    // Bound retained call payloads separately from the returned JSON value. Keep all
    // call identities/statuses even if their input/error details must be elided.
    let value_bytes = bounded_json(&result.value, engine.limits.max_output_bytes)
        .map_or(0, |bytes| bytes.len());
    let mut retained = engine.limits.max_output_bytes.saturating_sub(value_bytes);
    for record in &mut result.tool_calls {
        if let Ok(bytes) = bounded_json(&record.input, retained) {
            retained -= bytes.len();
        } else {
            record.input = Value::Null;
            result.truncated = true;
        }
        if let Some(error) = &mut record.error {
            if clip(error, retained.min(4096)) {
                result.truncated = true;
            }
            retained = retained.saturating_sub(error.len());
        }
    }
    if let Some(error) = &mut result.error {
        if clip(&mut error.message, engine.limits.max_output_bytes.min(4096)) {
            result.truncated = true;
        }
    }
    if result.truncated {
        result.warnings.push(
            "Some output, logs or call details were truncated by retention limits".into(),
        );
    }
    result
}

impl Engine {
    fn tool(&self, path: String, args: Vec<V>) -> R<V> {
        if self.sync_turn { return Err(fault("unsupported", "Synchronous generator calls cannot dispatch tools", 0, false)); }
        if args.len() > 1 {
            return Err(fault(
                "type",
                "Tools accept exactly one JSON argument",
                usize::MAX,
                false,
            ));
        }
        let fallback = self.object(BTreeMap::new())?;
        let input = self.json(args.first().unwrap_or(&fallback), 0)?;
        self.charge_json_clone(&input, 0)?;
        self.reserve(path.len() + 256)?;
        let index = {
            let mut s = self.state.lock().unwrap();
            if s.records.len() >= self.limits.max_calls {
                self.local.store(true, Ordering::Relaxed);
                return Err(fault("limit", "Tool call limit exceeded", usize::MAX, true));
            }
            let index = s.records.len();
            s.records.push(CallRecord {
                id: format!("call_{}", index + 1),
                path,
                input,
                status: "running".into(),
                error: None,
            });
            index
        };
        let (id, tx) = self.promise_slot()?;
        let mut state = self.state.lock().unwrap();
        if self.parked.is_some() {
            state.pending_host_calls.insert(id, PendingHostCall::Queued { record: index });
        }
        self.spawn_first_dispatch(&mut state, id, index, tx);
        Ok(V::Promise(id))
    }

    fn with_dispatch_gate<T>(&self, work: impl FnOnce() -> R<T>) -> R<T> {
        let park = self.parked.as_ref().map(|park| park.lock().unwrap());
        if park.as_deref().is_some_and(|parked| *parked) {
            return Err(fault("cancelled", "Tool admission interrupted", usize::MAX, true));
        }
        work()
    }

    fn spawn_first_dispatch(&self, state: &mut State, id: usize, index: usize, tx: PromiseSender) {
        let engine = self.clone();
        let task = tokio::spawn(async move {
            let mut durable = false;
            let mut aliases = &[][..];
            let result = async {
                let permit = engine
                    .wait_checked(async {
                        engine.semaphore.clone().acquire_owned().await.map_err(|_| {
                            fault(
                                "cancelled",
                                "Tool admission interrupted",
                                usize::MAX,
                                true,
                            )
                        })
                    }, || engine.with_dispatch_gate(|| engine.step(0, 0)))
                    .await?;
                let (path, input) = engine.with_dispatch_gate(|| {
                    engine.step(0, 0)?;
                    let mut s = engine.state.lock().unwrap();
                    // Remove the queued marker before ANY host hook. Until a
                    // replay slot/handle is published or the promise settles,
                    // the unresolved promise now blocks capture.
                    if engine.parked.is_some() {
                        if !matches!(s.pending_host_calls.get(&id), Some(PendingHostCall::Queued { record }) if *record == index) {
                            return Err(fault("runtime", "Invalid queued tool call", usize::MAX, true));
                        }
                        s.pending_host_calls.remove(&id);
                    }
                    let record = &s.records[index];
                    Ok((record.path.clone(), record.input.clone()))
                })?;
                aliases = engine.host.result_aliases(&path);
                if engine.run_id.is_some() && engine.host.allows_read_replay(&path, &input) {
                    {
                        let mut s = engine.state.lock().unwrap();
                        engine.admit(&mut s, 128)?;
                        s.pending_host_calls.insert(id, PendingHostCall::Replay { record: index });
                    }
                    durable = true;
                    return Ok(engine.replay_read(index, ReplayAttempt::Initial, path, input).await);
                }
                let acceptance = engine.parked.as_ref().and_then(|_| {
                    engine.host.start_durable_call(&path, &input, engine.local.clone())
                });
                let output = match acceptance {
                    Some(acceptance) => match engine.wait(async { Ok(acceptance.await) }).await? {
                        Ok(DurableHostCall { handle, result }) => {
                            if !PendingHostCall::valid_handle(&handle) {
                                return Err(fault("tool", "Host returned an invalid durable call handle", usize::MAX, false));
                            }
                            {
                                let mut s = engine.state.lock().unwrap();
                                engine.admit(&mut s, handle.len().saturating_add(128))?;
                                s.pending_host_calls.insert(id, PendingHostCall::Observe { record: index, handle });
                            }
                            durable = true;
                            // Once published, observing the result must not advance fuel
                            // or otherwise mutate state before winning the park gate.
                            result.await
                        }
                        Err(error) => Err(error),
                    },
                    None => {
                        let call = engine.host.call(path, input, engine.local.clone());
                        engine.wait(async { Ok(call.await) }).await?
                    }
                };
                drop(permit);
                Ok(output)
            }
            .await;
            engine.finish_tool(id, index, aliases, tx, result, durable);
        });
        Self::track_task(state, task);
    }

    fn finish_tool(
        &self,
        id: usize,
        index: usize,
        aliases: &'static [ResultAlias],
        tx: PromiseSender,
        output: R<Result<Value, String>>,
        durable: bool,
    ) {
        let park = self.parked.as_ref().map(|park| park.lock().unwrap());
        if park.as_deref().is_some_and(|parked| *parked) {
            return;
        }
        let result = (|| {
            if durable {
                self.step(0, 0)?;
            }
            match output? {
                Ok(output) => {
                    let imported = self.import_host_tree(&output)?;
                    self.result_aliases(imported, aliases)
                }
                Err(mut error) => {
                    if clip(&mut error, self.limits.max_output_bytes.min(4096)) {
                        self.state.lock().unwrap().truncated = true;
                    }
                    self.reserve(error.len().saturating_mul(2))?;
                    Err(fault("tool", error, usize::MAX, false))
                }
            }
        })();
        let mut s = self.state.lock().unwrap();
        let r = &mut s.records[index];
        match &result {
            Ok(_) => r.status = "completed".into(),
            Err(e) => {
                r.status = if e.fatal { "interrupted" } else { "error" }.into();
                r.error = Some(e.message.as_ref().clone());
                if e.fatal {
                    self.note_fatal(&mut s, e);
                }
            }
        }
        s.pending_host_calls.remove(&id);
        let _ = tx.send(result);
    }

    async fn replay_read(
        &self, record: usize, attempt: ReplayAttempt, path: String, input: Value,
    ) -> Result<Value, String> {
        if attempt == ReplayAttempt::Resumed && !self.host.allows_read_replay(&path, &input) {
            return Err("Host no longer opts this read into replay".into());
        }
        if self.host_dispatch_interrupted() {
            return Err("Tool read interrupted".into());
        }
        let key = ReplayCallKey { run_id: self.run_id.unwrap(), call_number: record + 1 };
        self.host.call_replayable_read(key, attempt, path, input, self.local.clone()).await
    }

    fn host_dispatch_interrupted(&self) -> bool {
        self.local.load(Ordering::Relaxed)
            || self.external.load(Ordering::Relaxed)
            || *self.parked.as_ref().unwrap().lock().unwrap()
            || self.deadline.is_some_and(|end| Instant::now() >= end)
    }

    fn restore_host_calls(&self, calls: Vec<(usize, PromiseSender)>) {
        if calls.is_empty() {
            return;
        }
        let mut s = self.state.lock().unwrap();
        for (id, tx) in calls {
            let call = s.pending_host_calls[&id].clone();
            let record = call.record();
            if matches!(&call, PendingHostCall::Queued { .. }) {
                self.spawn_first_dispatch(&mut s, id, record, tx);
                continue;
            }
            let engine = self.clone();
            let task = tokio::spawn(async move {
                let mut aliases = &[][..];
                let result = async {
                    // A restored attempt takes a concurrency permit, but does not
                    // consume another logical call or create a promise or record.
                    let _permit = engine.semaphore.acquire().await.map_err(|_| {
                        fault("cancelled", "Restored tool call interrupted", usize::MAX, true)
                    })?;
                    if engine.host_dispatch_interrupted() {
                        return Err(fault("cancelled", "Restored tool call interrupted", usize::MAX, true));
                    }
                    let (path, input) = {
                        let parked = engine.parked.as_ref().unwrap().lock().unwrap();
                        if *parked {
                            return Err(fault("cancelled", "Restored tool call interrupted", usize::MAX, true));
                        }
                        let replay = matches!(&call, PendingHostCall::Replay { .. });
                        if replay {
                            // Dispatch consumes fuel even though it is not a new logical call.
                            engine.step(0, 0)?;
                        }
                        let s = engine.state.lock().unwrap();
                        let saved = &s.records[record];
                        // Admission charged for the record copy plus one working
                        // input. Recreate that copy only after acquiring a permit.
                        let input = replay.then(|| saved.input.clone());
                        (saved.path.clone(), input)
                    };
                    aliases = engine.host.result_aliases(&path);
                    Ok(match call {
                        PendingHostCall::Observe { handle, .. } => engine.host.reattach_durable_call(&path, &handle).await,
                        PendingHostCall::Replay { .. } => engine.replay_read(record, ReplayAttempt::Resumed, path, input.unwrap()).await,
                        PendingHostCall::Queued { .. } => unreachable!("queued calls use first dispatch"),
                    })
                }
                .await;
                engine.finish_tool(id, record, aliases, tx, result, true);
            });
            Self::track_task(&mut s, task);
        }
    }
}
