use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("unexpected host dispatch") }
}

fn corrupt_open(value: &mut Value) -> bool {
    if let Some(slot) = value.pointer_mut("/ScriptLoop/phase/Open/1/env") { *slot=json!(usize::MAX); return true; }
    match value {
        Value::Object(o) => o.values_mut().any(corrupt_open),
        Value::Array(a) => a.iter_mut().any(corrupt_open),
        _ => false,
    }
}
#[tokio::main(flavor="current_thread")]
async fn main() {
    let source = include_str!("fixtures/iterator_protocol.js");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures/iterator_protocol.js");
    let out = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner")).arg(fixture).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let trace = "oNndvndvRroNndvRr";
    let expected = json!([trace,9,4]);
    assert_eq!(serde_json::from_str::<Value>(text.trim().strip_prefix("ok: ").expect(&text)).unwrap(), expected);
    let stop = || Arc::new(AtomicBool::new(false));
    let r = execute(source,Arc::new(NoHost),Limits::default(),stop()).await;
    assert_eq!(r.value,expected,"{:?}",r.error);
    let source=source.replace("return 0; /*pause*/","return suspend();");
    let mut run=start_durable(&source,Arc::new(NoHost),Limits::default(),stop()).await;
    for i in 0..trace.len() {
        let bytes=match run { DurableOutcome::Suspended(bytes)=>bytes, DurableOutcome::Finished(r)=>panic!("missing pause {i}: {r:?}") };
        validate_checkpoint(&bytes,&[],&Limits::default()).unwrap_or_else(|e| panic!("pause {i}: {e}"));
        if i == 0 {
            let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(corrupt_open(&mut forged));
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(),&[],&Limits::default()).is_err());
        }
        run=resume_durable_with_value(&bytes,&Value::Null,Arc::new(NoHost),Limits::default(),stop()).await;
    }
    let DurableOutcome::Finished(r)=run else { panic!("callback replayed") };
    assert_eq!(r.value,expected,"{:?}",r.error);
    println!("implicit for-of: reference, ordinary execution and {} distinct durable pauses passed",trace.len());
}