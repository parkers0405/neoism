use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor { path: "demo.probe".into(), description: "Must not be dispatched".into(), signature: "tools.demo.probe({})".into() }]
    }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> { panic!("unexpected host call") }
}

fn corrupt_draft(value: &mut Value) -> bool {
    match value {
        Value::Object(map) => {
            if let Some(next) = map.get_mut("spread").and_then(|draft| draft.get_mut("next")) {
                *next = json!(1000);
                true
            } else { map.values_mut().any(corrupt_draft) }
        }
        Value::Array(items) => items.iter_mut().any(corrupt_draft),
        _ => false,
    }
}

fn corrupt_pull(value: &mut Value) -> bool {
    if let Some(at) = value.pointer_mut("/ScriptLoop/phase/Value/1/at") {
        *at = json!(usize::MAX); return true;
    }
    match value {
        Value::Object(map) => map.values_mut().any(corrupt_pull),
        Value::Array(items) => items.iter_mut().any(corrupt_pull),
        _ => false,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runner = std::env::args_os().nth(1).expect("PsychoScript 0.1.3 runner");
    let out = std::process::Command::new(&runner).arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_constructor_spread.js")).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&text)).unwrap();
    assert_eq!(expected, json!([[1,2,3,4],3,123,11,7,"st"]));
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let stop = || Arc::new(false.into());
    let source = include_str!("fixtures/reference_constructor_spread.js");
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let DurableOutcome::Finished(r) = start_durable(source, host.clone(), limits.clone(), stop()).await else { panic!("unexpected pause") };
    assert_eq!(r.value, expected, "{:?}", r.error);

    let out = std::process::Command::new(runner).arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_iterable_spread.js")).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&text)).unwrap();
    let source = include_str!("fixtures/reference_iterable_spread.js");
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let source = source.replace("/*pause*/", "suspend();");
    let mut outcome = start_durable(&source, host.clone(), limits.clone(), stop()).await;
    for phase in "ondvndvnd".chars() {
        let bytes = match outcome { DurableOutcome::Suspended(bytes) => bytes, DurableOutcome::Finished(r) => panic!("missing {phase} pause: {r:?}") };
        validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
        if phase == 'v' {
            let mut forged = serde_json::from_slice(&bytes).unwrap();
            assert!(corrupt_pull(&mut forged));
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), &limits).is_err());
        }
        outcome = resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("replayed protocol call") };
    assert_eq!(r.value, expected, "{:?}", r.error);

    let unending = "return [...{[Symbol.iterator]() {return {next() {return {done:false, value:1};}};}}];";
    let bounded = Limits { max_steps: Some(600), ..limits.clone() };
    let r = execute(unending, host.clone(), bounded.clone(), stop()).await;
    assert_eq!(r.error.unwrap().kind, "limit");
    let DurableOutcome::Finished(r) = start_durable(unending, host.clone(), bounded, stop()).await else { panic!("unexpected pause") };
    assert_eq!(r.error.unwrap().kind, "limit");

    let source = r#"
        let hits = '';
        let C = Array;
        function part() { hits += 's'; C = Date; return [suspend()]; }
        function last() { hits += 't'; return suspend(); }
        const a = new C(1, ...part(), last());
        const n = await new Promise(...[(resolve) => { hits += 'p'; resolve(suspend()); }]);
        return [a, n, hits];"#;
    let mut outcome = start_durable(source, host.clone(), limits.clone(), stop()).await;
    for v in [2, 3, 4] {
        let bytes = match outcome { DurableOutcome::Suspended(bytes) => bytes, DurableOutcome::Finished(r) => panic!("missing pause {v}: {r:?}") };
        validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
        if v == 3 {
            let mut forged = serde_json::from_slice(&bytes).unwrap();
            assert!(corrupt_draft(&mut forged));
            // The runtime validates the operand path against the reparsed source on resume.
            let rejected = resume_durable_with_value(&serde_json::to_vec(&forged).unwrap(), &json!(v), host.clone(), limits.clone(), stop()).await;
            assert!(matches!(rejected, DurableOutcome::Finished(r) if !r.ok));
        }
        outcome = resume_durable_with_value(&bytes, &json!(v), host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("replayed pause") };
    assert_eq!(r.value, json!([[1,2,3],4,"stp"]), "{:?}", r.error);
    for denied in ["return [...{[Symbol.iterator]() {return {next:tools.demo.probe};}}];", "return new Date(...[]);", "const C=()=>1; return new C(...[]);", "class C {} function f(C){return new C(...[]);} return f(()=>1);", "const C=tools.demo.probe; return new C(...[{}]);", "return await new Promise(...[tools.demo.probe]);"] {
        assert!(!execute(denied, host.clone(), limits.clone(), stop()).await.ok, "{denied}");
    }
    println!("Constructor and iterable spread differentials passed; restored nine mid-pull and three operand pauses");
}