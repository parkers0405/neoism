use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("unexpected host dispatch") }
}

struct CatalogOnly;
impl ToolHost for CatalogOnly {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![ToolDescriptor {path:"demo.probe".into(),description:"probe".into(),signature:"demo.probe(input: object)".into()}] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("generator dispatched a tool") }
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    check("generator_program_dispatch.js", include_str!("fixtures/generator_program_dispatch.js"),2).await;
    for source in [
        "function helper(fn) { return fn({}); } function* g(fn) { yield helper(fn); } return g(tools.demo.probe).next();",
        "function* g(fn) { yield fn({}); } return g(search).next();",
        "function helper(fn) { return fn({}); } function* g(fn) { yield helper(fn); } return g(search).next();",
        "function* g(fn) { yield fn(); } async function later() { return 1; } return g(later).next();",
        "const constructors = {p:Promise}; return new constructors.p(search);",
    ] {
        let stop = || Arc::new(AtomicBool::new(false));
        let ordinary = execute(source,Arc::new(CatalogOnly),Limits::default(),stop()).await;
        assert_eq!(ordinary.error.unwrap().kind,"unsupported");
        let DurableOutcome::Finished(r) = start_durable(source,Arc::new(CatalogOnly),Limits::default(),stop()).await else { panic!("unexpected pause") };
        assert_eq!(r.error.unwrap().kind,"unsupported");
    }
    check("generator_script_iteration.js", include_str!("fixtures/generator_script_iteration.js"),5).await;
    check("generator_script_settlement.js", include_str!("fixtures/generator_script_settlement.js"),2).await;
    check("generator_script_abrupt.js", include_str!("fixtures/generator_script_abrupt.js"),1).await;
}

async fn check(name: &str, source: &str, pauses: usize) {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures").join(name);
    let output = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner")).arg(fixture).output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let expected:Value = serde_json::from_str(text.trim().strip_prefix("ok: ").expect(&text)).unwrap();
    if name == "generator_script_iteration.js" { assert_eq!(expected[0],json!("sntrnrantrnrsnrsnr")); }
    else if name == "generator_script_settlement.js" { assert_eq!(expected,json!(["object","object","object",true,"rrrr"])); }
    else if name == "generator_program_dispatch.js" { assert_eq!(expected,json!([6,7,8,9,true,11,2,[3,99],8])); }
    else { assert_eq!(expected,json!([4,4,9,9,"nnrr"])); }
    let stop = || Arc::new(AtomicBool::new(false));
    let r = execute(source,Arc::new(NoHost),Limits::default(),stop()).await;
    assert_eq!(r.value,expected,"{:?}",r.error);
    let source = source.replace("return 0; /*pause*/","return suspend();").replace("/* parked */", "suspend();").replace("/* in constructor */", "suspend();");
    let mut run = start_durable(&source,Arc::new(NoHost),Limits::default(),stop()).await;
    for i in 0..pauses {
        let bytes = match run { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("missing pause {i}: {r:?}") };
        validate_checkpoint(&bytes,&[],&Limits::default()).unwrap_or_else(|e| panic!("pause {i}: {e}"));
        if i==0 {
            let mut forged:Value=serde_json::from_slice(&bytes).unwrap();
            let slots=forged.pointer_mut("/heap/generators").unwrap().as_array_mut().unwrap();
            if name == "generator_program_dispatch.js" {
                let child = slots.iter_mut().find_map(|s| s.pointer_mut("/Ready/delegate/SyncGenerator/id")).unwrap();
                *child = json!(usize::MAX);
            } else {
                let handle=slots.iter_mut().find_map(|s|s.pointer_mut("/Ready/delegate/Script")).unwrap();
                handle["next"]["at"]=json!(usize::MAX);
            }
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(),&[],&Limits::default()).is_err());
        }
        run = resume_durable_with_value(&bytes,&Value::Null,Arc::new(NoHost),Limits::default(),stop()).await;
    }
    let DurableOutcome::Finished(r) = run else { panic!("unexpected replay") };
    assert_eq!(r.value,expected,"{:?}",r.error);
    println!("Generator-local iteration/delegation matched reference and restored trace");
}