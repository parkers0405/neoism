use futures::future::{pending, BoxFuture};
use neoism_agent_composition::*;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use tokio::sync::Notify;

#[derive(Default)]
struct Host {
    starts: AtomicUsize,
    attaches: AtomicUsize,
    remote_cancels: AtomicUsize,
    ordinary_open: AtomicUsize,
    observing: Arc<Notify>,
    observer_dropped: Arc<AtomicBool>,
    submission_cancel: Mutex<Option<Arc<AtomicBool>>>,
    pause_on_ready: Option<PauseHandle>,
    pause_on_observe: Option<PauseHandle>,
    unacknowledged_start: bool,
    reject_start: bool,
    reject_attach: bool,
}

struct Watch(Arc<AtomicBool>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        ["demo.open", "demo.ready", "demo.pending"].into_iter().map(|path| ToolDescriptor {
            path: path.into(),
            description: String::new(),
            signature: String::new(),
        }).collect()
    }

    fn call(&self, path: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        match path.as_str() {
            "demo.open" => {
                self.ordinary_open.fetch_add(1, Ordering::Relaxed);
                Box::pin(async { Ok(json!(0)) })
            }
            "demo.ready" => {
                let observing = self.observing.clone();
                let pause = self.pause_on_ready.clone();
                Box::pin(async move {
                    observing.notified().await;
                    if let Some(pause) = pause { pause.request(); }
                    Ok(Value::Null)
                })
            }
            "demo.pending" => {
                self.observing.notify_one();
                Box::pin(pending())
            }
            _ => unreachable!(),
        }
    }

    fn start_durable_call(
        &self,
        path: &str,
        _: &Value,
        cancel: Arc<AtomicBool>,
    ) -> Option<BoxFuture<'static, Result<DurableHostCall, String>>> {
        if path != "demo.open" { return None; }
        self.starts.fetch_add(1, Ordering::Relaxed);
        *self.submission_cancel.lock().unwrap() = Some(cancel);
        let observing = self.observing.clone();
        let observer_dropped = self.observer_dropped.clone();
        let pause = self.pause_on_observe.clone();
        let reject = self.reject_start;
        let unacknowledged = self.unacknowledged_start;
        Some(Box::pin(async move {
            if unacknowledged {
                observing.notify_one();
                return pending().await;
            }
            if reject { return Err("start rejected".into()); }
            Ok(DurableHostCall {
                handle: "provider-operation-42".into(),
                result: Box::pin(async move {
                    let _watch = Watch(observer_dropped);
                    observing.notify_one();
                    if let Some(pause) = pause { pause.request(); }
                    pending().await
                }),
            })
        }))
    }

    fn reattach_durable_call(&self, path: &str, handle: &str) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!(path, "demo.open");
        assert_eq!(handle, "provider-operation-42");
        self.attaches.fetch_add(1, Ordering::Relaxed);
        let reject = self.reject_attach;
        Box::pin(async move {
            if reject { Err("operation expired".into()) } else { Ok(json!(21)) }
        })
    }

    fn cancel_durable_call(&self, _: &str, _: &str) -> BoxFuture<'static, ()> {
        self.remote_cancels.fetch_add(1, Ordering::Relaxed);
        Box::pin(async {})
    }
}

fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }

fn finished(value: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = value else { panic!("expected completion") };
    result
}

fn suspended(value: DurableOutcome) -> Vec<u8> {
    match value {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected checkpoint, got {result:?}"),
    }
}

#[tokio::test]
async fn generator_aliases_resume_after_yield_without_replaying_the_body() {
    let code = r#"
        let entered = 0;
        function* sequence(start) {
            entered += 1;
            let n = start;
            yield n++;
            yield n++;
            return n;
        }
        const iterator = sequence(40);
        const aliases = [iterator];
        const next = aliases[0].next;
        const lazy = entered === 0;
        const first = iterator.next();
        suspend();
        const second = next();
        const last = aliases[0].next();
        const exhausted = iterator.next();
        return [lazy, iterator === aliases[0], first, second, last,
                exhausted.done, exhausted.value === undefined, entered];
    "#;
    let limits = Limits::default();
    let bytes = suspended(start_durable(code, Arc::new(Host::default()), limits.clone(), cancel()).await);
    let result = finished(resume_durable(&bytes, Arc::new(Host::default()), limits, cancel()).await);
    assert!(result.ok, "{result:?}");
    assert_eq!(result.value, json!([
        true, true, {"value": 40, "done": false}, {"value": 41, "done": false},
        {"value": 42, "done": true}, true, true, 1
    ]));
    assert!(result.tool_calls.is_empty());
}

