use futures::future::BoxFuture;
use neoism_agent_composition::*;
use serde_json::Value;
use std::sync::{atomic::AtomicBool, Arc};

struct Host;
impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor { path: "demo.bad".into(), description: "must not run".into(), signature: "tools.demo.bad({})".into() }]
    }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> { panic!("tool callback invoked") }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let src = include_str!("fixtures/set_like.js");
    let output = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/set_like.js")).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.trim().strip_prefix("ok: ").expect(&text)).unwrap();
    let stop = || Arc::new(AtomicBool::new(false));
    let limits = Limits::default();
    let result = execute(src, Arc::new(Host), limits.clone(), stop()).await;
    assert_eq!(result.value, expected, "{:?}", result.error);
    let mut run = start_durable(&src.replace("/*pause*/", "suspend();"), Arc::new(Host), limits.clone(), stop()).await;
    for phase in ["size getter", "early close"] {
        let bytes = match run { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("missing {phase} pause: {r:?}") };
        validate_checkpoint(&bytes, &Host.catalog(), &limits).unwrap();
        run = resume_durable_with_value(&bytes, &Value::Null, Arc::new(Host), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(result) = run else { panic!("replayed callback") };
    assert_eq!(result.value, expected, "{:?}", result.error);
    for fields in ["has: tools.demo.bad, keys() {return [];}", "has() {}, keys: tools.demo.bad",
        "has() {}, keys() { return {next: tools.demo.bad}; }",
        "has() {}, keys() { return {next() {return {value: 1};}, return: tools.demo.bad}; }"] {
        let src = format!("try {{ new Set([1,2]).isDisjointFrom({{size: 1, {fields}}}); }} catch(e) {{ return e.name; }}");
        let rejected = execute(&src, Arc::new(Host), limits.clone(), stop()).await;
        assert_eq!(rejected.value, "TypeError", "{fields}: {:?}", rejected.error);
    }
    println!("Matched seven operations and restored early close: {expected}");
}