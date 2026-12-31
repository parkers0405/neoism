//! Built-in, opt-in desktop control. No shell commands and no separate MCP process.
//! All observation/input goes through the ordinary session MCP permission path.
use anyhow::{bail, ensure, Context};
use base64::{engine::general_purpose::STANDARD, Engine};
use enigo::Key;
#[cfg(any(test, not(target_os = "linux")))]
use enigo::{Axis, Button, Direction, Mouse};
#[cfg(not(target_os = "linux"))]
use enigo::{Enigo, Settings};
use neoism_agent_service_api::{
    BuiltinMcpCallResult, BuiltinMcpContent, BuiltinMcpService, BuiltinMcpTool,
    ServiceError, ServiceFuture,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[path = "computer_use/browser.rs"]
mod browser;
#[path = "computer_use/capture.rs"]
mod capture;
#[path = "computer_use/latency.rs"]
mod latency;
#[cfg(all(test, target_os = "linux"))]
#[path = "computer_use/linux_browser_live_tests.rs"]
mod linux_browser_live_tests;
#[cfg(target_os = "linux")]
#[path = "computer_use/linux_clipboard.rs"]
mod linux_clipboard;
#[cfg(target_os = "linux")]
#[path = "computer_use/linux_pointer.rs"]
mod linux_pointer;
#[cfg(target_os = "linux")]
#[path = "computer_use/linux_text.rs"]
mod linux_text;
#[path = "computer_use/platform.rs"]
mod platform;
#[path = "computer_use/shortcuts.rs"]
mod shortcuts;
#[path = "computer_use/typesafe.rs"]
pub(crate) mod typesafe;
#[path = "computer_use/typing.rs"]
mod typing;
#[path = "computer_use/windows.rs"]
mod windows;
pub(crate) struct ComputerUse;
tokio::task_local! { static CLIPBOARD_AUTHORIZED: bool; }
pub(crate) async fn with_clipboard_authorization<F: std::future::Future>(
    authorized: bool,
    future: F,
) -> F::Output {
    CLIPBOARD_AUTHORIZED.scope(authorized, future).await
}
static SERIAL: Mutex<()> = Mutex::new(());
static FRAME: Mutex<Option<Frame>> = Mutex::new(None);
static STOP: AtomicU64 = AtomicU64::new(0);
const MAX_TEXT: usize = 512;
const DEADLINE: Duration = Duration::from_secs(10);

// Test-only, task-scoped injection: exercise the real MCP admission and worker
// without ever opening a desktop backend. No global override or production API.
#[cfg(test)]
pub(crate) static TEST_REVOCATION_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());
#[cfg(test)]
type TestBackend =
    Arc<dyn Fn(&str, Value) -> anyhow::Result<BuiltinMcpCallResult> + Send + Sync>;