#[tokio::test]
async fn transfers_a_pending_call_to_a_fresh_host_without_replaying_or_readmitting() {
    let host = Arc::new(Host::default());
    let limits = Limits { max_calls: 2, ..Limits::default() };
    let bytes = suspended(start_durable(
        "const p = tools.demo.open({}); await tools.demo.ready({}); suspend(); return (await p) + (await p);",
        host.clone(), limits.clone(), cancel(),
    ).await);
    assert_eq!(host.starts.load(Ordering::Relaxed), 1);
    assert_eq!(host.ordinary_open.load(Ordering::Relaxed), 0);
    assert!(host.submission_cancel.lock().unwrap().as_ref().unwrap().load(Ordering::Relaxed));
    assert!(host.observer_dropped.load(Ordering::Relaxed));
    let mut saved: Value = serde_json::from_slice(&bytes).unwrap();
    let version = saved["format"].as_str().unwrap().strip_suffix("/5+raw-reasons").unwrap().to_owned();
    assert_eq!(saved["heap"]["promises"][0]["Pending"]["record"], 0);
    // A /3 checkpoint has this same pending-handle representation, without a run ID.
    saved["format"] = json!(format!("{version}/3"));
    saved.as_object_mut().unwrap().remove("run_id");
    let bytes = serde_json::to_vec(&saved).unwrap();
    drop(host);

    let resumed = Arc::new(Host::default());
    let result = finished(resume_durable(&bytes, resumed.clone(), limits, cancel()).await);
    assert!(result.ok, "{result:?}");
    assert_eq!(result.value.as_f64(), Some(42.0));
    assert_eq!(resumed.attaches.load(Ordering::Relaxed), 1);
    assert_eq!(resumed.starts.load(Ordering::Relaxed), 0);
    assert_eq!(resumed.ordinary_open.load(Ordering::Relaxed), 0);
    assert_eq!(result.tool_calls.len(), 2);
    assert_eq!(result.tool_calls[0].id, "call_1");
    assert_eq!(result.tool_calls[0].status, "completed");
}

