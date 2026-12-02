use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("unexpected host call") }
}

async fn verify(source: &str, expected: Value) {
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let stop = || Arc::new(false.into());
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert!(r.ok, "{:?}", r.error); assert_eq!(r.value, expected);
    let durable = source.replace("// CHECKPOINT", "suspend();");
    let DurableOutcome::Suspended(bytes) = start_durable(&durable, host.clone(), limits.clone(), stop()).await else { panic!("missing pause") };
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes, &Value::Null, host, limits, stop()).await else { panic!("second pause") };
    assert!(r.ok, "{:?}", r.error); assert_eq!(r.value, expected);
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    let output = std::process::Command::new(std::env::args_os().nth(1).expect("PsychoScript 0.1.3 reference runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_structured_clone.js")).output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let expected = serde_json::from_str(stdout.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&stdout)).unwrap();
    verify(include_str!("fixtures/reference_structured_clone.js"), expected).await;
    verify("const a = {}; a.err = Error('cycle', {cause:a}); const b = structuredClone(a); // CHECKPOINT\nlet denied = false; try {structuredClone([tools]);} catch(e) {denied = true;} return [a !== b, b.err.cause === b, denied];", json!([true,true,true])).await;
    for limits in [Limits { max_steps: 800, ..Limits::default() }, Limits { max_data_bytes: 48 * 1024, ..Limits::default() }] {
        let host = Arc::new(NoHost);
        let stop = || Arc::new(false.into());
        let control = execute("const a = Array(512); return a.length;", host.clone(), limits.clone(), stop()).await;
        assert!(control.ok, "{:?}", control.error);
        let limited = execute("const a = Array(512); try {structuredClone(a);} catch(e) {} return 1;", host, limits, stop()).await;
        assert_eq!(limited.error.unwrap().kind, "limit");
    }
    println!("structuredClone reference differential, cycle, authority and durable resume passed");
}