#[cfg(test)]
tokio::task_local! { static TEST_BACKEND: TestBackend; }
#[cfg(test)]
pub(crate) async fn with_test_backend<F: std::future::Future>(
    backend: TestBackend,
    future: F,
) -> F::Output {
    TEST_BACKEND.scope(backend, future).await
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(super) struct Display {
    id: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}
#[derive(Clone)]
struct Frame {
    target: Option<windows::Window>,
    id: String,
    display: Display,
    width: u32,
    height: u32,
    region: capture::Region,
    native_width: u32,
    native_height: u32,
    created: Instant,
    epoch: u64,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Move {
        frame: String,
        x: u32,
        y: u32,
    },
    Click {
        frame: String,
        x: u32,
        y: u32,
        #[serde(default)]
        button: MouseButton,
    },
    Drag {
        frame: String,
        x: u32,
        y: u32,
        to_x: u32,
        to_y: u32,
    },
    Scroll {
        amount: i32,
        #[serde(default)]
        horizontal: bool,
    },
    #[serde(rename = "type", alias = "text")]
    Text {
        text: String,
        #[serde(default)]
        method: typing::Method,
        #[serde(default)]
        clipboard_policy: typing::ClipboardPolicy,
        #[serde(default)]
        paste_shortcut: PasteShortcut,
    },
    Paste {
        text: String,
        clipboard_policy: String,
        #[serde(default)]
        paste_shortcut: PasteShortcut,
    },
    #[serde(alias = "press_key")]
    Key {
        key: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
}
#[derive(Debug, Default, Deserialize)]
enum PasteShortcut {
    #[default]
    #[serde(rename = "control-v")]
    ControlV,
    #[serde(rename = "control-shift-v")]
    ControlShiftV,
}
impl PasteShortcut {
    fn keys(&self) -> Vec<Key> {
        match self {
            Self::ControlV => vec![Key::Control, Key::Unicode('v')],
            Self::ControlShiftV => vec![Key::Control, Key::Shift, Key::Unicode('v')],
        }
    }
}
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}
#[cfg(not(target_os = "linux"))]
fn connect_input() -> anyhow::Result<Enigo> {
    #[cfg(target_os = "macos")]
    ensure!(
        platform::accessibility_granted(),
        "Grant Accessibility to Neoism Computer Use (or the standalone Agent host) in System Settings"
    );
    Enigo::new(&Settings {
        open_prompt_to_get_permissions: false,
        release_keys_when_dropped: false,
        ..Settings::default()
    })
    .context("Native input unavailable")
}

fn dispatched(method: &str) -> BuiltinMcpCallResult {
    text(
        json!({"status":"dispatched_unverified","applicationVerified":false,"method":method,"note":"Native event acceptance is not application consumption. Verify the effect with a new observation; do not blindly retry."}),
    )
}
fn attach_timings(result: &mut BuiltinMcpCallResult, timing: latency::Snapshot) {
    let stages = timing
        .stages
        .into_iter()
        .map(|(name, (calls, micros))| {
            (name.to_owned(), json!({"calls":calls,"totalUs":micros}))
        })
        .collect::<serde_json::Map<_, _>>();
    let timing = json!({"queueMs":timing.queue.as_secs_f64()*1000.0,"workerMs":timing.worker.as_secs_f64()*1000.0,"totalMs":(timing.queue+timing.worker).as_secs_f64()*1000.0,"stages":stages,"counters":timing.counters,"note":"Native authorized-call timing; excludes model/permission wait and response transport. Stages overlap; no application-consumption acknowledgement."});
    for content in &mut result.content {
        if let BuiltinMcpContent::Text { text, .. } = content {
            if let Ok(Value::Object(mut value)) = serde_json::from_str(text) {
                value.insert("timings".into(), timing);
                *text = Value::Object(value).to_string();
                break;
            }
        }
    }
}
fn text(value: Value) -> BuiltinMcpCallResult {
    BuiltinMcpCallResult {
        content: vec![BuiltinMcpContent::Text {
            text: value.to_string(),
            annotations: None,
        }],
        is_error: None,
    }
}
pub(crate) fn admit<T>(
    read_enabled_state: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<(u64, T)> {
    let generation = STOP.load(Ordering::SeqCst);
    Ok((generation, read_enabled_state()?))
}
pub(crate) fn stop() {
    STOP.fetch_add(1, Ordering::SeqCst);
}

impl BuiltinMcpService for ComputerUse {
    fn id(&self) -> &str {
        "computer"
    }
    fn enabled_by_default(&self) -> bool {
        false
    }
    fn tools(&self) -> Vec<BuiltinMcpTool> {
        let mut tools:Vec<BuiltinMcpTool> = [
            ("capabilities", "Report desktop prerequisites and browser attachment options. For an already-running browser, first list windows then use browser_attach on the selected target; otherwise use native screenshot/input immediately. DOM attachment is optional. Safe before approval and does not probe processes or sockets.", json!({"type":"object","properties":{},"additionalProperties":false})),
            ("screenshot", "Capture one display as PNG with a short-lived frame token. Images may contain private information. Pass image-pixel coordinates and that token to move/click.", json!({"type":"object","properties":{"settle_ms":{"type":"integer","minimum":0,"maximum":3000,"default":0,"description":"Immediate capture by default (0). Positive values opt into bounded visual settling, not application readiness."},"display":{"type":"string"},"target":{"type":"string","description":"Optional foreground window token; binds image to this target for pointer input"}},"required":["display"],"additionalProperties":false})),
            ("input", "Control the HOST desktop, not a remote browser. Prefer browser_observe/browser_act for attached page elements; use this for pixels, browser chrome and native dialogs. One bounded action; use batch plus a final screenshot for known sequences. Pointer actions require a fresh screenshot frame and image-local coordinates; drag also needs to_x/to_y. type sends literal text (max 512 Unicode characters); use separate key actions for Enter/Tab. method:auto|keyboard|native never implicitly replaces the clipboard and rejects control characters. Linux-only method:paste requires clipboard_policy:replace and separate human consent; it permits LF/Tab and may execute commands. No automatic fallback/retry after partial input. Positive scroll amount means down/right, range -20..20. Native dispatch is not application verification.", json!({"type":"object","properties":{"target":{"type":"string","description":"Required foreground window token unless scope:desktop is explicitly selected. Not a sandbox."},"action":{"type":"string","enum":["move","click","drag","scroll","text","key"]},"frame":{"type":"string"},"x":{"type":"integer","minimum":0},"y":{"type":"integer","minimum":0},"to_x":{"type":"integer","minimum":0},"to_y":{"type":"integer","minimum":0},"button":{"type":"string","enum":["left","right","middle"]},"amount":{"type":"integer","minimum":-20,"maximum":20},"horizontal":{"type":"boolean"},"text":{"type":"string","maxLength":512,"description":"Literal Unicode only; no C0/C1 control characters including newline, CR or Tab. Use explicit key actions for Return/Tab."},"key":{"type":"string","description":"Case-insensitive named key or ASCII letter/digit; Linux also accepts unmodified ASCII punctuation. For underscore on US layouts use key '-' with shift. Super_L/super/meta tap the system modifier; Return=enter, Esc=escape. Use action:text only where literal text is supported."},"modifiers":{"type":"array","items":{"type":"string","description":"Case-insensitive: control/ctrl/Control_L, alt/option/Alt_L, shift/Shift_L, meta/super/Super_L/win/windows/logo/cmd/command."},"maxItems":4}},"required":["action"],"additionalProperties":false})),
            ("windows", "List native windows and explicit target tokens. Unchanged window identities and bounds retain tokens; changes revoke them. Bounds are not screenshot pixel coordinates. Foreground targeting is not isolation.", json!({"type":"object","properties":{},"additionalProperties":false})),
            ("focus", "Request focus of one listed target window; confirm foreground or fail. Invalidates screenshot coordinates. Does not guarantee exclusive input routing.", json!({"type":"object","properties":{"target":{"type":"string"}},"required":["target"],"additionalProperties":false})),
            ("batch", "Run 1..16 already-decided input actions serially, stopping on first failure/cancellation. Optional final display screenshot is returned as model image with frame token. Do not batch blind semantic decisions: observe between decisions. Example: known field click + control-a + type, with screenshot set, needs one call. Browser forms should prefer browser_act with an expectation. Total text <=512 characters. Failed action may be partially delivered.", json!({"type":"object","properties":{"settle_ms":{"type":"integer","minimum":0,"maximum":3000,"default":0,"description":"Final screenshot defaults to immediate capture (0); positive values opt into visual settling, not application readiness."},"actions":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"object","description":"Same action object as input; no nested batches"}},"target":{"type":"string"},"screenshot":{"type":"string","description":"Display ID for final screenshot"}},"required":["actions"],"additionalProperties":false})),
            ("wait", "Bounded observation of one listed window becoming foreground or closing. No typing, clicks, browser semantics, or implicit retries of actions. Polls at 100ms; native calls can overrun.", json!({"type":"object","properties":{"target":{"type":"string"},"condition":{"type":"string","enum":["foreground","closed"]},"timeout_ms":{"type":"integer","minimum":100,"maximum":3000}},"required":["target","condition","timeout_ms"],"additionalProperties":false})),
            ("stop", "Cancel current computer action and invalidate screenshot coordinates. Does not wait for the desktop lock.", json!({"type":"object","properties":{},"additionalProperties":false})),
        ].into_iter().map(|(name, description, input_schema)| BuiltinMcpTool {
            name: name.into(), description: Some(description.into()), input_schema,
            annotations: Some(json!({"readOnlyHint": name == "capabilities" || name == "screenshot" || name == "windows" || name == "wait", "destructiveHint": name == "input" || name == "batch" || name == "focus", "openWorldHint": true})),
        }).collect();
        let input = tools.iter_mut().find(|t| t.name == "input").unwrap();
        input.input_schema["properties"]["action"]["enum"] = json!([
            "move",
            "click",
            "drag",
            "scroll",
            "type",
            "text",
            "key",
            "press_key",
            "paste"
        ]);
        input.input_schema["properties"]["method"] = json!({"type":"string","enum":["auto","keyboard","native","paste"],"default":"auto"});
        input.input_schema["properties"]["clipboard_policy"] =
            json!({"type":"string","enum":["forbid","replace"],"default":"forbid"});
        input.input_schema["properties"]["paste_shortcut"] = json!({"type":"string","enum":["control-v","control-shift-v"],"default":"control-v"});
        input.input_schema["properties"]["text"]["description"]=json!("Max 512 characters total. auto/keyboard/native reject all C0/C1 controls; forced paste and legacy paste permit LF/Tab and require replace.");
        input.input_schema["allOf"] = json!([{"if":{"properties":{"action":{"const":"paste"}},"required":["action"]},"then":{"required":["text","clipboard_policy"]}}]);
        let mut action_schema = tools
            .iter()
            .find(|t| t.name == "input")
            .unwrap()
            .input_schema
            .clone();
        action_schema["properties"]
            .as_object_mut()
            .unwrap()
            .remove("target");
        tools
            .iter_mut()
            .find(|t| t.name == "batch")
            .unwrap()
            .input_schema["properties"]["actions"]["items"] = action_schema;
        for tool in &mut tools {
            match tool.name.as_str() {
                "input" => {
                    tool.description.as_mut().unwrap().push_str(" REQUIRED: pass target on every call, even after focus. No inherited focus. Abort on foreground loss; do not automatically refocus. Only deliberate individual desktop shortcuts/pointer actions may omit target with scope:desktop; never text.");
                    tool.input_schema["properties"]["target"]["description"]=json!("Required window token unless explicit scope:desktop. Validated before each key press/text character; not isolation.");
                    tool.input_schema["properties"]["scope"]=json!({"type":"string","enum":["desktop"],"description":"Explicit unguarded desktop shortcut/pointer action. Not text. Mutually exclusive with target."});
                    tool.input_schema["oneOf"]=json!([
                        {"required":["target"],"not":{"required":["scope"]}},
                        {"required":["scope"],"not":{"required":["target"]},"properties":{"action":{"enum":["key","press_key","move","click","drag","scroll"]}}}
                    ]);
                }
                "batch" => {
                    tool.description.as_mut().unwrap().push_str(" REQUIRED target binds ALL actions and final screenshot. No inherited focus, per-action overrides, or desktop scope. Focus loss stops remaining input without refocusing; failed action may be partial.");
                    tool.input_schema["required"]=json!(["actions","target"]);
                }
                "focus" => tool.description.as_mut().unwrap().push_str(" Returns confirmed target; does NOT bind later calls. Pass target explicitly on every input/batch/screenshot. Never retry focus automatically after user interference."),
                _ => {}
            }
        }
        let crop_schema = json!({"type":"object","additionalProperties":false,"description":"Optional rectangle in native display-image pixels, BEFORE resizing. Returned frame maps crop-local image coordinates back to the display.","properties":{"x":{"type":"integer","minimum":0},"y":{"type":"integer","minimum":0},"width":{"type":"integer","minimum":1},"height":{"type":"integer","minimum":1}},"required":["x","y","width","height"]});
        for tool in &mut tools {
            if matches!(tool.name.as_str(), "screenshot" | "batch") {
                tool.input_schema["properties"]["crop"] = crop_schema.clone();
            }
        }
        tools.extend(browser::tools());
        tools.extend(typesafe::tools());
        tools
    }
    fn call_tool(
        &self,
        _: &Path,
        tool: &str,
        _: Value,
    ) -> Result<BuiltinMcpCallResult, ServiceError> {
        match tool {
            "stop" => { stop(); Ok(text(json!({"stopped":true,"note":"In-flight native calls finish; no subsequent input will be sent."}))) }
            "capabilities" => Ok(text(json!({"backend":platform::NAME,"requirements":platform::REQUIREMENTS,"input":"not_probed","screenshots":"not_probed","sessionApprovalRequired":true,"actionTimeoutSeconds":10,"maxTextCharacters":MAX_TEXT,"browser":browser::setup_info(),"typesafe":typesafe::setup_info()}))),
            _ => Err(ServiceError::new("Computer observation/input requires the permission-checked session tool executor; direct MCP calls are forbidden")),
        }
    }
    fn call_tool_authorized_async<'a>(
        &'a self,
        directory: &'a Path,
        tool: &'a str,
        arguments: Value,
        session_authorized: bool,
        cancel: Arc<AtomicBool>,
        revocation_generation: Option<u64>,
    ) -> ServiceFuture<'a, Result<BuiltinMcpCallResult, ServiceError>> {
        Box::pin(async move {
            if tool == "stop" {
                return self.call_tool(directory, tool, arguments);
            }
            if !session_authorized {
                if tool == "capabilities" {
                    return self.call_tool(directory, tool, arguments);
                }
                return Err(ServiceError::new("Computer use requires MCP enablement and session permission approval"));
            }
            // A dropped future must also stop a spawn_blocking worker. Never use the
            // caller's token here: completing this call must not cancel the whole turn.
            let dropped = Arc::new(AtomicBool::new(false));
            let guard = CancelOnDrop(dropped.clone());
            let epoch = revocation_generation.ok_or_else(|| {
                ServiceError::new("Missing computer-use admission generation")
            })?;
            let progress = Arc::new(AtomicUsize::new(0));
            let worker_progress = progress.clone();
            let batch_total = if tool == "batch" {
                arguments["actions"].as_array().map(Vec::len)
            } else {
                None
            };
            let effects = Arc::new(Mutex::new(input_pipeline::Effects::default()));
            let worker_effects = effects.clone();
            let clipboard_authorized =
                CLIPBOARD_AUTHORIZED.try_with(|v| *v).unwrap_or(false);
            let input_requested = tool == "input";
            let browser_action_requested = tool == "browser_act";
            let tool = tool.to_owned();
            #[cfg(test)]
            let test_backend = TEST_BACKEND.try_with(Arc::clone).ok();
            let queued = Instant::now();
            let result = tokio::time::timeout(
                DEADLINE,
                tokio::task::spawn_blocking(move || {
                    let timing = latency::Scope::start(queued.elapsed());
                    let result = run_worker(epoch, cancel, dropped, |check| {
                        let check = Check {
                            progress: Some(worker_progress),
                            effects: worker_effects,
                            clipboard_authorized,
                            ..check.clone()
                        };
                        let check = &check;
                        preflight_request(&tool, &arguments, check)?;
                        #[cfg(test)]
                        if let Some(backend) = test_backend {
                            return backend(&tool, arguments);
                        }
                        execute(&tool, arguments, check)
                    });
                    (result, timing.finish())
                }),
            )
            .await;
            drop(guard);
            match result {
                Ok(Ok((result,timing))) => {
                    let mut result=match result {
                        Ok(result)=>result,
                        Err(error) if input_requested || batch_total.is_some()=>effects.lock().unwrap_or_else(std::sync::PoisonError::into_inner).report(batch_total,Some(format!("{error:#}"))),
                        Err(error) if browser_action_requested=>browser::unknown(format!("{error:#}")),
                        Err(error)=>return Err(ServiceError::new(format!("{error:#}"))),
                    };
                    attach_timings(&mut result,timing);
                    Ok(result)
                },
                Ok(Err(e)) if input_requested || batch_total.is_some() => Ok(effects.lock().unwrap_or_else(std::sync::PoisonError::into_inner).report(batch_total,Some(format!("Computer worker failed: {e}")))),
                Ok(Err(e)) if browser_action_requested => Ok(browser::unknown(format!("Browser worker failed: {e}"))),
                Ok(Err(e)) => Err(ServiceError::new(format!("Computer worker failed: {e}"))),
                Err(_) if input_requested || batch_total.is_some() => Ok(effects.lock().unwrap_or_else(std::sync::PoisonError::into_inner).report(batch_total,Some("Computer input timed out; further input cancelled. Observe before deliberate retry; no automatic retry.".into()))),
                Err(_) if browser_action_requested => Ok(browser::unknown("Browser action timed out; further protocol requests cancelled, in-flight page action cannot be recalled")),
                Err(_) => Err(ServiceError::new("Computer operation timed out; further input cancelled. Native calls cannot be preempted.")),
            }
        })
    }
}
struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
#[derive(Clone)]
struct Check {
    progress: Option<Arc<AtomicUsize>>,
    effects: Arc<Mutex<input_pipeline::Effects>>,
    clipboard_authorized: bool,
    target: Option<windows::Window>,
    require_foreground: bool,
    cancel: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
    epoch: u64,
    started: Instant,
}
impl Check {
    fn fast(&self) -> anyhow::Result<()> {
        latency::count("cancellation_checks", 1);
        ensure!(
            !self.cancel.load(Ordering::SeqCst)
                && !self.dropped.load(Ordering::SeqCst)
                && self.epoch == STOP.load(Ordering::SeqCst)
                && self.started.elapsed() < DEADLINE,
            "Computer operation stopped; partial input may have been delivered"
        );
        Ok(())
    }
    fn check(&self) -> anyhow::Result<()> {
        self.check_probe(|| {
            latency::measure("target_validation", || {
                if let Some(target) = &self.target {
                    windows::validate(target, self.require_foreground)?;
                }
                Ok(())
            })
        })
    }
    fn check_probe(
        &self,
        probe: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        self.fast()?;
        probe()?;
        // A blocking native probe cannot admit an event after revocation.
        self.fast()
    }
}
fn run_worker<T>(
    epoch: u64,
    cancel: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
    backend: impl FnOnce(&Check) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    // Never reload STOP here: an admission can have been revoked before this
    // blocking worker was scheduled. Tests use this same worker entry point.
    let check = Check {
        progress: None,
        effects: Arc::default(),
        clipboard_authorized: false,
        target: None,
        require_foreground: true,
        epoch,
        cancel,
        dropped,
        started: Instant::now(),
    };
    check.check()?;
    serialized(&SERIAL, || backend(&check))
}
// Catch while the unit-lock guard is OUTSIDE the unwind boundary: a native
// parser panic cannot poison ownership. A held lock still means genuinely busy.
fn serialized<T>(
    lock: &Mutex<()>,
    body: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let _guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => {
            bail!("Computer is busy; active native operation has not returned")
        }
        Err(std::sync::TryLockError::Poisoned(error)) => {
            let guard = error.into_inner();
            invalidate_frame();
            lock.clear_poison(); // No protected data: this mutex only owns execution.
            guard
        }
    };
    native_boundary(body)
}
fn invalidate_frame() {
    let mut frame = FRAME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *frame = None;
    FRAME.clear_poison();
}
fn native_boundary<T>(body: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(result) => result,
        Err(_) => {
            invalidate_frame();
            anyhow::bail!("Native computer operation panicked; cleanup attempted and frame invalidated. Input may be partially delivered; observe before retrying")
        }
    }
}
// Shared request validation lies above the native test seam and below admission.
fn preflight_request(tool: &str, arguments: &Value, check: &Check) -> anyhow::Result<()> {
    if tool == "input" || tool == "batch" {
        let count = if tool == "batch" {
            arguments["actions"].as_array().map_or(0, Vec::len).min(16)
        } else {
            1
        };
        check
            .effects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .records = (0..count).map(input_pipeline::unplanned).collect();
    }
    match tool {
        "input" => {
            let mut value = arguments.clone();
            validate_input_scope(tool, &mut value)?;
            value.as_object_mut().unwrap().remove("target");
            let action: Action = serde_json::from_value(value)?;
            validate(&action)?;
        }
        "batch" => {
            let batch = serde_json::from_value::<Batch>(arguments.clone())?;
            if let Err(error) = validate_batch(&batch) {
                let failed = batch.actions.iter().position(|v| {
                    serde_json::from_value::<Action>(v.clone())
                        .map_err(anyhow::Error::from)
                        .and_then(|a| validate(&a))
                        .is_err()
                });
                check
                    .effects
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .current = failed;
                return Err(error);
            }
        }
        _ => return Ok(()),
    }
    fn clipboard(value: &Value) -> bool {
        value["action"] == "paste"
            || value["method"] == "paste"
            || value["clipboard_policy"] == "replace"
            || value["actions"]
                .as_array()
                .is_some_and(|a| a.iter().any(clipboard))
    }
    ensure!(
        !clipboard(arguments) || check.clipboard_authorized,
        "Clipboard replacement requires explicit human computer_clipboard permission"
    );
    Ok(())
}