#[tokio::test]
async fn requested_pause_parks_an_accepted_call_and_expired_handle_never_replays() {
    let pause = PauseHandle::default();
    let host = Arc::new(Host { pause_on_ready: Some(pause.clone()), ..Host::default() });
    let limits = Limits::default();
    let bytes = suspended(start_durable_with_pause(
        "const p = tools.demo.open({}); await tools.demo.ready({}); return await p;",
        host, limits.clone(), cancel(), &pause,
    ).await);
    let resumed = Arc::new(Host { reject_attach: true, ..Host::default() });
    let result = finished(resume_durable(&bytes, resumed.clone(), limits, cancel()).await);
    assert_eq!(result.error.unwrap().message, "operation expired");
    assert_eq!(result.tool_calls[0].status, "error");
    assert_eq!(resumed.attaches.load(Ordering::Relaxed), 1);
    assert_eq!(resumed.starts.load(Ordering::Relaxed), 0);
    assert_eq!(resumed.ordinary_open.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn ordinary_execute_does_not_opt_in_and_a_selected_start_never_falls_back() {
    let host = Arc::new(Host { reject_start: true, ..Host::default() });
    let code = "return await tools.demo.open({});";
    let ordinary = execute(code, host.clone(), Limits::default(), cancel()).await;
    assert!(ordinary.ok, "{ordinary:?}");
    assert_eq!(host.starts.load(Ordering::Relaxed), 0);
    let durable = finished(start_durable(code, host.clone(), Limits::default(), cancel()).await);
    assert_eq!(durable.error.unwrap().message, "start rejected");
    assert_eq!(host.starts.load(Ordering::Relaxed), 1);
    assert_eq!(host.ordinary_open.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn ordinary_pending_work_blocks_capture_and_settled_checkpoints_keep_legacy_wire_shape() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let failed = finished(start_durable(
        "const p = tools.demo.pending({}); await tools.demo.ready({}); suspend();", host.clone(), limits.clone(), cancel(),
    ).await);
    let error = failed.error.unwrap();
    assert_eq!(error.kind, "checkpoint");
    assert!(error.message.contains("call_1 (demo.pending)"));

    let bytes = suspended(start_durable(
        "const p = tools.demo.open({}); await p; suspend(); return await p;",
        Arc::new(SettledHost), limits.clone(), cancel(),
    ).await);
    let mut saved: Value = serde_json::from_slice(&bytes).unwrap();
    let format = saved["format"].as_str().unwrap().strip_suffix("/5+raw-reasons").unwrap().to_owned();
    assert_eq!(saved["heap"]["promises"][0]["Ok"]["Num"], 21_f64.to_bits());
    saved["format"] = json!(format!("{format}/2"));
    saved.as_object_mut().unwrap().remove("run_id");
    let v2 = finished(resume_durable(
        &serde_json::to_vec(&saved).unwrap(), Arc::new(SettledHost), limits.clone(), cancel(),
    ).await);
    assert!(v2.ok, "{v2:?}");
    assert_eq!(v2.value.as_f64(), Some(21.0));

    saved["format"] = json!(format!("{format}/1"));
    saved.as_object_mut().unwrap().remove("frames");
    saved["next"] = json!(3);
    let legacy = finished(resume_durable(
        &serde_json::to_vec(&saved).unwrap(), Arc::new(SettledHost), limits, cancel(),
    ).await);
    assert!(legacy.ok, "{legacy:?}");
    assert_eq!(legacy.value.as_f64(), Some(21.0));
}

#[tokio::test]
async fn a_committed_but_unacknowledged_start_blocks_capture() {
    let host = Arc::new(Host { unacknowledged_start: true, ..Host::default() });
    let result = finished(start_durable(
        "const p = tools.demo.open({}); await tools.demo.ready({}); suspend();",
        host.clone(), Limits::default(), cancel(),
    ).await);
    let error = result.error.unwrap();
    assert_eq!(error.kind, "checkpoint");
    assert!(error.message.contains("call_1 (demo.open)"));
    assert_eq!(host.starts.load(Ordering::Relaxed), 1);
    assert_eq!(host.attaches.load(Ordering::Relaxed), 0);
    assert_eq!(host.remote_cancels.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn pausing_with_an_occupied_permit_preserves_queued_and_accepted_calls_separately() {
    let limits = Limits { concurrency: 1, max_calls: 2, ..Limits::default() };
    let pause = PauseHandle::default();
    let initial = Arc::new(Host { pause_on_observe: Some(pause.clone()), ..Host::default() });
    let bytes = suspended(start_durable_with_pause(
        "const first = tools.demo.open({}); const second = tools.demo.open({n:2});
         return [await first, await second, await second];",
        initial.clone(), limits.clone(), cancel(), &pause,
    ).await);
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved["heap"]["promises"][0]["Pending"]["record"], 0);
    assert_eq!(saved["heap"]["promises"][1]["Queued"]["record"], 1);
    assert_eq!(initial.starts.load(Ordering::Relaxed), 1);
    assert!(initial.observer_dropped.load(Ordering::Relaxed));
    assert_eq!(initial.remote_cancels.load(Ordering::Relaxed), 0);

    let resumed = Arc::new(Host { reject_start: true, ..Host::default() });
    let result = finished(resume_durable(&bytes, resumed.clone(), limits, cancel()).await);
    assert_eq!(result.error.unwrap().message, "start rejected");
    assert_eq!(resumed.attaches.load(Ordering::Relaxed), 1);
    assert_eq!(resumed.starts.load(Ordering::Relaxed), 1);
    assert_eq!(resumed.ordinary_open.load(Ordering::Relaxed), 0);
    assert_eq!(result.tool_calls.len(), 2);
    assert_eq!(result.tool_calls[0].status, "completed");
    assert_eq!(result.tool_calls[1].id, "call_2");
    assert_eq!(result.tool_calls[1].input, json!({"n": 2}));
    assert_eq!(result.tool_calls[1].status, "error");
}

struct SettledHost;

impl ToolHost for SettledHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { Host::default().catalog() }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async { Ok(json!(21)) })
    }
}

#[derive(Default)]
struct ReadHost {
    pause: Option<PauseHandle>,
    dropped: Arc<AtomicBool>,
    attempts: Mutex<Vec<(ReplayCallKey, ReplayAttempt)>>,
    no_opt_in: bool,
    permission_denied: bool,
    ordinary: AtomicUsize,
}

impl ToolHost for ReadHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            path: "demo.read".into(), description: String::new(), signature: String::new(),
        }]
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        self.ordinary.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(json!("ordinary")) })
    }

    fn allows_read_replay(&self, path: &str, input: &Value) -> bool {
        path == "demo.read" && input == &json!({"item":"original"}) && !self.no_opt_in
    }

    fn call_replayable_read(
        &self, key: ReplayCallKey, attempt: ReplayAttempt, path: String, input: Value,
        cancel: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        assert!(self.allows_read_replay(&path, &input));
        self.attempts.lock().unwrap().push((key, attempt));
        let pause = self.pause.clone();
        let dropped = self.dropped.clone();
        let deny = self.permission_denied;
        Box::pin(async move {
            let _watch = Watch(dropped);
            assert!(!cancel.load(Ordering::Relaxed));
            if deny {
                return Err("current permission denied".into());
            }
            if let Some(pause) = pause {
                pause.request();
                pending().await
            } else {
                Ok(input["item"].clone())
            }
        })
    }
}

