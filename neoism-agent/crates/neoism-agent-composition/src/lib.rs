//! A deliberately bounded JavaScript subset for composing explicitly catalogued tools.
//! No JavaScript engine, ambient authority, or process-wide interpreter state is used.
mod lower;
mod members;
mod preflight;
mod runtime;

pub use lower::CompiledProgram;

/// Parse and lower source without a host. Limits bound compilation, not future runs.
pub fn compile(source: &str, limits: &Limits) -> Result<CompiledProgram, Diagnostic> {
    lower::parse(source, limits)
}

impl CompiledProgram {
    /// Execute with fresh authority, limits, VM state and optional input.
    pub async fn execute(&self, input: Option<&Value>, host: Arc<dyn ToolHost>, limits: Limits, cancel: Arc<AtomicBool>) -> ExecutionResult {
        runtime::execute_program(self, input, host, limits, cancel).await
    }

    pub async fn start_durable(&self, input: Option<&Value>, host: Arc<dyn ToolHost>, limits: Limits, cancel: Arc<AtomicBool>, pause: &PauseHandle) -> DurableOutcome {
        runtime::start(runtime::ProgramInput::Compiled(self), input, host, limits, cancel, pause).await
    }

    /// Resume only a trusted checkpoint for this exact source and program revision.
    pub async fn resume_durable(&self, bytes: &[u8], value: &Value, host: Arc<dyn ToolHost>, limits: Limits, cancel: Arc<AtomicBool>, pause: &PauseHandle) -> DurableOutcome {
        runtime::resume(Some(self), bytes, value, host, limits, cancel, pause).await
    }
}

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{atomic::AtomicBool, Arc};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    /// Unprefixed path, for example `neoism.read`.
    pub path: String,
    pub description: String,
    pub signature: String,
}

/// An opt-in, in-process alias to an existing nested result value. Paths are
/// property/index segments, not expressions, and must not contain prototype keys.
#[derive(Clone, Copy, Debug)]
pub struct ResultAlias {
    pub name: &'static str,
    pub path: &'static [&'static str],
}

/// A host operation accepted by durable storage, and a local observer of its result.
pub struct DurableHostCall {
    /// Nonempty, opaque and scoped to this tool/provider; at most 4096 UTF-8 bytes.
    pub handle: String,
    /// Dropping this observer must not cancel or restart the operation.
    pub result: BoxFuture<'static, Result<Value, String>>,
}

const MAX_DURABLE_HANDLE_BYTES: usize = 4096;

/// Identity of a logical read, not of a dispatch attempt or pause request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReplayCallKey {
    pub run_id: uuid::Uuid,
    /// One-based record slot (the number in `CallRecord.id`, e.g. `call_1`).
    pub call_number: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayAttempt {
    Initial,
    Resumed,
}

pub trait ToolHost: Send + Sync {
    /// Synchronous notification that interpretation has ended and terminal
    /// cleanup is about to begin. Do not start work or block here.
    fn execution_finishing(&self) {}

