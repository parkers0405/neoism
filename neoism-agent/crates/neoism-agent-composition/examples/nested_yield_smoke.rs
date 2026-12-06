use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::Value;
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("unexpected host dispatch") }
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    check("nested_yield.js",include_str!("fixtures/nested_yield.js"),3,":method").await;
    check("yield_positions.js",include_str!("fixtures/yield_positions.js"),2,":spread").await;
    check("yield_position_errors.js",include_str!("fixtures/yield_position_errors.js"),1,":constructor").await;
}

async fn check(name:&str,src:&str,pauses:usize,slot:&str) {
    let output = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner"))
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures").join(name)).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.trim().strip_prefix("ok: ").expect(&text)).unwrap();
    let stop = || Arc::new(AtomicBool::new(false));
    let limits = Limits::default();
    let run = execute(src,Arc::new(NoHost),limits.clone(),stop()).await;
    assert_eq!(run.value,expected,"{:?}",run.error);
    let mut run = start_durable(&src.replace("/*pause*/","suspend();"),Arc::new(NoHost),limits.clone(),stop()).await;
    for i in 0..pauses {
        let bytes = match run { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("missing checkpoint: {r:?}") };
        validate_checkpoint(&bytes,&[],&limits).unwrap();
        if i == 0 {
            let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
            let vars = forged.pointer_mut("/heap/envs").unwrap().as_array_mut().unwrap().iter_mut()
                .filter_map(|env| env.get_mut("vars")?.as_object_mut())
                .find(|vars| vars.keys().any(|key| key.ends_with(slot))).unwrap();
            let key = vars.keys().find(|key| key.ends_with(slot)).unwrap().clone();
            if slot == ":spread" {vars.get_mut(&key).unwrap()[0] = serde_json::json!("Null");} else {vars.remove(&key);}
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(),&[],&limits).is_err(),"unowned callee slot accepted");
        }
        run = resume_durable_with_value(&bytes,&Value::Null,Arc::new(NoHost),limits.clone(),stop()).await;
    }
    let DurableOutcome::Finished(run) = run else { panic!("extra pause") };
    assert_eq!(run.value,expected,"{:?}",run.error);
    for forbidden in ["return suspend(yield 1)", "return false && tools.x(yield 1)", "return null?.x(...suspend(yield 1))", "return new Promise(...(yield 1))", "for (; (yield 1) && suspend(); ) {}", "return `${suspend(yield 1)}`"] {
        let src = format!("function* g(){{{forbidden}}} return g().next();");
        assert!(execute(&src,Arc::new(NoHost),limits.clone(),stop()).await.error.is_some());
    }
    println!("nested yield matched reference and restored checkpoints: {expected}");
}