fn execute(
    tool: &str,
    arguments: Value,
    check: &Check,
) -> anyhow::Result<BuiltinMcpCallResult> {
    check.check()?;
    if tool == "capabilities" {
        let mut capabilities = platform::capabilities();
        capabilities["sessionApprovalRequired"] = json!(true);
        capabilities["browser"] = browser::setup_info();
        capabilities["typesafe"] = typesafe::setup_info();
        check.check()?;
        return Ok(text(capabilities));
    }
    execute_locked(tool, arguments, check)
}

// Only run_worker owns SERIAL. Nested batch operations never re-lock it.
fn execute_locked(
    tool: &str,
    mut arguments: Value,
    check: &Check,
) -> anyhow::Result<BuiltinMcpCallResult> {
    check.check()?;
    if matches!(
        tool,
        "browser_attach"
            | "browser_tabs"
            | "browser_observe"
            | "browser_act"
            | "browser_disconnect"
    ) {
        return browser::execute(tool, arguments, check);
    }
    if tool == "windows" {
        ensure!(
            arguments.as_object().is_some_and(|v| v.is_empty()),
            "windows accepts an empty object only"
        );
        let result = windows::list()?;
        check.check()?;
        return Ok(text(result));
    }
    if tool == "focus" {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            target: String,
        }
        let args: Args = serde_json::from_value(arguments)?;
        *FRAME
            .lock()
            .map_err(|_| anyhow::anyhow!("Frame state poisoned"))? = None;
        check.check()?;
        windows::focus(&args.target, || check.check())?;
        return Ok(text(
            json!({"focused":true,"target":args.target,"binding":"explicit-per-call","note":"Foreground confirmed now, not reserved. Pass this target to every input/batch and screenshot. No implicit focus inheritance; never automatically refocus after user interference."}),
        ));
    }
    if tool == "wait" {
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Condition {
            Foreground,
            Closed,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            target: String,
            condition: Condition,
            timeout_ms: u64,
        }
        let args: Args = serde_json::from_value(arguments)?;
        ensure!(
            (100..=3000).contains(&args.timeout_ms),
            "Wait timeout must be 100..3000 ms"
        );
        let target = windows::resolve(&args.target)?;
        let start = Instant::now();
        loop {
            check.check()?;
            if windows::condition(&target, matches!(args.condition, Condition::Closed))? {
                check.check()?;
                return Ok(text(
                    json!({"matched":true,"elapsedMs":start.elapsed().as_millis(),"note":"Observed condition only; not evidence of application task completion"}),
                ));
            }
            if start.elapsed() >= Duration::from_millis(args.timeout_ms) {
                return Ok(text(json!({"matched":false,"timedOut":true})));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    if tool == "batch" {
        return batch(arguments, check);
    }
    validate_input_scope(tool, &mut arguments)?;
    let target = arguments
        .as_object_mut()
        .and_then(|v| v.remove("target"))
        .filter(|v| !v.is_null())
        .map(|v| windows::resolve(v.as_str().context("target must be a window token")?))
        .transpose()?;
    let scoped = Check {
        progress: check.progress.clone(),
        effects: check.effects.clone(),
        clipboard_authorized: check.clipboard_authorized,
        cancel: check.cancel.clone(),
        dropped: check.dropped.clone(),
        epoch: check.epoch,
        started: check.started,
        target,
        require_foreground: true,
    };
    let check = if scoped.target.is_some() {
        &scoped
    } else {
        check
    };
    check.check()?;
    match tool {
        "screenshot" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Args {
                display: String,
                crop: Option<capture::Region>,
                #[serde(default = "default_settle_ms")]
                settle_ms: u64,
            }
            let args: Args = serde_json::from_value(arguments)?;
            #[cfg(target_os = "linux")]
            let mut capture_session = latency::measure(
                "capture_setup",
                capture::ScopedLinuxCaptureSession::new,
            )?;
            #[cfg(target_os = "linux")]
            let displays = capture_session.displays();
            #[cfg(not(target_os = "linux"))]
            let displays = latency::measure("display_probe", platform::displays)?;
            let display = displays
                .into_iter()
                .find(|d| d.id == args.display)
                .context("Unknown display; call capabilities again")?;
            ensure!(
                u64::from(display.width) * u64::from(display.height) <= 64_000_000,
                "Display exceeds capture limit"
            );
            ensure!(args.settle_ms <= 3000, "settle_ms must be 0..3000");
            #[cfg(target_os = "linux")]
            let capture_image =
                || latency::measure("capture", || capture_session.capture(&display));
            #[cfg(not(target_os = "linux"))]
            let capture_image =
                || latency::measure("capture", || platform::capture(&display));
            let (image, settling) = capture_settled_with_checks(
                args.settle_ms,
                || check.check(),
                || check.fast(),
                capture_image,
            )?;
            #[cfg(not(target_os = "linux"))]
            ensure!(
                platform::displays()?.contains(&display),
                "Display topology changed during capture; observe again"
            );
            check.check()?;
            let native_width = image.width();
            let native_height = image.height();
            ensure!(
                u64::from(native_width) * u64::from(native_height) <= 64_000_000,
                "Physical display exceeds capture limit"
            );
            let region = args.crop.unwrap_or(capture::Region {
                x: 0,
                y: 0,
                width: native_width,
                height: native_height,
            });
            region.validate(native_width, native_height)?;
            let image = if args.crop.is_some() {
                image.crop_imm(region.x, region.y, region.width, region.height)
            } else {
                image
            };
            let encoded = capture::encode(image)?;
            latency::record("resize", encoded.timings.resize);
            latency::record("png", encoded.timings.png);
            latency::count(
                "png_lossless_retries",
                u64::from(encoded.timings.lossless_retry),
            );
            latency::count("png_bytes", encoded.bytes.len() as u64);
            let current_target = check
                .target
                .as_ref()
                .map(|target| windows::validate(target, true))
                .transpose()?;
            let frame = Frame {
                target: current_target,
                id: format!("{:032x}", rand::random::<u128>()),
                display,
                width: encoded.width,
                height: encoded.height,
                region,
                native_width,
                native_height,
                created: Instant::now(),
                epoch: check.epoch,
            };
            check.check()?;
            let mut result = text(
                json!({"frame":frame.id,"display":frame.display,"imageWidth":frame.width,"imageHeight":frame.height,"crop":frame.region,"nativeWidth":native_width,"nativeHeight":native_height,"coordinates":"image pixels, origin top-left of crop; pass frame unchanged","expiresAfterSeconds":30,"targetWindow":frame.target,"settling":settling}),
            );
            *FRAME
                .lock()
                .map_err(|_| anyhow::anyhow!("Frame state poisoned"))? = Some(frame);
            let data = latency::measure("base64", || STANDARD.encode(encoded.bytes));
            result.content.push(BuiltinMcpContent::Image {
                data,
                mime_type: "image/png".into(),
                annotations: None,
            });
            Ok(result)
        }
        "input" => {
            let action: Action = serde_json::from_value(arguments)?;
            let displays = if needs_pointer(&action) {
                latency::measure("display_probe", platform::displays)?
            } else {
                Vec::new()
            };
            check.check()?;
            input_pipeline::run(vec![action], &displays, check, false)
        }
        _ => bail!("Unknown computer tool {tool}"),
    }
}
fn needs_pointer(action: &Action) -> bool {
    matches!(
        action,
        Action::Move { .. }
            | Action::Click { .. }
            | Action::Drag { .. }
            | Action::Scroll { .. }
    )
}
fn pointer_action(
    action: Action,
    displays: &[Display],
    check: &Check,
) -> anyhow::Result<BuiltinMcpCallResult> {
    #[cfg(target_os = "linux")]
    {
        use linux_pointer::{Command, Point};
        let point = |id: &str, x, y| -> anyhow::Result<(Display, Point)> {
            let frame = coordinate_frame(id, x, y, &displays, check)?;
            let (x, y) = frame.region.point(x, y, frame.width, frame.height);
            Ok((
                frame.display,
                Point {
                    x,
                    y,
                    width: frame.native_width,
                    height: frame.native_height,
                },
            ))
        };
        let (display, command) = match action {
            Action::Move { frame, x, y } => {
                let (d, p) = point(&frame, x, y)?;
                (d, Command::Move(p))
            }
            Action::Click {
                frame,
                x,
                y,
                button,
            } => {
                let (d, p) = point(&frame, x, y)?;
                (
                    d,
                    Command::Click(
                        p,
                        match button {
                            MouseButton::Left => 0x110,
                            MouseButton::Right => 0x111,
                            MouseButton::Middle => 0x112,
                        },
                    ),
                )
            }
            Action::Drag {
                frame,
                x,
                y,
                to_x,
                to_y,
            } => {
                let (d, a) = point(&frame, x, y)?;
                let (_, b) = point(&frame, to_x, to_y)?;
                (d, Command::Drag(a, b))
            }
            Action::Scroll { amount, horizontal } => {
                ensure!(
                    displays.len() == 1,
                    "Wayland pointer control requires exactly one output"
                );
                (displays[0].clone(), Command::Scroll { amount, horizontal })
            }
            Action::Text { .. } | Action::Key { .. } | Action::Paste { .. } => {
                unreachable!("Linux keyboard dispatched above")
            }
        };
        linux_pointer::send(&display, command, || check.check())
            .inspect_err(|_| invalidate_frame())?;
        return Ok(dispatched("wayland.wlr_virtual_pointer"));
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Do not silently fall back to XWayland: it cannot control native windows.
        // Explicit chord/button guards own releases. Avoid Enigo re-entering
        // a panicking keymap parser from its Drop during an existing unwind.
        let mut input = connect_input()?;
        check.check()?;
        match action {
            Action::Move { frame, x, y } => {
                let (x, y) = coordinates(&frame, x, y, &displays, &input, check)?;
                check.check()?;
                platform::move_pointer(&mut input, x, y)?;
            }
            Action::Click {
                frame,
                x,
                y,
                button,
            } => {
                let (x, y) = coordinates(&frame, x, y, &displays, &input, check)?;
                let button = match button {
                    MouseButton::Left => Button::Left,
                    MouseButton::Right => Button::Right,
                    MouseButton::Middle => Button::Middle,
                };
                check.check()?;
                platform::move_pointer(&mut input, x, y)?;
                check.check()?;
                // Always attempt release, including failed presses/cancellation.
                with_button(&mut input, button, |_| Ok(()))?;
            }
            Action::Drag {
                frame,
                x,
                y,
                to_x,
                to_y,
            } => {
                let start = coordinates(&frame, x, y, &displays, &input, check)?;
                let end = coordinates(&frame, to_x, to_y, &displays, &input, check)?;
                check.check()?;
                platform::move_pointer(&mut input, start.0, start.1)?;
                check.check()?;
                with_button(&mut input, Button::Left, |input| {
                    for step in 1..=20 {
                        check.check()?;
                        let axis = |a: i32, b: i32| {
                            (i64::from(a) + (i64::from(b) - i64::from(a)) * step / 20)
                                as i32
                        };
                        platform::move_pointer(
                            input,
                            axis(start.0, end.0),
                            axis(start.1, end.1),
                        )?;
                        std::thread::sleep(Duration::from_millis(16));
                    }
                    Ok(())
                })?;
            }
            Action::Scroll { amount, horizontal } => {
                input.scroll(
                    amount,
                    if horizontal {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    },
                )?;
            }
            Action::Paste { .. } | Action::Text { .. } | Action::Key { .. } => {
                unreachable!("Typing and shortcuts execute only through prepared plans")
            }
        }
        check.check()?;
        Ok(dispatched(platform::NAME))
    }
}
// No remembered foreground: the authorized caller must name its intended window
// on EVERY input call. Desktop scope is an explicit escape hatch for individual
// global shortcuts/pointer actions, never literal typing or blind batches.
fn validate_input_scope(tool: &str, arguments: &mut Value) -> anyhow::Result<()> {
    if tool != "input" {
        return Ok(());
    }
    let object = arguments
        .as_object_mut()
        .context("Input must be an object")?;
    let scope = object.remove("scope");
    let desktop = scope.as_ref().is_some_and(|s| s == "desktop");
    ensure!(
        scope.is_none() || desktop,
        "Only explicit scope:desktop is supported; otherwise supply target"
    );
    let target = object.get("target");
    if desktop {
        ensure!(
            target.is_none(),
            "scope:desktop and target are mutually exclusive"
        );
        ensure!(matches!(object.get("action").and_then(Value::as_str),Some("key"|"press_key"|"move"|"click"|"drag"|"scroll")),"Desktop scope forbids text and paste; list/focus a window and pass its target");
    } else {
        ensure!(target.and_then(Value::as_str).is_some_and(|t|!t.is_empty()),"Input requires an explicit window target even after focus. Foreground is not inherited. For deliberate global shortcuts/pointer actions only, use scope:desktop");
    }
    Ok(())
}

fn default_settle_ms() -> u64 {
    0
}
// Visual quiescence only. A cursor can blink; workspace motion changes a
// material fraction of this small full-display sample. Never infer page load.
#[derive(Default)]
struct Settling {
    previous: Option<Vec<u8>>,
    quiet_since: Duration,
}
impl Settling {
    fn observe(&mut self, elapsed: Duration, sample: Vec<u8>) -> bool {
        let changed = self.previous.as_ref().is_none_or(|old| {
            old.len() != sample.len()
                || old
                    .iter()
                    .zip(&sample)
                    .filter(|(a, b)| a.abs_diff(**b) > 12)
                    .count()
                    > sample.len() / 200
        });
        if changed {
            self.quiet_since = elapsed;
            self.previous = Some(sample);
        }
        // Keep the quiet-period anchor, not just the preceding frame: slow
        // cumulative motion must also restart settling.
        elapsed >= Duration::from_millis(300)
            && elapsed.saturating_sub(self.quiet_since) >= Duration::from_millis(250)
    }
}
fn capture_settled_with_checks(
    ms: u64,
    mut check: impl FnMut() -> anyhow::Result<()>,
    mut waiting: impl FnMut() -> anyhow::Result<()>,
    mut capture: impl FnMut() -> anyhow::Result<image_rs::DynamicImage>,
) -> anyhow::Result<(image_rs::DynamicImage, Value)> {
    ensure!(ms <= 3000, "settle_ms must be 0..3000");
    let start = Instant::now();
    if ms == 0 {
        check()?;
        let image = capture()?;
        check()?;
        return Ok((
            image,
            json!({"mode":"immediate","settled":false,"timedOut":false,"elapsedMs":start.elapsed().as_millis(),"captures":1,"samples":0,"note":"Immediate capture; no settling wait or application-readiness acknowledgement."}),
        ));
    }
    let mut state = Settling::default();
    let mut captures = 0;
    loop {
        check()?;
        let image = capture()?;
        check()?;
        captures += 1;
        let sample = latency::measure("settle_sample", || {
            image
                .resize_exact(64, 64, image_rs::imageops::FilterType::Triangle)
                .into_rgb8()
                .into_raw()
        });
        let elapsed = start.elapsed();
        let stable = state.observe(elapsed, sample);
        if stable || elapsed >= Duration::from_millis(ms) {
            return Ok((
                image,
                json!({"settled":ms!=0 && stable,"timedOut":ms!=0 && !stable,"elapsedMs":elapsed.as_millis(),"captures":captures,"note":"Visual stability only; not application readiness"}),
            ));
        }
        // Check cancellation at <=25ms while waiting between 100ms probes.
        let until =
            (start.elapsed() + Duration::from_millis(100)).min(Duration::from_millis(ms));
        while start.elapsed() < until {
            waiting()?;
            std::thread::sleep(
                Duration::from_millis(25).min(until.saturating_sub(start.elapsed())),
            );
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    actions: Vec<Value>,
    target: Option<String>,
    screenshot: Option<String>,
    crop: Option<capture::Region>,
    #[serde(default = "default_settle_ms")]
    settle_ms: u64,
}
fn validate_batch(args: &Batch) -> anyhow::Result<()> {
    ensure!(args.target.as_deref().is_some_and(|t|!t.is_empty()),"Batch requires an explicit window target even after focus; no implicit foreground inheritance or desktop batches");
    ensure!(
        args.crop.is_none() || args.screenshot.is_some(),
        "Batch crop requires a final screenshot"
    );
    if let Some(crop) = args.crop {
        crop.validate(u32::MAX, u32::MAX)?;
    }
    ensure!(args.settle_ms <= 3000, "settle_ms must be 0..3000");
    ensure!(
        !args.actions.is_empty() && args.actions.len() <= 16,
        "Batch requires 1..16 actions"
    );
    let mut chars = 0;
    for value in &args.actions {
        let action: Action = serde_json::from_value(value.clone())?;
        validate(&action)?;
        if let Action::Text { text, .. } | Action::Paste { text, .. } = action {
            chars += text.chars().count();
        }
    }
    ensure!(chars <= MAX_TEXT, "Batch text total exceeds 512 characters");
    Ok(())
}
// Generic loop keeps cancellation/partial-progress tests off the real desktop.
fn batch(arguments: Value, check: &Check) -> anyhow::Result<BuiltinMcpCallResult> {
    let args: Batch = serde_json::from_value(arguments)?;
    validate_batch(&args)?;
    let target = windows::resolve(args.target.as_deref().unwrap())?;
    let scoped = Check {
        target: Some(target),
        ..check.clone()
    };
    scoped.check()?;
    let actions = args
        .actions
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<Vec<Action>, _>>()?;
    let displays = if actions.iter().any(needs_pointer) {
        latency::measure("display_probe", platform::displays)?
    } else {
        Vec::new()
    };
    after_input_capture(
        || input_pipeline::run(actions, &displays, &scoped, true),
        || {
            args.screenshot.map(|display|scoped.check().and_then(|_|execute_locked("screenshot",json!({"display":display,"target":args.target,"crop":args.crop,"settle_ms":args.settle_ms}),&scoped)))
        },
    )
}
fn after_input_capture(
    input: impl FnOnce() -> anyhow::Result<BuiltinMcpCallResult>,
    capture: impl FnOnce() -> Option<anyhow::Result<BuiltinMcpCallResult>>,
) -> anyhow::Result<BuiltinMcpCallResult> {
    // The input pipeline includes explicit keyboard finalization, on success
    // and failure. Observation must never race ahead of that cleanup.
    let mut result = input()?;
    if let Some(image) = capture() {
        match image {
            Ok(image) => result.content.extend(image.content),
            Err(error) => {
                result.content.extend(
                    text(json!({"screenshotError":format!("{error:#}")})).content,
                );
                result.is_error = Some(true);
            }
        }
    }
    Ok(result)
}

#[cfg(any(test, not(target_os = "linux")))]
struct ButtonRelease<'a, M: Mouse> {
    input: &'a mut M,
    button: Button,
    released: bool,
}
#[cfg(any(test, not(target_os = "linux")))]
impl<M: Mouse> Drop for ButtonRelease<'_, M> {
    fn drop(&mut self) {
        if !self.released {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.input.button(self.button, Direction::Release)
            }));
        }
    }
}
#[cfg(any(test, not(target_os = "linux")))]
fn with_button<M: Mouse>(
    input: &mut M,
    button: Button,
    action: impl FnOnce(&mut M) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut guard = ButtonRelease {
        input,
        button,
        released: false,
    };
    let result = guard
        .input
        .button(button, Direction::Press)
        .map_err(anyhow::Error::from)
        .and_then(|_| action(guard.input));
    // Release on partial press, cancellation, error AND unwinding.
    let released = guard.input.button(button, Direction::Release);
    guard.released = released.is_ok();
    result?;
    released?;
    Ok(())
}

