use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, ExecutionResult, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::{process::Command, sync::{atomic::AtomicBool, Arc}};

struct NoTools;
impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> { unreachable!() }
}
fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }
fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected suspension") };
    result
}
fn suspended(outcome: DurableOutcome) -> Vec<u8> {
    match outcome {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected suspension, got {:?}", result.error),
    }
}
fn expect(result: ExecutionResult, expected: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(&result.value, expected);
}
fn replace_phase(node: &mut Value, change: &dyn Fn(&mut Value)) -> bool {
    if let Some(phase) = node.get_mut("CollectionDelegate") {
        change(phase);
        return true;
    }
    match node {
        Value::Object(map) => map.values_mut().any(|v| replace_phase(v, change)),
        Value::Array(values) => values.iter_mut().any(|v| replace_phase(v, change)),
        _ => false,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let shared = include_str!("fixtures/collection_delegate_adoption.js");
    let expected = json!([7, 8, 9, 10, true, 1, 1]);
    if let Some(reference) = std::env::args_os().nth(1) {
        let output = Command::new(reference).arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/collection_delegate_adoption.js")).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let result = stdout.lines().find_map(|line| line.strip_prefix("ok: ")).unwrap_or_else(|| panic!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr)));
        assert_eq!(serde_json::from_str::<Value>(result).unwrap(), expected);
    }
    expect(execute(shared, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(shared, host.clone(), limits.clone(), cancel()).await), &expected);

    let source = r#"
        let calls = 0;
        const wait = Promise.withResolvers(), spare = Promise.withResolvers();
        const item = {then: resolve => { calls++; resolve(suspend()); }};
        const cursor = [item, wait.promise, 9, 10].values();
        const unrelated = new Set([1]).values();
        unrelated.next();
        async function* values() { yield* cursor; }
        const outer = values();
        const first = await outer.next();
        const pending = outer.next();
        const skipped = await Promise.resolve({then: resolve => resolve(cursor.next().value)});
        wait.resolve(suspend());
        const second = await pending;
        return [first.value, second.value, skipped, (await outer.next()).value, calls];
    "#;
    let first = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();
    let second = suspended(resume_durable_with_value(&first, &json!(7), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &[], &limits).unwrap();
    for mutation in 0..5 {
        let mut bad: Value = serde_json::from_slice(&second).unwrap();
        if mutation == 0 || mutation == 1 || mutation == 4 {
            assert!(replace_phase(&mut bad, &|phase| {
                phase[if mutation == 1 { "cursor" } else { "promise" }] = json!(1);
            }));
            if mutation == 4 {
                let jobs = bad["heap"]["promises"].as_array_mut().unwrap();
                let active = jobs.iter_mut().find_map(|job| job.pointer_mut("/Native/GeneratorPull/active")).unwrap();
                active["stop"]["Wait"][0]["Promise"] = json!(1);
            }
        } else {
            let links = bad["heap"]["collection_iterators"][0]["delegate_waits"].as_object_mut().unwrap();
            if mutation == 2 { links.clear(); } else { links.values_mut().next().unwrap()["pull"] = Value::Null; }
        }
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &[], &limits).is_err(), "forgery {mutation}");
    }
    expect(finished(resume_durable_with_value(&second, &json!(8), host.clone(), limits.clone(), cancel()).await), &json!([7, 8, 9, 10, 1]));

    let loop_source = r#"
        const cursor = new Set([{then: resolve => resolve(suspend())}, 2]).values();
        async function* values() { yield* cursor; }
        const out = [];
        for await (const item of values()) { out.push(item); }
        return out;
    "#;
    let saved = suspended(start_durable(loop_source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&saved, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&saved, &json!(1), host, limits, cancel()).await), &json!([1, 2]));
    println!("Collection cursor yield* adoption, checkpoint ownership, and corrupt links passed");
}