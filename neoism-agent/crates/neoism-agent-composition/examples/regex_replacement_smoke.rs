//! Regex callback parity, durable exactly-once dispatch, and saved-plan validation.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    DurableOutcome, ExecutionResult, Limits, ToolDescriptor, ToolHost, execute,
    resume_durable_with_value, start_durable, validate_checkpoint,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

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

fn saved_operand(value: &mut Value) -> Option<&mut Value> {
    if value.get("regex_replacement").is_some() { return Some(value); }
    match value {
        Value::Object(fields) => fields.values_mut().find_map(saved_operand),
        Value::Array(items) => items.iter_mut().find_map(saved_operand),
        _ => None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let source = include_str!("fixtures/regex_replacement.js");
    let expected = json!([
        [["a", false, true, 2, "😀ab", true, true, 0], ["b", true, false, 3, "😀ab", true, true, 99]],
        "😀$&3", 99, "b2", "ba", 0, "undefineda", 19, "0😀2", "Xba", "b",
        ["type", "unsupported", "unsupported", true], "<a>b"
    ]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), &expected);

    let source = r#"
        const regex = /x(?<n>[0-9])/g, trace = [];
        regex.lastIndex = 7;
        const replace = 'Ax1Bx2C'.replace;
        const output = replace(regex, (match, n, at, input, groups) => {
            trace.push('enter:' + match + ':' + regex.lastIndex);
            regex.lastIndex = 50 + at;
            const first = suspend();
            trace.push('resume:' + match);
            if (n === '1') return first + suspend();
            return groups.n + first;
        });
        return [output, trace, regex.lastIndex];
    "#;
    let first = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();
    let second = suspended(resume_durable_with_value(&first, &json!("<"), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &[], &limits).unwrap();
    let third = suspended(resume_durable_with_value(&second, &json!(">"), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&third, &[], &limits).unwrap();
    for damage in 0..7 {
        let mut snapshot: Value = serde_json::from_slice(&third).unwrap();
        let saved = saved_operand(&mut snapshot).unwrap();
        let cursor = &mut saved["regex_replacement"]["iteration"];
        match damage {
            0 => cursor["next"] = json!(1000),
            1 => cursor["matches"][1]["start"] = json!(1),
            2 => cursor["names"]["n"] = json!(0),
            3 => cursor["pending"] = json!(false),
            4 => cursor["regex"] = json!(99),
            5 => cursor["matches"][1]["offset"] = json!(0),
            _ => saved["completed"] = json!("Undefined"),
        }
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        assert!(validate_checkpoint(&bytes, &[], &limits).is_err(), "accepted damage {damage}");
        let result = finished(resume_durable_with_value(&bytes, &json!("!"), host.clone(), limits.clone(), cancel()).await);
        assert_eq!(result.error.unwrap().kind, "checkpoint");
    }
    expect(finished(resume_durable_with_value(&third, &json!("!"), host.clone(), limits.clone(), cancel()).await), &json!([
        "A<>B2!C", ["enter:x1:0", "resume:x1", "enter:x2:51", "resume:x2"], 54
    ]));

    let wrapped = "return await Promise.try('a'.replaceAll, /a/g, () => suspend());";
    let saved = suspended(start_durable(wrapped, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&saved, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&saved, &json!(9), host.clone(), limits.clone(), cancel()).await), &json!("9"));

    let literal = r#"
        const offsets = [];
        const text = '🌻aa'.replaceAll('a', (match, offset, input) => {
            offsets.push(offset);
            if (offset === 2) return suspend();
            return match + input.length;
        });
        return [text, offsets, '🌻'.replaceAll('', (_, offset) => offset), 'aa'.replace('a', () => '$&')];
    "#;
    let saved = suspended(start_durable(literal, host.clone(), limits.clone(), cancel()).await);
    let mut damaged: Value = serde_json::from_slice(&saved).unwrap();
    let operand = saved_operand(&mut damaged).expect("saved literal replacement");
    operand["regex_replacement"]["iteration"]["literal"][0] = json!("b");
    assert!(validate_checkpoint(&serde_json::to_vec(&damaged).unwrap(), &[], &limits).is_err());
    expect(finished(resume_durable_with_value(&saved, &json!("!"), host.clone(), limits.clone(), cancel()).await),
        &json!(["🌻!a4", [2, 3], "0🌻2", "$&a"]));

    // A legacy operand has no regex_replacement field; a template operation
    // still uses the pre-existing suspension encoding rather than a new state.
    let template = "return 'ab'.replace(/(a)/, suspend());";
    let encoded = suspended(start_durable(template, host.clone(), limits.clone(), cancel()).await);
    assert!(saved_operand(&mut serde_json::from_slice(&encoded).unwrap()).is_none());
    validate_checkpoint(&encoded, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&encoded, &json!("<$1>"), host.clone(), limits.clone(), cancel()).await), &json!("<a>b"));

    let over_budget = "return 'a'.repeat(2000).replace(/a/g, () => { throw 'called before planning completed'; });";
    let ordinary = "return 'a'.repeat(2000).replace(/a/g, () => 'x').length;";
    expect(execute(ordinary, host.clone(), limits.clone(), cancel()).await, &json!(2000));
    let restricted = Limits { max_steps: Some(1000), ..limits };
    let result = execute(over_budget, host, restricted, cancel()).await;
    assert_eq!(result.error.unwrap().kind, "limit");
    println!("Regex replacement smoke passed (ordinary, durable, legacy operands, invalid plans, explicit policy)");
}