    /// The empty default does no alias allocation or extra import work.
    fn result_aliases(&self, _tool: &str) -> &'static [ResultAlias] {
        &[]
    }
    fn catalog(&self) -> Vec<ToolDescriptor>;
    /// The validation schema for an unprefixed path in `catalog`, when available.
    /// Discovery borrows this locally without dispatching a tool call.
    fn input_schema(&self, _path: &str) -> Option<&Value> {
        None
    }
    fn call(
        &self,
        path: String,
        input: Value,
        cancel: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>>;

    /// Side-effect-free opt-in for one invocation of a bounded native read. Do
    /// not opt in mutations, generic MCP, interactive calls or calls with
    /// non-repeatable hooks. Checked on both initial dispatch and resume. An
    /// initial opt-in takes precedence over `start_durable_call`.
    fn allows_read_replay(&self, _path: &str, _input: &Value) -> bool {
        false
    }

    /// Dispatch an opted-in read. On resume this is a fresh attempt with the
    /// original arguments and key, never a grant to bypass current permissions.
    /// Validate inputs and recheck authority on every attempt before reading.
    /// Do not reuse an authorization tied to the key: it is for correlation,
    /// not credentials or deduplication. The future must be safe to drop and
    /// safe to repeat even if a previous attempt reached the host. It may see
    /// changed data. Return an error rather than starting interactive work.
    fn call_replayable_read(
        &self,
        _key: ReplayCallKey,
        _attempt: ReplayAttempt,
        _path: String,
        _input: Value,
        _cancel: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async { Err("Host cannot dispatch replayable reads".into()) })
    }

    /// Opt in per invocation, only in a durable run. `None` means use `call` and
    /// must not submit any work. `Some` is definitive, even if its future fails.
    /// Return a handle only once the operation and its result are recoverable
    /// independently of the interpreter. `cancel` applies to local submission,
    /// not to an accepted operation; it is also signalled on successful pause.
    fn start_durable_call(
        &self,
        _path: &str,
        _input: &Value,
        _cancel: Arc<AtomicBool>,
    ) -> Option<BoxFuture<'static, Result<DurableHostCall, String>>> {
        None
    }

    /// Observe a previously accepted operation. Validate the handle, tool and
    /// caller scope. This may be called repeatedly and must never submit new work.
    /// Missing, expired or unauthorized handles must reject rather than replay.
    fn reattach_durable_call(
        &self,
        _path: &str,
        _handle: &str,
    ) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async { Err("Host cannot reattach durable tool calls".into()) })
    }

    /// Best-effort cancellation after terminal exit, never after a successful pause.
    /// Validate the caller, tool and handle independently of observation. The
    /// operation may already have settled, so cancellation must be idempotent.
    /// The future is bounded by the run's cleanup deadline and may be dropped.
    fn cancel_durable_call(&self, _path: &str, _handle: &str) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Explicit host policy, independent of foreground waiting and scheduler fuel.
    pub wall_clock: Option<Duration>,
    pub max_steps: Option<u64>,
    pub max_calls: usize,
    pub concurrency: usize,
    pub max_source_bytes: usize,
    pub max_output_bytes: usize,
    pub max_log_bytes: usize,
    /// Optional cumulative logical allocation policy, including resumed work.
    pub max_data_bytes: Option<usize>,
    pub max_depth: usize,
    pub cleanup_timeout: Duration,
}
const BUFFER_BYTES: usize = 1 << 24;
// The parser reserves 64 bytes per source byte. Keep private helper sites
// outside this range even for hosts with a larger allocation policy.
const SOURCE_BYTES: usize = BUFFER_BYTES / 64;
const VALUE_DEPTH: usize = 256;
// Recursive parser and evaluator frames must fit a standard 2 MiB worker.
const NATIVE_DEPTH: usize = 64;
const MAX_PENDING_PROMISES: usize = 10_000;
const PROMISE_BYTES: usize = 512;

impl Limits {
    fn value_depth(&self) -> usize {
        self.max_depth.min(VALUE_DEPTH)
    }