fn validate(action: &Action) -> anyhow::Result<()> {
    match action {
        Action::Text {
            text,
            method,
            clipboard_policy,
            ..
        } => {
            #[cfg(target_os = "linux")]
            ensure!(
                *method != typing::Method::Native,
                "Native Unicode injection is unsupported on Linux"
            );
            #[cfg(not(target_os = "linux"))]
            ensure!(
                *method != typing::Method::Keyboard,
                "Forced layout keyboard typing is unsupported on this platform"
            );
            if *method == typing::Method::Paste {
                ensure!(
                    *clipboard_policy == typing::ClipboardPolicy::Replace,
                    "Paste requires explicit clipboard_policy:replace"
                );
                ensure!(
                    text.chars().count() <= MAX_TEXT && !text.contains('\0'),
                    "Paste must contain at most 512 Unicode characters and no NUL"
                );
                #[cfg(not(target_os = "linux"))]
                bail!("Clipboard paste is unsupported on this platform");
                return Ok(());
            }
            ensure!(text.chars().count() <= MAX_TEXT && !text.chars().any(char::is_control), "Text must contain at most 512 characters and no C0/C1 control characters; use explicit key actions for Return/Tab");
        }
        Action::Paste {
            text,
            clipboard_policy,
            ..
        } => {
            ensure!(
                clipboard_policy == "replace",
                "Paste requires explicit clipboard_policy:replace"
            );
            ensure!(
                text.chars().count() <= MAX_TEXT && !text.contains('\0'),
                "Paste must contain at most 512 Unicode characters and no NUL"
            );
            #[cfg(not(target_os = "linux"))]
            bail!(
                "Explicit clipboard paste is currently supported only on Linux Wayland"
            );
        }
        Action::Scroll { amount, .. } => {
            ensure!((-20..=20).contains(amount), "Scroll amount outside -20..20")
        }
        Action::Key { key, modifiers } => {
            named_key(key)?;
            ensure!(modifiers.len() <= 4, "At most four modifiers");
            let mut seen = std::collections::HashSet::new();
            for m in modifiers {
                ensure!(
                    seen.insert(modifier_key(m)?),
                    "Duplicate modifier (including aliases)"
                );
            }
        }
        _ => {}
    }
    Ok(())
}
fn modifier_key(key: &str) -> anyhow::Result<Key> {
    Ok(match key.trim().to_ascii_lowercase().as_str() {
        "control" | "ctrl" | "control_l" | "ctrl_l" => Key::Control,
        "alt" | "option" | "alt_l" => Key::Alt,
        "shift" | "shift_l" => Key::Shift,
        "meta" | "super" | "super_l" | "win" | "windows" | "logo" | "cmd" | "command" => Key::Meta,
        _ => bail!("Unknown modifier {key}; use control/ctrl, alt/option, shift, or meta/super/command"),
    })
}
fn named_key(key: &str) -> anyhow::Result<Key> {
    if let Ok(modifier) = modifier_key(key) {
        return Ok(modifier);
    }
    let normalized = key.trim().to_ascii_lowercase();
    Ok(match normalized.as_str() {
        "enter" | "return" => Key::Return,
        "tab" => Key::Tab,
        "escape" | "esc" => Key::Escape,
        "backspace" | "bs" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "space" | "spacebar" => Key::Space,
        "up" | "arrowup" => Key::UpArrow,
        "down" | "arrowdown" => Key::DownArrow,
        "left" | "arrowleft" => Key::LeftArrow,
        "right" | "arrowright" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "page_up" | "pageup" | "pgup" | "prior" => Key::PageUp,
        "page_down" | "pagedown" | "pgdn" | "next" => Key::PageDown,
        #[cfg(target_os = "linux")]
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_punctuation() => {
            Key::Unicode(s.chars().next().unwrap())
        }
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
            // Windows Unicode key fallback can type text on BOTH press and
            // release. Shortcut keys use stable virtual-key codes instead.
            #[cfg(target_os = "windows")]
            {
                Key::Other(u32::from(s.as_bytes()[0].to_ascii_uppercase()))
            }
            #[cfg(not(target_os = "windows"))]
            {
                Key::Unicode(s.chars().next().unwrap().to_ascii_lowercase())
            }
        }
        _ => bail!("Unknown key {key}"),
    })
}
#[cfg(not(target_os = "linux"))]
fn coordinates(
    id: &str,
    x: u32,
    y: u32,
    displays: &[Display],
    input: &Enigo,
    check: &Check,
) -> anyhow::Result<(i32, i32)> {
    let frame = coordinate_frame(id, x, y, displays, check)?;
    let (x, y) = frame.region.point(x, y, frame.width, frame.height);
    platform::coordinates(
        &frame.display,
        x,
        y,
        frame.native_width,
        frame.native_height,
        displays,
        input,
    )
}
fn coordinate_frame(
    id: &str,
    x: u32,
    y: u32,
    displays: &[Display],
    check: &Check,
) -> anyhow::Result<Frame> {
    let frame = FRAME
        .lock()
        .map_err(|_| anyhow::anyhow!("Frame state poisoned"))?
        .clone()
        .context("Take a screenshot first")?;
    validate_frame(&frame, id, x, y, displays, check.epoch)?;
    ensure!(windows::same_target(frame.target.as_ref(),check.target.as_ref()),"Screenshot target differs from input target; take a new screenshot with the same target");
    Ok(frame)
}
fn validate_frame(
    frame: &Frame,
    id: &str,
    x: u32,
    y: u32,
    displays: &[Display],
    epoch: u64,
) -> anyhow::Result<()> {
    ensure!(
        frame.id == id
            && frame.epoch == epoch
            && frame.created.elapsed() < Duration::from_secs(30),
        "Stale screenshot frame; take another screenshot"
    );
    ensure!(
        displays.contains(&frame.display),
        "Display geometry changed; take another screenshot"
    );
    ensure!(
        x < frame.width && y < frame.height,
        "Coordinates outside screenshot"
    );
    Ok(())
}

