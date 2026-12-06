use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("unexpected host dispatch") }
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    let trace = "ANnRrANnRrSsCc";
    check("async_iterator_protocol.js",include_str!("fixtures/async_iterator_protocol.js"),trace,json!([trace,"object4",[7,9],"symbol",false])).await;
    check("async_iterator_consumer.js",include_str!("fixtures/async_iterator_consumer.js"),"anmnaner",json!([["object0"],"anmnaner",6])).await;
    check("async_iterator_failures.js",include_str!("fixtures/async_iterator_failures.js"),"vcvn",json!(["vcvn",[3,3,3]])).await;
    check("from_async_receiver.js",include_str!("fixtures/from_async_receiver.js"),"nn",json!([[11],[12],12,"nn"])).await;
}

async fn check(name: &str, source: &str, trace: &str, oracle: Value) {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures").join(name);
    let output = std::process::Command::new(std::env::args_os().nth(1).expect("PsychoScript reference runner")).arg(fixture).output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.trim().strip_prefix("ok: ").expect(&text)).unwrap();
    assert_eq!(expected,oracle);
    let stop = || Arc::new(AtomicBool::new(false));
    let result = execute(source,Arc::new(NoHost),Limits::default(),stop()).await;
    assert_eq!(result.value,expected,"{:?}",result.error);
    let source = source.replace("return 0; /*pause*/","return suspend();");
    let mut run = start_durable(&source,Arc::new(NoHost),Limits::default(),stop()).await;
    for (i,event) in trace.char_indices() {
        let bytes = match run { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("missing pause {i} ({event}): {r:?}") };
        validate_checkpoint(&bytes,&[],&Limits::default()).unwrap_or_else(|e| panic!("pause {i}: {e}"));
        if i == 0 && name == "async_iterator_protocol.js" {
            let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
            let slots = forged.pointer_mut("/heap/async_iterator_methods").unwrap().as_object_mut().unwrap();
            slots.values_mut().next().unwrap()["at"] = json!(usize::MAX);
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(),&[],&Limits::default()).is_err());
        }
        run = resume_durable_with_value(&bytes,&Value::Null,Arc::new(NoHost),Limits::default(),stop()).await;
    }
    let DurableOutcome::Finished(result) = run else { panic!("unexpected replay") };
    assert_eq!(result.value,expected,"{:?}",result.error);
    println!("Matched PsychoScript and resumed {} distinct iterator events",trace.len());
}