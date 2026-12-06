use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> { panic!("unexpected dispatch") }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let source = include_str!("fixtures/iterator_symbol.js");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures/iterator_symbol.js");
    let output = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner path")).arg(fixture).output().unwrap();
    let expected = json!(["symbol",true,false,9,4,true,{"Symbol.iterator":9},2,true,true,true,0]);
    assert!(output.status.success(), "{:?}", output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(serde_json::from_str::<Value>(text.trim().strip_prefix("ok: ").expect(&text)).unwrap(), expected);
    let cancel = || Arc::new(AtomicBool::new(false));
    let result = execute(source, Arc::new(NoHost), Limits::default(), cancel()).await;
    assert_eq!(result.value, expected, "{:?}", result.error);
    let source = "let calls=0;const k=Symbol.iterator;const o={[k](){calls++;return suspend();}}; return [o[k](),calls];";
    let DurableOutcome::Suspended(bytes) = start_durable(source, Arc::new(NoHost), Limits::default(), cancel()).await else { panic!("method did not suspend") };
    validate_checkpoint(&bytes, &[], &Limits::default()).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    forged["heap"]["iterator_methods"].as_object_mut().unwrap().values_mut().next().unwrap()["at"] = json!(source.len());
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &Limits::default()).is_err());
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes, &json!(7), Arc::new(NoHost), Limits::default(), cancel()).await else { panic!("method replayed") };
    assert_eq!(r.value, json!([7,1]), "{:?}", r.error);
    assert!(!execute("return [Symbol.iterator];", Arc::new(NoHost), Limits::default(), cancel()).await.ok);
    println!("iterator symbol smoke passed");
}