mod input_pipeline {
    #[cfg(not(target_os = "linux"))]
    use super::typing::select;
    use super::typing::{ClipboardPolicy, Method};
    use super::*;
    #[derive(Default)]
    pub(super) struct Effects {
        pub records: Vec<Value>,
        pub completed: usize,
        pub current: Option<usize>,
        pub started: bool,
        pub cleanup_phase: bool,
        pub cleanup_failure: Option<String>,
    }
    pub(super) fn unplanned(index: usize) -> Value {
        json!({"index":index,"method":null,"phase":"preflight","status":"not_dispatched","completedNativeUnits":0,"currentUnitUncertain":false,"clipboard":"unchanged","cleanupFailure":null,"applicationVerified":false})
    }
    impl Effects {
        pub fn report(
            &self,
            total: Option<usize>,
            error: Option<String>,
        ) -> BuiltinMcpCallResult {
            let possible = self.records.iter().any(|r| {
                r["currentUnitUncertain"] == true
                    || r["completedNativeUnits"].as_u64().unwrap_or(0) > 0
                    || matches!(r["clipboard"].as_str(), Some("changed" | "may_changed"))
            });
            let mut records = self.records.clone();
            if error.is_some() {
                if let Some(record) =
                    records.get_mut(self.current.unwrap_or(self.completed))
                {
                    record["status"] = json!(if record["currentUnitUncertain"] == true
                        || record["completedNativeUnits"].as_u64().unwrap_or(0) > 0
                        || matches!(
                            record["clipboard"].as_str(),
                            Some("changed" | "may_changed")
                        ) {
                        "partial_unknown"
                    } else {
                        "failed"
                    });
                }
            }
            let mut value = json!({"status":if error.is_some() {if possible {"partial_unknown"} else {"failed"}} else {"dispatched_unverified"},
            "applicationVerified":false,"actions":records,"error":error,"partialActionPossible":error.is_some() && possible,
            "phase":if self.started {"execution"} else {"preflight"},
            "completedNativeUnitsMeaning":"dispatched, not inserted; no application acknowledgement",
            "clipboard":"unchanged","clipboardChanged":false,"clipboardMayHaveChanged":false});
            if self.records.iter().any(|r| r["clipboard"] == "changed") {
                value["clipboard"] = json!("changed");
                value["clipboardChanged"] = json!(true);
            }
            if self.records.iter().any(|r| r["clipboard"] == "may_changed") {
                value["clipboardMayHaveChanged"] = json!(true);
                if value["clipboard"] != "changed" {
                    value["clipboard"] = json!("may_changed");
                }
            }
            if let Some(total) = total {
                value["completed"] = json!(self.completed);
                value["total"] = json!(total);
                value["failedIndex"] = json!(if error.is_some() {
                    self.current
                        .filter(|i| *i < total)
                        .or((self.completed < total).then_some(self.completed))
                } else {
                    None
                });
            }
            if total.is_none() {
                if let Some(record) = self.records.first() {
                    for field in [
                        "method",
                        "phase",
                        "completedNativeUnits",
                        "currentUnitUncertain",
                        "cleanupFailure",
                        "totalNativeUnits",
                        "nativeUnitKind",
                    ] {
                        value[field] = record[field].clone();
                    }
                }
            }
            if self.cleanup_phase {
                value["phase"] = json!("cleanup");
                value["cleanupPending"] = json!(self.cleanup_failure.is_none());
            }
            if let Some(error) = &self.cleanup_failure {
                value["cleanupFailure"] = json!(error);
            }
            let mut result = text(value);
            result.is_error = error.map(|_| true);
            result
        }
    }
    fn update(check: &Check, index: usize, f: impl FnOnce(&mut Value)) {
        let mut effects = check
            .effects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut effects.records[index]);
    }

    enum Prepared {
        #[cfg(target_os = "linux")]
        Keyboard(linux_text::KeyPlan),
        #[cfg(target_os = "linux")]
        Text(typing::PreparedText),
        #[cfg(not(target_os = "linux"))]
        Native(platform::NativePlan),
        #[cfg(not(target_os = "linux"))]
        Keys(Vec<shortcuts::NativeKey>),
        Pointer(Action),
    }
    impl Prepared {
        fn method(&self) -> &'static str {
            match self {
                #[cfg(target_os = "linux")]
                Self::Keyboard(_) => "keyboard",
                #[cfg(target_os = "linux")]
                Self::Text(plan) => plan.method(),
                #[cfg(not(target_os = "linux"))]
                Self::Native(_) => "native",
                #[cfg(not(target_os = "linux"))]
                Self::Keys(_) => "keyboard",
                Self::Pointer(_) => "pointer",
            }
        }
    }

    pub(super) fn run(
        actions: Vec<Action>,
        displays: &[Display],
        check: &Check,
        batch: bool,
    ) -> anyhow::Result<BuiltinMcpCallResult> {
        let total = actions.len();
        check
            .effects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .records = (0..total).map(unplanned).collect();
        let result = native_boundary(|| {
            for action in &actions {
                validate(action)?;
            }
            check.check()?;
            #[cfg(target_os = "linux")]
            let mut keyboard = if actions.iter().any(|a| {
                matches!(
                    a,
                    Action::Text { .. } | Action::Key { .. } | Action::Paste { .. }
                )
            }) {
                Some(linux_text::KeyboardSession::open(&mut || check.fast())?)
            } else {
                None
            };
            #[cfg(not(target_os = "linux"))]
            let mut input = connect_input()?;
            let outcome = native_boundary(|| {
                let prepared = latency::measure(
                    "planning",
                    || -> anyhow::Result<Vec<Prepared>> {
                        let mut prepared = Vec::with_capacity(total);
                        for (index, action) in actions.into_iter().enumerate() {
                            check
                                .effects
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .current = Some(index);
                            check.check()?;
                            let plan = match action {
                                Action::Text {
                                    text,
                                    method,
                                    clipboard_policy,
                                    paste_shortcut,
                                } => {
                                    #[cfg(target_os = "linux")]
                                    {
                                        Prepared::Text(typing::prepare_text(
                                            keyboard.as_ref().unwrap(),
                                            &text,
                                            method,
                                            clipboard_policy,
                                            &paste_shortcut.keys(),
                                            false,
                                            check
                                                .clipboard_authorized
                                                .then(typing::ClipboardPermit::granted),
                                            &mut || check.fast(),
                                        )?)
                                    }
                                    #[cfg(not(target_os = "linux"))]
                                    {
                                        let _ = paste_shortcut;
                                        select(method, clipboard_policy, false, false)?;
                                        Prepared::Native(platform::prepare_native(&text)?)
                                    }
                                }
                                Action::Paste {
                                    text,
                                    paste_shortcut,
                                    ..
                                } => {
                                    #[cfg(target_os = "linux")]
                                    {
                                        Prepared::Text(typing::prepare_text(
                                            keyboard.as_ref().unwrap(),
                                            &text,
                                            Method::Paste,
                                            ClipboardPolicy::Replace,
                                            &paste_shortcut.keys(),
                                            true,
                                            check
                                                .clipboard_authorized
                                                .then(typing::ClipboardPermit::granted),
                                            &mut || check.fast(),
                                        )?)
                                    }
                                    #[cfg(not(target_os = "linux"))]
                                    {
                                        let _ = (text, paste_shortcut);
                                        bail!("Clipboard paste is unsupported on this platform")
                                    }
                                }
                                Action::Key { key, modifiers } => {
                                    let mut keys = modifiers
                                        .iter()
                                        .map(|m| modifier_key(m))
                                        .collect::<anyhow::Result<Vec<_>>>()?;
                                    keys.push(named_key(&key)?);
                                    #[cfg(target_os = "linux")]
                                    {
                                        Prepared::Keyboard(
                                            keyboard
                                                .as_ref()
                                                .unwrap()
                                                .plan_keys(&keys)?,
                                        )
                                    }
                                    #[cfg(not(target_os = "linux"))]
                                    {
                                        Prepared::Keys(shortcuts::resolve(&keys)?)
                                    }
                                }
                                pointer => {
                                    preflight_pointer(&pointer, displays, check)?;
                                    Prepared::Pointer(pointer)
                                }
                            };
                            let index = prepared.len();
                            let mut record = json!({"index":index,"method":plan.method(),"phase":"prepared","status":"not_dispatched","completedNativeUnits":0,"currentUnitUncertain":false,"clipboard":"unchanged","cleanupFailure":null,"applicationVerified":false});
                            match &plan {
                                #[cfg(target_os = "linux")]
                                Prepared::Text(p) => {
                                    record["totalNativeUnits"] = json!(p.unit_count());
                                    record["nativeUnitKind"] = json!(p.unit_kind());
                                }
                                #[cfg(target_os = "linux")]
                                Prepared::Keyboard(p) => {
                                    record["totalNativeUnits"] = json!(p.unit_count());
                                    record["nativeUnitKind"] = json!(p.units_kind);
                                }
                                #[cfg(not(target_os = "linux"))]
                                Prepared::Native(p) => {
                                    record["totalNativeUnits"] = json!(p.total_units());
                                    record["nativeUnitKind"] =
                                        json!(match p.unit_kind() {
                                            platform::UnitKind::Utf16CodeUnits =>
                                                "utf16_code_units",
                                            platform::UnitKind::UnicodeScalars =>
                                                "unicode_scalars",
                                        });
                                }
                                _ => {}
                            }
                            check
                                .effects
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .records[index] = record;
                            prepared.push(plan);
                        }
                        Ok(prepared)
                    },
                )?;
                for (index, plan) in prepared.into_iter().enumerate() {
                    check
                        .effects
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .current = Some(index);
                    check.check()?;
                    {
                        let mut e = check
                            .effects
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        e.current = Some(index);
                        e.started = true;
                    }
                    update(check, index, |r| {
                        r["phase"] = json!("dispatch");
                        r["currentUnitUncertain"] = json!(true);
                    });
                    let mut progress = |units| {
                        update(check, index, |r| {
                            r["completedNativeUnits"] = json!(
                                r["completedNativeUnits"].as_u64().unwrap_or(0)
                                    + units as u64
                            )
                        })
                    };
                    let execution = (|| -> anyhow::Result<()> {
                        match plan {
                            #[cfg(target_os = "linux")]
                            Prepared::Keyboard(plan) => {
                                keyboard.as_mut().unwrap().execute_with_checks(
                                    &plan,
                                    &mut linux_text::Checks {
                                        wait: &mut || check.fast(),
                                        full: &mut || check.check(),
                                    },
                                    &mut progress,
                                )?
                            }
                            #[cfg(target_os = "linux")]
                            Prepared::Text(plan) => typing::execute_text_with_wait(
                                keyboard.as_mut().unwrap(),
                                &plan,
                                &mut || check.check(),
                                &mut || check.fast(),
                                &mut |effects| {
                                    update(check, index, |record| {
                                        let value = serde_json::to_value(effects)
                                            .expect("text effects serialize");
                                        for (key, value) in value.as_object().unwrap() {
                                            record[key] = value.clone();
                                        }
                                    });
                                },
                            )?,
                            #[cfg(not(target_os = "linux"))]
                            Prepared::Native(plan) => {
                                platform::execute_native(
                                    &plan,
                                    &mut || check.check(),
                                    &mut progress,
                                )?;
                            }
                            #[cfg(not(target_os = "linux"))]
                            Prepared::Keys(keys) => {
                                shortcuts::send(&mut input, &keys, || check.check())?;
                                progress(1);
                            }
                            Prepared::Pointer(action) => {
                                pointer_action(action, displays, check)?;
                                progress(1);
                            }
                        };
                        Ok(())
                    })();
                    if let Err(error) = execution {
                        update(check, index, |r| {
                            r["status"] = json!("partial_unknown");
                            r["error"] = json!(format!("{error:#}"));
                            #[cfg(target_os = "linux")]
                            if let Some(facts) = linux_text::failure_facts(&error) {
                                r["completedNativeUnits"] = json!(facts.completed_units);
                                r["currentUnitUncertain"] =
                                    json!(facts.current_unit_uncertain);
                                if facts.cleanup_failed {
                                    r["cleanupFailure"] = json!(format!("{error:#}"));
                                }
                            }
                            #[cfg(not(target_os = "linux"))]
                            if let Some(facts) =
                                error.downcast_ref::<platform::NativeError>()
                            {
                                r["currentUnitUncertain"] = json!(facts.uncertain);
                                if facts.cleanup_failed {
                                    r["cleanupFailure"] = json!(format!("{error:#}"));
                                }
                            }
                        });
                        invalidate_frame();
                        return Err(error);
                    }
                    update(check, index, |r| {
                        r["phase"] = json!("complete");
                        r["status"] = json!("dispatched_unverified");
                        r["currentUnitUncertain"] = json!(false);
                    });
                    check
                        .effects
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .completed = index + 1;
                    if let Some(progress) = &check.progress {
                        progress.store(index + 1, Ordering::SeqCst);
                    }
                }
                Ok(())
            });
            #[cfg(target_os = "linux")]
            if let Some(session) = keyboard.as_mut() {
                return finish_outcome(&check.effects, total, outcome, || {
                    session.finish()
                });
            }
            outcome
        });
        Ok(check
            .effects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .report(
                batch.then_some(total),
                result.err().map(|e| format!("{e:#}")),
            ))
    }

    // Finalize regardless of primary success/failure, with the native context still
    // alive outside the dispatch unwind boundary. Drop is only a last-resort backup.
    #[cfg(any(test, target_os = "linux"))]
    fn finish_outcome(
        effects: &Mutex<Effects>,
        total: usize,
        outcome: anyhow::Result<()>,
        finish: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        {
            let mut effects = effects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            effects.cleanup_phase = true;
            if effects.completed == total {
                effects.current = None;
            }
        }
        match native_boundary(finish) {
            Err(error) => {
                effects
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .cleanup_failure = Some(format!("{error:#}"));
                outcome.and(Err(error))
            }
            Ok(()) => {
                effects
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .cleanup_phase = false;
                outcome
            }
        }
    }

    fn preflight_pointer(
        action: &Action,
        displays: &[Display],
        check: &Check,
    ) -> anyhow::Result<()> {
        let display = match action {
            Action::Move { frame, x, y } | Action::Click { frame, x, y, .. } => {
                coordinate_frame(frame, *x, *y, displays, check)?.display
            }
            Action::Drag {
                frame,
                x,
                y,
                to_x,
                to_y,
            } => {
                let start = coordinate_frame(frame, *x, *y, displays, check)?;
                coordinate_frame(frame, *to_x, *to_y, displays, check)?;
                start.display
            }
            Action::Scroll { .. } => {
                #[cfg(target_os = "linux")]
                ensure!(
                    displays.len() == 1,
                    "Wayland pointer control requires exactly one output"
                );
                displays.first().context("No display")?.clone()
            }
            _ => unreachable!(),
        };
        #[cfg(target_os = "linux")]
        linux_pointer::preflight(&display, || check.check())?;
        #[cfg(not(target_os = "linux"))]
        let _ = display;
        Ok(())
    }
}
