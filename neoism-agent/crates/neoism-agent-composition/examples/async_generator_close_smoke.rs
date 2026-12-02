//! One focused executable for native async generator early loop close.
use futures::future::{pending, BoxFuture};
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, start_durable_with_pause,
    validate_checkpoint, DurableHostCall, DurableOutcome, ExecutionResult, Limits, PauseHandle, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, Arc};

#[derive(Default)]
struct Host {
    pause: Option<PauseHandle>,
    starts: AtomicUsize,
    attaches: AtomicUsize,
}
impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor { path: "demo.close".into(), description: "Local fixture".into(), signature: "tools.demo.close({})".into() }]
    }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected non-durable dispatch")
    }
    fn start_durable_call(&self, path: &str, _: &Value, _: Arc<AtomicBool>) -> Option<BoxFuture<'static, Result<DurableHostCall, String>>> {
        assert_eq!(path, "demo.close");
        let pause = self.pause.clone().unwrap();
        self.starts.fetch_add(1, Ordering::SeqCst);
        Some(Box::pin(async move {
            Ok(DurableHostCall { handle: "cleanup".into(), result: Box::pin(async move { pause.request(); pending().await }) })
        }))
    }
    fn reattach_durable_call(&self, path: &str, handle: &str) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!((path, handle), ("demo.close", "cleanup"));
        self.attaches.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(json!(5)) })
    }
}
fn cancel() -> Arc<AtomicBool> { Arc::new(false.into()) }
fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected pause") };
    result
}
fn suspended(outcome: DurableOutcome) -> Vec<u8> {
    match outcome {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected pause: {result:?}"),
    }
}
fn expect(result: ExecutionResult, expected: Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let limits = Limits::default();
    let host = Arc::new(Host::default());
    let source = include_str!("fixtures/async_generator_close_smoke.js");
    let expected = json!([4,10,[1,"close","after","resumed","fail","cleanup","fail","body","close","close"]]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), expected.clone());
    if let Some(reference) = std::env::args_os().nth(1) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures/async_generator_close_smoke.js");
        let output = std::process::Command::new(reference).arg(path).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success());
        let data = stdout.lines().find_map(|line| line.strip_prefix("ok: ")).unwrap_or_else(|| panic!("{stdout}"));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
        println!("PsychoScript 0.1.3 matched async_generator_close_smoke.js");
    }

    let pause = PauseHandle::default();
    let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
    let source = r#"
        const payload = {}, trace = [];
        async function* g() {
            try { yield 1; } finally {
                trace.push('start');
                const value = await tools.demo.close({});
                trace.push(value);
                yield suspend();
                trace.push('tail');
            }
        }
        const it = g();
        async function run() { for await (const item of it) return payload; }
        const result = await run();
        const atExit = trace.slice();
        return [result === payload, atExit, (await it.next()).done, trace];
    "#;
    let bytes = suspended(start_durable_with_pause(source, host.clone(), limits.clone(), cancel(), &pause).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    fn close(value: &mut Value) -> Option<&mut Value> {
        match value {
            Value::Object(fields) => {
                if fields.contains_key("AsyncGeneratorPull") {
                    return fields.get_mut("AsyncGeneratorPull")?.get_mut("closing");
                }
                fields.values_mut().find_map(close)
            }
            Value::Array(values) => values.iter_mut().find_map(close),
            _ => None,
        }
    }
    for (key, replacement) in [("origin", json!(999999)), ("prior", json!({"Ok":{"ContinueTo":999999}})),
        ("prior", json!({"Ok":{"Return":{"Object":999999}}}))] {
        let mut bad: Value = serde_json::from_slice(&bytes).unwrap();
        close(&mut bad).unwrap()[key] = replacement;
        let bad = serde_json::to_vec(&bad).unwrap();
        assert!(validate_checkpoint(&bad, &host.catalog(), &limits).is_err());
        assert_eq!(finished(resume_durable_with_value(&bad, &Value::Null, host.clone(), limits.clone(), cancel()).await).error.unwrap().kind, "checkpoint");
        assert_eq!(host.attaches.load(Ordering::SeqCst), 0);
    }
    let mut bad: Value = serde_json::from_slice(&bytes).unwrap();
    *close(&mut bad).unwrap() = Value::Null;
    assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    let bytes = suspended(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &json!(6), host.clone(), limits.clone(), cancel()).await),
        json!([true,["start",5],true,["start",5,"tail"]]));
    assert_eq!(host.starts.load(Ordering::SeqCst), 1);
    assert_eq!(host.attaches.load(Ordering::SeqCst), 1);

    let source = r#"
        const thrown = {}, trace = [];
        async function* g() {
            try { yield 1; } finally { trace.push(suspend()); throw 'cleanup'; }
        }
        try { for await (const item of g()) throw thrown; }
        catch (e) { return [e.value === thrown, trace]; }
    "#;
    let bytes = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &json!(7), host.clone(), limits.clone(), cancel()).await), json!([true,[7]]));
    println!("Async generator loop close smoke passed");
}