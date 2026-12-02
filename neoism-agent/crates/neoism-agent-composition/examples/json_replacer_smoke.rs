//! Native stringify replacer traversal, detached output, and no callback replay.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome,
    ExecutionResult, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        unreachable!("empty tool catalog")
    }
}

fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }

fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected suspension") };
    result
}

fn suspended(outcome: DurableOutcome) -> Vec<u8> {
    match outcome {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected suspension: {result:?}"),
    }
}

fn expect(result: ExecutionResult, expected: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(&result.value, expected);
}

fn operand(value: &mut Value) -> Option<&mut Value> {
    if value.get("json_replacer").is_some() { return Some(value); }
    match value {
        Value::Object(fields) => fields.values_mut().find_map(operand),
        Value::Array(items) => items.iter_mut().find_map(operand),
        _ => None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let source = r#"
        const stringify = JSON.stringify;
        const trace = [], shared = {x: 1}, array = [1, 2, 3], growing = [4];
        const root = {z: undefined, e: growing, c: shared, b: array, a: shared, d: 9,
                      toJSON: () => { throw 'unexpected hook'; }};
        const pretty = stringify(1n, (k, v, extra) => {
            trace.push(k);
            if (extra !== undefined) throw 'unexpected third argument';
            if (k === '' && v === 1n) return root;
            if (k === 'b') { shared.x = 7; delete root.d; root.added = true; }
            if (k === '0' && v === 1) { array.pop(); array.pop(); return undefined; }
            if (k === '0' && v === 4) growing.push(5);
            if (k === '2' || k === 'z') return v === undefined ? 'missing' : 'wrong';
            if (k === 'd' && v !== undefined) throw 'slot not read live';
            return k === 'toJSON' ? undefined : v;
        }, 2);
        const errors = [];
        for (const callback of [String, async () => 1, function* () {}, false]) {
            try { stringify(0, callback); } catch (e) { errors.push(e.kind); }
        }
        try { stringify(1, () => Promise.resolve(2)); } catch (e) { errors.push(e.kind); }
        try { stringify(root, (k, v) => k === 'x' ? root : v); } catch (e) { errors.push(e.kind); }
        try { stringify(root, () => { throw root; }); } catch (e) { errors.push(e.value === root); }
        const epoch = new Date(0);
        return [trace, pretty, errors, stringify(undefined, (k, v) => k === '' && v === undefined),
                stringify(root, () => undefined) === undefined,
                stringify(epoch, (k, v) => v === epoch ? v : 'wrong'),
                stringify({a: 2, z: 1, hidden: 9n}, ['z', 'z', 'a'], 2),
                stringify([1], (k, v) => v, '123456789😀extra'), stringify([undefined])];
    "#;
    let expected = json!([
        ["", "a", "x", "b", "0", "1", "2", "c", "x", "d", "e", "0", "toJSON", "z"],
        "{\n  \"a\": {\n    \"x\": 1\n  },\n  \"b\": [\n    null,\n    null,\n    \"missing\"\n  ],\n  \"c\": {\n    \"x\": 7\n  },\n  \"e\": [\n    4\n  ],\n  \"z\": \"missing\"\n}",
        ["unsupported", "unsupported", "unsupported", "unsupported", "type", "type", true],
        "true", true, "\"1970-01-01T00:00:00.000Z\"", "{\n  \"z\": 1,\n  \"a\": 2\n}",
        "[\n1234567891\n]", "[null]"
    ]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), &expected);

    let strict = "const x = [undefined]; JSON.stringify(x, (k, v) => v); return x;";
    assert_eq!(execute(strict, host.clone(), limits.clone(), cancel()).await.error.unwrap().kind, "type");
    assert_eq!(finished(start_durable(strict, host.clone(), limits.clone(), cancel()).await).error.unwrap().kind, "type");

    let capped = Limits { max_output_bytes: 32, ..limits.clone() };
    let pretty = "return JSON.stringify([[[1]]], (k, v) => v, 10);";
    assert_eq!(execute(pretty, host.clone(), capped.clone(), cancel()).await.error.unwrap().kind, "limit");
    assert_eq!(finished(start_durable(pretty, host.clone(), capped, cancel()).await).error.unwrap().kind, "limit");

    let source = r#"
        const stringify = JSON.stringify;
        const trace = [], alias = {n: 1.2345678901234567}, root = {a: alias, b: [2, 3, 4], c: alias};
        const result = stringify(...[root, (k, v) => {
            trace.push('enter:' + k);
            if (k === '') {
                v.b[0] = suspend();
                trace.push('resume:' + k);
            }
            if (k === 'b') alias.n = 99;
            if (k === '0') {
                root.b.pop(); root.b.pop();
                const n = suspend();
                trace.push('resume:' + k);
                return v + n;
            }
            if (k === '2') return v === undefined ? 8 : 0;
            return v;
        }, ' ']);
        return [trace, result];
    "#;
    let first = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();

    let second = suspended(resume_durable_with_value(&first, &json!(5), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &[], &limits).unwrap();
    for damage in 0..5 {
        let mut snapshot: Value = serde_json::from_slice(&second).unwrap();
        let saved = operand(&mut snapshot).unwrap();
        let cursor = &mut saved["json_replacer"]["iteration"];
        match damage {
            0 => cursor["stack"][0]["Object"]["next"] = json!(1000),
            1 => cursor["stack"][1]["Array"]["id"] = json!(1000),
            2 => cursor["stack"][0]["Object"]["emitted"]["a"]["Object"]["n"]["Number"] = json!(f64::INFINITY.to_bits()),
            3 => cursor["indent"] = json!("123456789😀"),
            _ => saved["completed"] = json!("Undefined"),
        }
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        assert!(validate_checkpoint(&bytes, &[], &limits).is_err(), "accepted damage {damage}");
        let invalid = finished(resume_durable_with_value(&bytes, &json!(6), host.clone(), limits.clone(), cancel()).await);
        assert_eq!(invalid.error.unwrap().kind, "checkpoint", "accepted damage {damage}");
    }
    expect(finished(resume_durable_with_value(&second, &json!(6), host.clone(), limits.clone(), cancel()).await), &json!([
        ["enter:", "resume:", "enter:a", "enter:n", "enter:b", "enter:0", "resume:0", "enter:1", "enter:2", "enter:c", "enter:n"],
        "{\n \"a\": {\n  \"n\": 1.2345678901234567\n },\n \"b\": [\n  11,\n  null,\n  8\n ],\n \"c\": {\n  \"n\": 99\n }\n}"
    ]));

    let wrapped = "return await Promise.try(JSON.stringify, [1], (k, v) => k ? suspend() : v);";
    let saved = suspended(start_durable(wrapped, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&saved, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&saved, &json!(9), host, limits, cancel()).await), &json!("[9]"));
    println!("JSON replacer smoke passed (ordinary, durable, formatting, and malformed checkpoints)");
}