use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> { panic!("unexpected host call") }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_integrity.js");
    let source = include_str!("fixtures/reference_integrity.js");
    let oracle = std::process::Command::new(std::env::args_os().nth(1).expect("installed PsychoScript runner")).arg(fixture).output().unwrap();
    let stdout = String::from_utf8(oracle.stdout).unwrap();
    let expected: Value = serde_json::from_str(stdout.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&stdout)).unwrap();
    let limits = Limits::default(); let host = Arc::new(NoHost); let stop = || Arc::new(false.into());
    let r = execute(source,host.clone(),limits.clone(),stop()).await;
    assert_eq!(r.value, expected, "{:?}",r.error);
    let paused = source.replace("return [results, calls", "suspend(); return [results, calls");
    let DurableOutcome::Suspended(bytes) = start_durable(&paused,host.clone(),limits.clone(),stop()).await else { panic!("expected pause") };
    validate_checkpoint(&bytes,&[],&limits).unwrap();
    for field in ["missing", "id", "level"] {
        let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
        let flags = &mut forged["heap"]["integrity"];
        match field { "missing" => *flags=json!({}), "id" => flags["array"]["999999"]=json!("Frozen"), _ => flags["object"]["0"]=json!("invalid") }
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(),&[],&limits).is_err());
    }
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes,&Value::Null,host.clone(),limits.clone(),stop()).await else { panic!() };
    assert_eq!(r.value,expected,"{:?}",r.error);
    let src = "let a=[,2]; const b=a; let denied=0; function rhs(){ Object.freeze(b); return suspend(); } try { a[1]=rhs(); } catch(e){ denied++; } return [denied,a[1],Object.isFrozen(a),Object.keys(a)];";
    let DurableOutcome::Suspended(bytes) = start_durable(src,host.clone(),limits.clone(),stop()).await else { panic!() };
    validate_checkpoint(&bytes,&[],&limits).unwrap();
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes,&json!(9),host.clone(),limits.clone(),stop()).await else { panic!() };
    assert_eq!(r.value,json!([1,2,true,["1"]]),"{:?}",r.error);
    let src = "let a=[2,1]; let o={value:5}; let denied=0; try { a.sort((x,y)=>{ Object.freeze(a); suspend(); return x-y; }); } catch(e){ denied++; } function key(){ Object.seal(o); suspend(); return 'value'; } try { delete o[key()]; } catch(e){ denied++; } return [denied,a,o.value];";
    let mut outcome = start_durable(src,host.clone(),limits.clone(),stop()).await;
    for _ in 0..2 {
        let bytes = match outcome { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("expected comparator/key pause: {r:?}") };
        validate_checkpoint(&bytes,&[],&limits).unwrap();
        outcome = resume_durable_with_value(&bytes,&Value::Null,host.clone(),limits.clone(),stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!() };
    assert_eq!(r.value,json!([2,[2,1],5]),"{:?}",r.error);
    let DurableOutcome::Suspended(bytes) = start_durable("let o={}; suspend(); return Object.isExtensible(o);",host.clone(),limits.clone(),stop()).await else { panic!() };
    assert!(serde_json::from_slice::<Value>(&bytes).unwrap()["heap"].get("integrity").is_none());
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes,&Value::Null,host,limits,stop()).await else { panic!() };
    assert_eq!(r.value,json!(true));
    println!("Integrity differential, suspended writes, forged flags and legacy checkpoint passed");
}