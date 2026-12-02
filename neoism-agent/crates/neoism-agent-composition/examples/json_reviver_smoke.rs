//! Native JSON reviver semantics, checkpoint validation, and no replay.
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

fn expect(result: ExecutionResult, expected: Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
}

fn reviver(value: &mut Value) -> Option<&mut Value> {
    match value {
        Value::Object(object) => {
            if object.contains_key("json_reviver") {
                return object.get_mut("json_reviver");
            }
            object.values_mut().find_map(reviver)
        }
        Value::Array(items) => items.iter_mut().find_map(reviver),
        _ => None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let source = r#"
        const parse = JSON.parse;
        const trace = [], existing = {a: 1}, array = [1];
        const passthrough = parse(existing, () => { throw 'called'; }) === existing &&
                            parse(array, () => { throw 'called'; }) === array;
        let captured = 'text';
        const revived = JSON.parse('{"z":0,"a":[1,2],"10":3,"2":4}', (k, v, context) => {
            trace.push(k);
            if (typeof v === 'object' ? context.source !== undefined : context.source !== String(v)) throw 'wrong source';
            if (k === '0' || k === 'z') return undefined;
            if (k === '1') return {fresh: v + 10};
            if (k === 'a') captured = [v.length];
            return v;
        });
        const joined = captured.join(',');
        const errors = [];
        for (const text of ['{"a":1} trailing', '{"constructor":1}', '[9007199254740993]']) {
            try { parse(text, () => trace.push('invalid input was walked')); }
            catch (e) { errors.push(e.kind); }
        }
        for (const cb of [String, async () => 1, function* () {}, true]) {
            try { parse('1', cb); } catch (e) { errors.push(e.kind); }
        }
        try { parse('[1,2]', (k, v) => { if (k === '0') throw existing; trace.push('unexpected'); return v; }); }
        catch (e) { errors.push(e.value === existing); }
        return [passthrough, trace, errors, joined, Object.keys(revived.a),
                Object.hasOwn(revived, 'z'), revived.a.length, revived.a[0] === undefined,
                JSON.stringify(revived.a), parse('false', () => undefined) === undefined,
                JSON.stringify({z: 1, a: 2}, ['z', 'a'], 2)];
    "#;
    let expected = json!([true, ["10", "2", "0", "1", "a", "z", ""],
        ["json", "json", "json", "unsupported", "unsupported", "unsupported", "unsupported", true],
        "2", ["0", "1"], false, 2, true, "[null,{\"fresh\":12}]", true, "{\n  \"z\": 1,\n  \"a\": 2\n}"]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), expected);

    let raw = execute("return JSON.parse('[1]', (k, v) => k ? undefined : v);", host.clone(), limits.clone(), cancel()).await;
    assert!(!raw.ok, "dense undefined escaped the host JSON boundary");

    let source = r#"
        const trace = [];
        let alias;
        const parse = JSON.parse;
        const result = parse(...['{"b":2e0,"a":[4.00,5]}', (k, v, context) => {
            trace.push('enter:' + k);
            if (k === '0') {
                const n = suspend();
                trace.push('resume:' + context.source);
                return v + n;
            }
            if (k === '1') return undefined;
            if (k === 'b') trace.push(context.source);
            if (k === 'a') alias = v;
            if (k === '') {
                delete v.b;
                v.extra = suspend();
                trace.push('resume:root');
            }
            return v;
        }]);
        return [trace, result.a === alias, JSON.stringify(result)];
    "#;
    let first = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();
    let mut damaged: Value = serde_json::from_slice(&first).unwrap();
    reviver(&mut damaged).unwrap()["iteration"]["stack"][0]["next"] = json!(1000);
    let damaged = serde_json::to_vec(&damaged).unwrap();
    assert!(validate_checkpoint(&damaged, &[], &limits).is_err());
    assert_eq!(finished(resume_durable_with_value(&damaged, &json!(6), host.clone(), limits.clone(), cancel()).await)
        .error.unwrap().kind, "checkpoint");
    let mut damaged: Value = serde_json::from_slice(&first).unwrap();
    reviver(&mut damaged).unwrap()["iteration"]["source"] = json!("{\"b\":2e0,\"a\":[9.00,5]}");
    assert!(validate_checkpoint(&serde_json::to_vec(&damaged).unwrap(), &[], &limits).is_err());

    let second = suspended(resume_durable_with_value(&first, &json!(6), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&second, &json!(7), host, limits, cancel()).await),
        json!([["enter:0", "resume:4.00", "enter:1", "enter:a", "enter:b", "2e0", "enter:", "resume:root"],
               true, "{\"a\":[10,null],\"extra\":7}"]));
}