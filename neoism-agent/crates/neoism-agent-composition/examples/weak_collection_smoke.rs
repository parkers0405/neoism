use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![ToolDescriptor { path: "echo".into(), description: "JSON only".into(), signature: "echo(input)".into() }] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> { panic!("weak handle escaped to host") }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let source = include_str!("fixtures/reference_weak_collections.js");
    let reference = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_weak_collections.js")).output().unwrap();
    let stdout = String::from_utf8(reference.stdout).unwrap();
    let expected: Value = serde_json::from_str(stdout.trim().strip_prefix("ok: ").expect(&stdout)).unwrap();
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let stop = || Arc::new(false.into());
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let bytes = match start_durable(&source.replace("/* pause */", "suspend();"), host.clone(), limits.clone(), stop()).await {
        DurableOutcome::Suspended(bytes) => bytes, DurableOutcome::Finished(r) => panic!("expected pause: {r:?}"),
    };
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    for invalid in [json!({"Num": 0}), json!({"Object": 999999}), json!({"Promise": 999999})] {
        let mut damaged: Value = serde_json::from_slice(&bytes).unwrap();
        damaged["heap"]["collections"][0]["slots"][0][0] = invalid;
        assert!(validate_checkpoint(&serde_json::to_vec(&damaged).unwrap(), &host.catalog(), &limits).is_err());
    }
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), stop()).await else { panic!("callback replayed") };
    assert_eq!(r.value, expected, "{:?}", r.error);
    for src in ["return {nested:[new WeakMap()]};", "return await tools.echo({nested:[new WeakSet()]});", "return new Set([1]).union(new WeakSet());", "return Array.from(new WeakMap());"] {
        let r = execute(src, host.clone(), limits.clone(), stop()).await;
        assert_eq!(r.error.unwrap().kind, "type", "{src}");
    }
    let r = execute("const m = new WeakMap(); const k = {}; m.set(k, [1]); let cycle = false; try { k.back = m; } catch (e) { cycle = e.kind === 'security'; } return [cycle, JSON.stringify(m, (key, v) => v)];", host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, json!([true, "{}"]), "{:?}", r.error);
    let r = execute("const s = new WeakSet(); while (true) s.add({});", host, Limits { max_data_bytes: Some(8192), ..limits }, stop()).await;
    assert_eq!(r.error.unwrap().kind, "limit");
    println!("Weak collection differential, durable identity, and JSON boundary passed");
}