#[tokio::test]
async fn queued_first_dispatch_uses_original_input_and_current_host_mode_and_permission() {
    let limits = Limits { max_calls: 1, ..Limits::default() };
    let initial = Arc::new(ReadHost { no_opt_in: true, ..ReadHost::default() });
    // On the current-thread runtime this short script reaches suspend before a
    // spawned worker runs, even though the semaphore has a free permit.
    let bytes = suspended(start_durable(
        "const args = {item:'original'}; const p = tools.demo.read(args);
         args.item = 'changed'; suspend(); return [await p, await p];",
        initial.clone(), limits.clone(), cancel(),
    ).await);
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(saved["format"].as_str().unwrap().ends_with("/8+raw-reasons"));
    assert_eq!(saved["heap"]["promises"][0]["Queued"]["record"], 0);
    assert_eq!(initial.ordinary.load(Ordering::Relaxed), 0);
    assert!(initial.attempts.lock().unwrap().is_empty());

    for (no_opt_in, permission_denied) in [(false, false), (false, true), (true, false)] {
        let host = Arc::new(ReadHost { no_opt_in, permission_denied, ..ReadHost::default() });
        let result = finished(resume_durable(&bytes, host.clone(), limits.clone(), cancel()).await);
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].id, "call_1");
        assert_eq!(result.tool_calls[0].input, json!({"item": "original"}));
        let attempts = host.attempts.lock().unwrap();
        assert_eq!(host.ordinary.load(Ordering::Relaxed), usize::from(no_opt_in));
        if no_opt_in {
            assert!(attempts.is_empty());
            assert_eq!(result.value, json!(["ordinary", "ordinary"]));
        } else {
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].0.call_number, 1);
            assert_eq!(attempts[0].1, ReplayAttempt::Initial);
            if permission_denied {
                assert_eq!(result.error.unwrap().message, "current permission denied");
            } else {
                assert_eq!(result.value, json!(["original", "original"]));
            }
        }
    }

    let host = Arc::new(ReadHost::default());
    let cancelled = Arc::new(AtomicBool::new(true));
    let result = finished(resume_durable(&bytes, host.clone(), limits.clone(), cancelled).await);
    assert_eq!(result.error.unwrap().kind, "cancelled");
    let expired = Limits { wall_clock: Some(std::time::Duration::ZERO), ..limits };
    let result = finished(resume_durable(&bytes, host.clone(), expired, cancel()).await);
    assert_eq!(result.error.unwrap().kind, "timeout");
    assert_eq!(host.ordinary.load(Ordering::Relaxed), 0);
    assert!(host.attempts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn queued_records_are_validated_and_remain_charged_after_resume() {
    let limits = Limits { max_calls: 1, ..Limits::default() };
    let bytes = suspended(start_durable(
        "const p = tools.demo.read({item:'original'}); suspend();
         await p; return await tools.demo.read({});",
        Arc::new(ReadHost::default()), limits.clone(), cancel(),
    ).await);
    let host = Arc::new(ReadHost::default());
    let mut invalid: Value = serde_json::from_slice(&bytes).unwrap();
    invalid["heap"]["promises"][0]["Queued"]["record"] = json!(99);
    let result = finished(resume_durable(
        &serde_json::to_vec(&invalid).unwrap(), host.clone(), limits.clone(), cancel(),
    ).await);
    assert_eq!(result.error.unwrap().kind, "checkpoint");
    assert!(host.attempts.lock().unwrap().is_empty());

    let result = finished(resume_durable(&bytes, host.clone(), limits, cancel()).await);
    assert_eq!(result.error.unwrap().kind, "limit");
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].status, "completed");
    assert_eq!(host.attempts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn read_replays_across_two_pauses_and_settles_the_original_slot_once() {
    let limits = Limits { max_calls: 1, concurrency: 1, ..Limits::default() };
    let pause = PauseHandle::default();
    let initial = Arc::new(ReadHost { pause: Some(pause.clone()), ..ReadHost::default() });
    let first = suspended(start_durable_with_pause(
        "const args = {item:'original'}; const p = tools.demo.read(args); args.item = 'changed'; const result = await p; suspend(); return [result, await p];",
        initial.clone(), limits.clone(), cancel(), &pause,
    ).await);
    let (key, attempt) = initial.attempts.lock().unwrap()[0];
    assert_eq!(attempt, ReplayAttempt::Initial);
    assert_eq!(key.call_number, 1);
    assert!(initial.dropped.load(Ordering::Relaxed));

    let pause = PauseHandle::default();
    let second_host = Arc::new(ReadHost { pause: Some(pause.clone()), ..ReadHost::default() });
    let second = suspended(resume_durable_with_pause(
        &first, &Value::Null, second_host.clone(), limits.clone(), cancel(), &pause,
    ).await);
    assert_eq!(*second_host.attempts.lock().unwrap(), [(key, ReplayAttempt::Resumed)]);
    assert!(second_host.dropped.load(Ordering::Relaxed));

    let third_host = Arc::new(ReadHost::default());
    let settled = suspended(resume_durable(&second, third_host.clone(), limits.clone(), cancel()).await);
    assert_eq!(*third_host.attempts.lock().unwrap(), [(key, ReplayAttempt::Resumed)]);
    let final_host = Arc::new(ReadHost::default());
    let result = finished(resume_durable(&settled, final_host.clone(), limits, cancel()).await);
    assert!(result.ok, "{result:?}");
    assert_eq!(result.value, json!(["original", "original"]));
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].id, "call_1");
    assert_eq!(result.tool_calls[0].status, "completed");
    assert!(final_host.attempts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn restored_read_rechecks_opt_in_and_authority_without_fallback() {
    for (no_opt_in, message) in [(true, "no longer opts"), (false, "current permission denied")] {
        let limits = Limits::default();
        let pause = PauseHandle::default();
        let host = Arc::new(ReadHost { pause: Some(pause.clone()), ..ReadHost::default() });
        let bytes = suspended(start_durable_with_pause(
            "try { return await tools.demo.read({item:'original'}); } catch (e) { return e.message; }",
            host, limits.clone(), cancel(), &pause,
        ).await);
        let host = Arc::new(ReadHost { no_opt_in, permission_denied: true, ..ReadHost::default() });
        let result = finished(resume_durable(&bytes, host.clone(), limits, cancel()).await);
        assert!(result.ok, "{result:?}");
        assert!(result.value.as_str().unwrap().contains(message));
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].status, "error");
        assert_eq!(host.attempts.lock().unwrap().len(), usize::from(!no_opt_in));
        assert_eq!(host.ordinary.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn restored_read_still_counts_against_the_original_call_budget() {
    let limits = Limits { max_calls: 1, ..Limits::default() };
    let pause = PauseHandle::default();
    let host = Arc::new(ReadHost { pause: Some(pause.clone()), ..ReadHost::default() });
    let code = "await tools.demo.read({item:'original'}); return await tools.demo.read({});";
    let immediate = execute("return await tools.demo.read({item:'original'});", host.clone(), limits.clone(), cancel()).await;
    assert_eq!(immediate.value, json!("ordinary"));
    assert!(host.attempts.lock().unwrap().is_empty());

    let bytes = suspended(start_durable_with_pause(code, host, limits.clone(), cancel(), &pause).await);
    let host = Arc::new(ReadHost::default());
    let result = finished(resume_durable(&bytes, host.clone(), limits, cancel()).await);
    assert_eq!(result.error.unwrap().kind, "limit");
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(host.attempts.lock().unwrap().len(), 1);
    assert_eq!(host.ordinary.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn expired_or_invalid_replay_snapshot_never_dispatches() {
    let limits = Limits::default();
    let pause = PauseHandle::default();
    let host = Arc::new(ReadHost { pause: Some(pause.clone()), ..ReadHost::default() });
    let bytes = suspended(start_durable_with_pause(
        "return await tools.demo.read({item:'original'});",
        host, limits.clone(), cancel(), &pause,
    ).await);
    let host = Arc::new(ReadHost::default());
    let expired = Limits { wall_clock: Some(std::time::Duration::ZERO), ..limits.clone() };
    assert!(!finished(resume_durable(&bytes, host.clone(), expired, cancel()).await).ok);

    let mut invalid: Value = serde_json::from_slice(&bytes).unwrap();
    invalid["heap"]["promises"][0]["Replay"]["record"] = json!(99);
    let result = finished(resume_durable(
        &serde_json::to_vec(&invalid).unwrap(), host.clone(), limits, cancel(),
    ).await);
    assert_eq!(result.error.unwrap().kind, "checkpoint");
    assert!(host.attempts.lock().unwrap().is_empty());
}