use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::Value;
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("unexpected host call") }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let fixture = "examples/fixtures/generator_for_declarations.js";
    let src = include_str!("fixtures/generator_for_declarations.js");
    let output = std::process::Command::new(std::env::args_os().nth(1).expect("installed reference runner"))
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(fixture)).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.trim().strip_prefix("ok: ").expect(&text)).unwrap();
    let stop = || Arc::new(AtomicBool::new(false));
    let limits = Limits::default();
    let actual = execute(src, Arc::new(NoHost), limits.clone(), stop()).await;
    assert_eq!(actual.value, expected, "{:?}", actual.error);
    let source = src.replace("/*pause*/", "suspend();");
    let mut run = start_durable(&source, Arc::new(NoHost), limits.clone(), stop()).await;
    for n in 1..=3 {
        let bytes = match run { DurableOutcome::Suspended(bytes) => bytes, DurableOutcome::Finished(result) => panic!("missing checkpoint {n}: {result:?}") };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        run = resume_durable_with_value(&bytes, &Value::Null, Arc::new(NoHost), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(actual) = run else { panic!("unexpected checkpoint") };
    assert_eq!(actual.value, expected, "{:?}", actual.error);
    for head in ["let [a] = yield b, b = 1", "let [a = typeof a] = yield []", "let [a] = yield [], a = 2", "let [a = suspend()] = yield []", "let [a = yield 2] = yield []", "var [a] = yield []"] {
        let src = format!("let b = 99; function* g() {{ for ({head};;) break; }} return 1;");
        assert!(execute(&src, Arc::new(NoHost), limits.clone(), stop()).await.error.is_some(), "accepted {head}");
    }
    println!("matched PsychoScript, restored three checkpoints, rejected invalid heads: {expected}");
}