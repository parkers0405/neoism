use futures::{future::BoxFuture, FutureExt};
use neoism_agent_composition::*;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

#[derive(Default)]
struct PendingHost {
    active: Arc<AtomicUsize>,
    cancellation: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>>,
}

struct TreeHost(usize);

fn tree(depth: usize, leaf: i32) -> Value {
    (0..depth).fold(json!(leaf), |v, i| if i % 2 == 0 {
        Value::Object([("c".into(), v)].into_iter().collect())
    } else { Value::Array(vec![v]) })
}

impl ToolHost for TreeHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        ["get", "put"].map(|name| ToolDescriptor {
            path: format!("fixture.{name}"), description: name.into(), signature: "(json)".into(),
        }).into()
    }
    fn call(&self, path: String, input: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        let depth = self.0;
        async move {
            if path == "fixture.get" { return Ok(tree(depth, 0)); }
            assert_eq!(input, tree(depth, 42));
            Ok(input)
        }.boxed()
    }
}

#[tokio::test]
async fn value_depth_round_trip_and_checkpoint() {
    for depth in [64, 65, 256] {
        let host = Arc::new(TreeHost(depth));
        let code = format!(r#"
            const seen = new Set();
            const root = await tools.fixture.get({{}});
            let node = root;
            for (let i = {depth}; i > 1; i--) node = i % 2 ? node.c : node[0];
            node.c = 42;
            const edited = await tools.fixture.put(JSON.parse(JSON.stringify(root)));
            suspend();
            return edited;
        "#);
        let bytes = match start_durable(&code, host.clone(), Limits::default(), cancel()).await {
            DurableOutcome::Suspended(bytes) => bytes,
            DurableOutcome::Finished(r) => panic!("depth {depth}: {:?}", r.error),
        };
        let DurableOutcome::Finished(r) = resume_durable(&bytes, host.clone(), Limits::default(), cancel()).await else { panic!() };
        assert!(r.ok, "depth {depth}: {:?}", r.error);
        assert_eq!(r.value, tree(depth, 42));
        let code = format!("let v=42; for(let i=0;i<{depth};i++) v=i%2?[v]:{{c:v}}; return v;");
        let result = execute(&code, host, Limits::default(), cancel()).await;
        assert_eq!(result.value, tree(depth, 42), "{:?}", result.error);
        let callbacks = code.replace("return v;", "return JSON.parse(JSON.stringify(v,(k,x)=>x),(k,x)=>x);");
        let result = execute(&callbacks, Arc::new(TreeHost(depth)), Limits::default(), cancel()).await;
        assert_eq!(result.value, tree(depth, 42), "{:?}", result.error);
    }
}

#[tokio::test]
async fn value_depth_errors_depend_on_boundary() {
    let host = Arc::new(TreeHost(257));
    for (boundary, kind) in [("return v;", "range"), ("return JSON.stringify(v);", "range"),
        ("return await tools.fixture.put(v);", "type"), ("return await tools.fixture.get({});", "type")] {
        let code = format!("let v=1; for(let i=0;i<257;i++) v=[v]; {boundary}");
        let error = execute(&code, host.clone(), Limits::default(), cancel()).await.error.unwrap();
        assert_eq!(error.kind, kind, "{boundary}: {error:?}");
        assert!(error.message.contains("256"));
    }
    let cycle = execute("const a=[]; a.push(a); return a;", host, Limits::default(), cancel()).await;
    assert!(cycle.error.unwrap().message.contains("Cyclic"));
}
impl ToolHost for PendingHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            path: "test.wait".into(),
            description: "wait forever".into(),
            signature: "(json) => json".into(),
        }]
    }
    fn call(
        &self,
        _: String,
        _: Value,
        cancel: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        *self.cancellation.lock().unwrap() = Some(cancel);
        let active = self.active.clone();
        async move {
            struct Guard(Arc<AtomicUsize>);
            impl Drop for Guard {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            active.fetch_add(1, Ordering::SeqCst);
            let _guard = Guard(active);
            futures::future::pending().await
        }
        .boxed()
    }
}
fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}
#[tokio::test]
async fn dropping_execution_aborts_owned_tasks() {
    let host = Arc::new(PendingHost::default());
    let h = host.clone();
    let task = tokio::spawn(async move {
        execute(
            "return await tools.test.wait({});",
            h,
            Limits::default(),
            cancel(),
        )
        .await
    });
    for _ in 0..100 {
        if host.active.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(host.active.load(Ordering::SeqCst), 1);
    task.abort();
    let _ = task.await;
    for _ in 0..100 {
        if host.active.load(Ordering::SeqCst) == 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(host.active.load(Ordering::SeqCst), 0);
    assert!(host
        .cancellation
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .load(Ordering::SeqCst));
}
#[tokio::test]
async fn noncooperative_host_future_is_dropped() {
    let host = Arc::new(PendingHost::default());
    let r = execute(
        "return await tools.test.wait({});",
        host.clone(),
        Limits {
            wall_clock: Some(Duration::from_millis(15)),
            cleanup_timeout: Duration::from_millis(15),
            ..Limits::default()
        },
        cancel(),
    )
    .await;
    assert!(!r.ok);
    assert_eq!(host.active.load(Ordering::SeqCst), 0);
    assert_eq!(r.tool_calls[0].status, "interrupted");
}
#[tokio::test]
async fn interactive_fuel_replenishes_across_large_work_and_resume() {
    let limits = Limits::default();
    assert!(limits.wall_clock.is_none() && limits.max_steps.is_none());
    let host = Arc::new(PendingHost::default());
    let code = "let i=0; while (i<25000) i++; const s = 'a'.repeat(150000); suspend(); return JSON.parse(JSON.stringify(`${s}${i}`)).length;";
    let DurableOutcome::Suspended(bytes) = start_durable(code, host.clone(), limits.clone(), cancel()).await else { panic!("expected suspension past 100k") };
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(saved["heap"]["steps"].as_u64().unwrap() > 100_000);
    let DurableOutcome::Finished(result) = resume_durable(&bytes, host, limits, cancel()).await else { panic!() };
    assert_eq!(result.value, 150005, "{:?}", result.error);
}

#[tokio::test]
async fn temporary_bytes_are_not_retained_heap_or_a_lifetime_limit() {
    let host = Arc::new(PendingHost::default());
    let limits = Limits::default();
    let code = "let i=0; let s=''; const url=new URL('https://example.org'); while(i<300) { s='a'.repeat(65536); i++; } suspend(); while(i<600) { s='b'.repeat(65536); i++; } return i;";
    let DurableOutcome::Suspended(bytes) = start_durable(code, host.clone(), limits.clone(), cancel()).await else { panic!("cumulative work must not stop execution") };
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(saved["heap"]["allocated"].as_u64().unwrap() > 16 * 1024 * 1024);
    let DurableOutcome::Finished(result) = resume_durable(&bytes, host.clone(), limits.clone(), cancel()).await else { panic!() };
    assert_eq!(result.value, 600, "{:?}", result.error);
    let restricted = Limits { max_data_bytes: Some(16 * 1024 * 1024), ..limits };
    let result = execute(code.split("suspend").next().unwrap(), host, restricted, cancel()).await;
    assert_eq!(result.error.unwrap().kind, "limit");
}

#[tokio::test]
async fn legacy_checkpoint_keeps_finite_policy_and_refreshes_scheduler() {
    let host = Arc::new(PendingHost::default());
    let DurableOutcome::Suspended(bytes) = start_durable("suspend(); return 7;", host.clone(), Limits::default(), cancel()).await else { panic!() };
    let mut old: Value = serde_json::from_slice(&bytes).unwrap();
    old["limits"]["max_steps"] = json!(100_000);
    old["limits"]["max_data_bytes"] = json!(16 * 1024 * 1024);
    old["limits"]["wall_clock"] = json!({"secs":119,"nanos":0});
    let DurableOutcome::Finished(result) = resume_durable(&serde_json::to_vec(&old).unwrap(), host, Limits::default(), cancel()).await else { panic!() };
    assert_eq!(result.value, 7, "{:?}", result.error);
}

#[tokio::test]
async fn synchronous_spin_yields_for_cancellation() {
    let flag = cancel();
    let f = flag.clone();
    let host = Arc::new(PendingHost::default());
    let active = host.active.clone();
    tokio::spawn(async move {
        while active.load(Ordering::SeqCst) == 0 { tokio::task::yield_now().await; }
        f.store(true, Ordering::SeqCst);
    });
    let r = execute(
        "tools.test.wait({}); try {while(true){}} catch(e){return 1;}",
        host,
        Limits::default(),
        flag,
    )
    .await;
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "cancelled");
}
#[tokio::test]
async fn parser_and_runtime_depth_are_bounded() {
    let host = Arc::new(PendingHost::default());
    for code in [
        format!("return {}0{};", "(".repeat(300), ")".repeat(300)),
        format!("return {}0;", "!\n".repeat(10000)),
        format!("{}return 0;", "if(true);else ".repeat(400)),
    ] {
        let r = execute(&code, host.clone(), Limits::default(), cancel()).await;
        assert!(!r.ok);
        assert_eq!(r.error.unwrap().kind, "limit");
    }
    let r = execute(
        "let x=[];for(let i=0;i<100;i++){x=[x];}return 1;",
        host.clone(),
        Limits { max_depth: 32, ..Limits::default() },
        cancel(),
    )
    .await;
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "limit");
    let r = execute(
        "return 1;",
        host,
        Limits {
            max_source_bytes: 3,
            ..Limits::default()
        },
        cancel(),
    )
    .await;
    assert!(!r.ok);
}
#[tokio::test]
async fn utf8_and_source_locations() {
    let host = Arc::new(PendingHost::default());
    let r = execute(
        "\n\nreturn nonexistent;",
        host.clone(),
        Limits::default(),
        cancel(),
    )
    .await;
    assert_eq!(r.error.unwrap().line, Some(3));
    let r = execute("\nreturn (;", host.clone(), Limits::default(), cancel()).await;
    assert_eq!(r.error.unwrap().line, Some(2));
    let half = execute("return '🎉'.slice(0,1);", host.clone(), Limits::default(), cancel()).await;
    assert_eq!(half.error.unwrap().kind, "type");
    let r = execute(
        "console.log('🎉'.repeat(50));return '🎉x'.slice(0,2);",
        host,
        Limits {
            max_log_bytes: 7,
            ..Limits::default()
        },
        cancel(),
    )
    .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.value, json!("🎉"));
    assert!(r.truncated);
    assert_eq!(r.logs[0], "🎉");
}
#[tokio::test]
async fn call_record_input_retention_is_bounded() {
    let r = execute(
        "tools.test.wait({data:'a'.repeat(1000)});return 1;",
        Arc::new(PendingHost::default()),
        Limits {
            max_output_bytes: 32,
            ..Limits::default()
        },
        cancel(),
    )
    .await;
    assert!(r.ok, "{:?}", r.error);
    assert!(r.truncated);
    assert_eq!(r.tool_calls[0].input, Value::Null);
    assert_eq!(r.tool_calls[0].status, "interrupted");
}
#[tokio::test]
async fn expression_target_and_coercive_equality_rejected_before_effects() {
    for code in [
        "tools.test.wait({}); let a={}; a['x'+'y']=1;return 1;",
        "tools.test.wait({});return 1=='1';",
        "tools.test.wait({});return 1!='1';",
    ] {
        let host = Arc::new(PendingHost::default());
        let r = execute(code, host.clone(), Limits::default(), cancel()).await;
        assert!(!r.ok);
        assert!(r.tool_calls.is_empty());
        assert!(host.cancellation.lock().unwrap().is_none());
    }
    let result = execute("function eq(x) { return x == 1; } return [eq(1n), 2n != 1, 1 == 1n];",
        Arc::new(PendingHost::default()), Limits::default(), cancel()).await;
    assert_eq!(result.value, json!([true, true, true]));
}
