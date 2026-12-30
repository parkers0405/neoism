use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![ToolDescriptor { path: "sink".into(), description: "JSON only".into(), signature: "sink(input)".into() }] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> { panic!("unexpected tool call") }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let source = include_str!("fixtures/reference_errors.js");
    let reference = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_errors.js")).output().unwrap();
    let stdout = String::from_utf8(reference.stdout).unwrap();
    let expected: Value = serde_json::from_str(stdout.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&stdout)).unwrap();
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let stop = || Arc::new(false.into());
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let DurableOutcome::Finished(r) = start_durable(source, host.clone(), limits.clone(), stop()).await else { panic!("unexpected pause") };
    assert_eq!(r.value, expected, "{:?}", r.error);

    let source = "const e = URIError('uri'); const a = AggregateError([e], 'outer', {cause:e}); const p = Promise.reject(a); const fake = suspend(); try {await p;} catch (x) {return [x === a, Error.isError(x), x.errors[0] === x.cause, x.cause.toString(), Error.isError(fake)];}";
    let bytes = match start_durable(source, host.clone(), limits.clone(), stop()).await {
        DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("missing pause: {r:?}"),
    };
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    for (ptr, value) in [("/heap/script_errors/0/name", json!("FakeError")), ("/heap/script_errors/1/errors", json!(99999)), ("/heap/script_errors/1/cause", json!({"ScriptError":99999})), ("/heap/script_errors/1/cause", json!({"ScriptError":1})), ("/format", json!(saved["format"].as_str().unwrap().replace("+errors", "")))] {
        let mut forged = saved.clone();
        *forged.pointer_mut(ptr).unwrap() = value;
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), &limits).is_err(), "{ptr}");
    }
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes, &json!({"ScriptError":0}), host.clone(), limits.clone(), stop()).await else { panic!("replayed") };
    assert_eq!(r.value, json!([true,true,true,"URIError: uri",false]), "{:?}", r.error);
    for source in ["return {nested:[Error('private')]};", "return await tools.sink({nested:[Error('private')]});"] {
        let r = execute(source, host.clone(), limits.clone(), stop()).await;
        assert_eq!(r.error.unwrap().kind, "type");
    }
    let r = execute("try { Error()['con'+'structor']; } catch (e) {return [e.kind, Error.isError(e)];}", host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, json!(["security",false]), "{:?}", r.error);
    let r = execute("try {AggregateError({});} catch (e) {return [e.kind, Error.isError(e)];}", host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, json!(["type",false]), "{:?}", r.error);
    let r = execute("try {while(true) {Error();}} catch (e) {return true;}", host, Limits { max_steps: Some(1000), ..limits }, stop()).await;
    assert_eq!(r.error.unwrap().kind, "limit");
    println!("Error family differential, durable identity and boundary checks passed");
}