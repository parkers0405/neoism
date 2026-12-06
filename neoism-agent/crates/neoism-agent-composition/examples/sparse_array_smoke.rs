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
    let source = include_str!("fixtures/reference_sparse_arrays.js");
    let oracle = std::process::Command::new(std::env::args_os().nth(1).expect("installed PsychoScript runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_sparse_arrays.js")).output().unwrap();
    let stdout = String::from_utf8(oracle.stdout).unwrap();
    let expected: Value = serde_json::from_str(stdout.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&stdout)).unwrap();
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let stop = || Arc::new(false.into());
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let DurableOutcome::Finished(r) = start_durable(source, host.clone(), limits.clone(), stop()).await else { panic!() };
    assert_eq!(r.value, expected, "{:?}", r.error);
    let source = "let a=[,suspend(),,]; let b=a.map(v=>v+suspend()); suspend(); return [Object.keys(b),JSON.stringify(b)];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), stop()).await;
    for v in [2,3,4] {
        let bytes = match outcome { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("expected pause {v}: {r:?}") };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        if v == 4 {
            let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
            let mask = forged["heap"]["holes"].as_object_mut().unwrap().values_mut().next().unwrap();
            *mask = json!([true,true,true]);
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
            forged["heap"].as_object_mut().unwrap().remove("holes");
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
        }
        outcome = resume_durable_with_value(&bytes, &json!(v), host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("unexpected replay") };
    assert_eq!(r.value, json!([["1"],"[null,5,null]"]), "{:?}", r.error);
    let grow = "const a=[]; a[3]=suspend(); try { a[5]=a; } catch {} return [a.length,Object.keys(a),a[3]];";
    let DurableOutcome::Suspended(bytes) = start_durable(grow, host.clone(), limits.clone(), stop()).await else { panic!("expected pending growth"); };
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes, &json!(7), host.clone(), limits.clone(), stop()).await else { panic!("growth replayed"); };
    assert_eq!(r.value, json!([4,["3"],7]), "{:?}", r.error);
    let r = execute(include_str!("fixtures/reference_array_length.js"), host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, json!([4,["0"],false,1,true,3]), "{:?}",r.error);
    let resize = "let a=[1,2,3]; const old=a; function rhs(){a=[];return suspend();} a.length=rhs(); return [old,a];";
    let DurableOutcome::Suspended(bytes) = start_durable(resize,host.clone(),limits.clone(),stop()).await else { panic!("expected pending length assignment"); };
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes,&json!(1),host.clone(),limits.clone(),stop()).await else { panic!("length assignment replayed"); };
    assert_eq!(r.value,json!([[1],[]]),"{:?}",r.error);
    // Legacy dense checkpoints carry no presence field: undefined remains an own slot.
    let source = "let a=[undefined]; suspend(); return [Object.keys(a),0 in a];";
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), stop()).await else { panic!() };
    let dense: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(dense["heap"].get("holes").is_none());
    assert!(!dense["format"].as_str().unwrap().contains("+sparse"));
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes, &Value::Null, host, limits, stop()).await else { panic!() };
    assert_eq!(r.value, json!([["0"],true]));
    println!("Sparse array differential, three checkpoints and forged mask rejection passed");
}