    /// Bound individual reservations and native buffers independently of throughput.
    fn allocation_limit(&self) -> usize {
        self.max_data_bytes.unwrap_or(BUFFER_BYTES)
    }
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            wall_clock: None,
            max_steps: None,
            // No independent call quota. Records and promises still cost heap.
            max_calls: usize::MAX,
            concurrency: 8,
            max_source_bytes: SOURCE_BYTES,
            max_output_bytes: BUFFER_BYTES,
            max_log_bytes: BUFFER_BYTES,
            max_data_bytes: None,
            max_depth: VALUE_DEPTH,
            cleanup_timeout: Duration::from_millis(250),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub kind: String,
    pub message: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CallRecord {
    pub id: String,
    pub path: String,
    #[serde(deserialize_with = "runtime::saved_input")]
    pub input: Value,
    pub status: String,
    pub error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionResult {
    pub ok: bool,
    pub value: Value,
    pub error: Option<Diagnostic>,
    pub logs: Vec<String>,
    pub tool_calls: Vec<CallRecord>,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

pub async fn execute(
    code: &str,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
) -> ExecutionResult {
    runtime::execute(code, host, limits, cancel).await
}

/// Runs SillyScript with an optional `input` binding, without interpolating source.
pub async fn execute_with_input(
    code: &str,
    input: Option<&Value>,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
) -> ExecutionResult {
    runtime::execute_with_input(code, input, host, limits, cancel).await
}

pub const MAX_CHECKPOINT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_RESUME_VALUE_BYTES: usize = 64 * 1024;
pub const MAX_INPUT_BYTES: usize = BUFFER_BYTES;

/// Formats a catalog path as a SillyScript tool expression.
pub fn tool_expression(path: &str) -> String {
    let mut expression = String::from("tools");
    for part in path.split('.') {
        if !part.is_empty() && part.bytes().enumerate().all(|(i, b)| {
            b == b'_' || b == b'$' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
        }) {
            expression.push('.');
            expression.push_str(part);
        } else {
            expression.push('[');
            expression.push_str(&serde_json::to_string(part).expect("strings are JSON serializable"));
            expression.push(']');
        }
    }
    expression
}

/// Checks a trusted snapshot against the current catalog and limits without
/// executing code or contacting any tool. This does not authorize resume.
pub fn validate_checkpoint(
    bytes: &[u8],
    catalog: &[ToolDescriptor],
    limits: &Limits,
) -> Result<(), &'static str> {
    runtime::validate_checkpoint(bytes, catalog, limits)
}

/// A one-shot pause request for a durable SillyScript run. The runtime checks it
/// at statement boundaries and durable awaits, and defers while unsettled work
/// cannot be saved (for example, a started host call without a durable handle
/// or replay opt-in). A queued call can be saved before dispatch commits.
#[derive(Clone, Default)]
pub struct PauseHandle {
    requested: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    observer: Arc<runtime::PauseObserver>,
}

/// A tool call currently preventing a checkpoint, without its input or result.
#[derive(Debug, Serialize)]
pub struct PauseBlocker {
    pub id: String,
    pub path: String,
}

impl PauseHandle {
    pub fn request(&self) {
        self.requested.store(true, std::sync::atomic::Ordering::Release);
        self.notify.notify_one();
    }

    /// Whether a pause request is currently armed, not whether it suspended.
    pub fn is_requested(&self) -> bool {
        self.requested.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Samples up to four non-checkpointable tool calls in call order. An empty
    /// list does not imply the run has reached a safe suspension boundary.
    pub fn pending_tools(&self) -> Vec<PauseBlocker> {
        self.observer.pending_tools()
    }
}

pub enum DurableOutcome {
    Finished(ExecutionResult),
    Suspended(Vec<u8>),
}

/// Run SillyScript until completion or an explicit suspension in a statement frame.
pub async fn start_durable(
    code: &str,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
) -> DurableOutcome {
    start_durable_with_pause(code, host, limits, cancel, &PauseHandle::default()).await
}

pub async fn start_durable_with_pause(
    code: &str,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
    pause: &PauseHandle,
) -> DurableOutcome {
    start_durable_with_input(code, None, host, limits, cancel, pause).await
}

/// Starts a durable run with an optional `input` binding retained by checkpoints.
pub async fn start_durable_with_input(
    code: &str,
    input: Option<&Value>,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
    pause: &PauseHandle,
) -> DurableOutcome {
    runtime::start(runtime::ProgramInput::Source(code), input, host, limits, cancel, pause).await
}

/// Continue a trusted checkpoint produced by this runtime. Store it privately and
/// prevent duplicate claims before dispatching effects. Never accept client bytes.
pub async fn resume_durable(
    bytes: &[u8],
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
) -> DurableOutcome {
    resume_durable_with_value(bytes, &Value::Null, host, limits, cancel).await
}

/// Continue a SillyScript checkpoint, letting a `const answer = suspend()` binding receive JSON.
pub async fn resume_durable_with_value(
    bytes: &[u8],
    value: &Value,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
) -> DurableOutcome {
    resume_durable_with_pause(bytes, value, host, limits, cancel, &PauseHandle::default()).await
}

pub async fn resume_durable_with_pause(
    bytes: &[u8],
    value: &Value,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
    pause: &PauseHandle,
) -> DurableOutcome {
    runtime::resume(None, bytes, value, host, limits, cancel, pause).await
}
