//! `nice -n 15 cargo run --locked --jobs 1 -p neoism-agent-composition --example date_smoke -- /tmp/neoism-psychoscript-reference-013/debug/examples/run`
use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome,
    ExecutionResult, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::{process::Command, sync::{atomic::AtomicBool, Arc}};

struct Host;

impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor { path: "demo.echo".into(), description: "Local fixture".into(), signature: "tools.demo.echo(value)".into() }]
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("the JSON boundary should reject Date before host dispatch")
    }
}

fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }

fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected pause") };
    result
}

fn expect(result: ExecutionResult, expected: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(&result.value, expected);
}

fn replace_date_field(value: &mut Value, field: &str, replacement: &Value) -> bool {
    match value {
        Value::Object(object) if object.len() == 1 && object.contains_key("Date") => {
            object.get_mut("Date").unwrap()[field] = replacement.clone();
            true
        }
        Value::Object(object) => object.values_mut().any(|v| replace_date_field(v, field, replacement)),
        Value::Array(array) => array.iter_mut().any(|v| replace_date_field(v, field, replacement)),
        _ => false,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(Host);
    let limits = Limits::default();
    let script = include_str!("fixtures/date_smoke.js");
    let expected = json!({
        "parse": [3600000, 123, 951782400000_i64, 0, 86400000, -2203891200000_i64, 8640000000000000_i64, true],
        "utc": [0, 0, 0, 0, -1, 1, true, true, true, 0],
        "values": [0, -1, "1969-12-31T23:59:59.999Z", "+275760-09-13T00:00:00.000Z",
            "-271821-04-20T00:00:00.000Z", -8640000000000000_i64, 0, "1970-01-01T00:00:00.000Z", "object", true],
        "invalid": [true, true, null, true, true, true],
        "fields": [1969, 11, 31, 3, 23, 59, 59, 999, 4, 275760, -271821, true],
        "utcText": ["Thu, 01 Jan 1970 00:00:00 GMT", "Wed, 31 Dec 1969 23:59:59 GMT", "Tue, 20 Apr -271821 00:00:00 GMT", "Invalid Date"],
        "gmtParse": [0, -1000, 951782400000_i64],
        "setters": [true, "0005-03-01T00:00:00.000Z", "0006-01-01T00:01:02.300Z", true],
        "aliases": ["1969-12-31T23:59:59.999Z", "Invalid Date", true],
        "parts": ["Wed Dec 31 1969", "23:59:59 GMT+0000 (Coordinated Universal Time)", "Invalid Date", "Invalid Date"],
        "localNames": [1969, 11, 31, 3, 23, 59, 59, 999, 0, true],
        "components": ["1970-01-01T00:00:00.000Z", -1, "2000-03-01T00:00:00.000Z", true],
        "json": r#"["1970-01-01T00:00:00.000Z",{"date":null}]"#
    });
    expect(execute(script, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(script, host.clone(), limits.clone(), cancel()).await), &expected);

    if let Some(reference) = std::env::args_os().nth(1) {
        let output = Command::new(reference)
            .env("TZ", "UTC0")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/date_smoke.js"))
            .output().expect("launch PsychoScript 0.1.3");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let data = stdout.lines().find_map(|line| line.strip_prefix("ok: "))
            .unwrap_or_else(|| panic!("PsychoScript did not return a value: {stdout}"));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
        println!("Shared Date fixture: ordinary and durable SillyScript agree with PsychoScript 0.1.3");
    } else {
        println!("Shared Date fixture: ordinary and durable SillyScript passed (no reference runner supplied)");
    }

    let checkpoint = r#"
        const date = new Date(-1), bad = new Date('bad'), alias = date, iso = date.toISOString;
        const map = new Map([[date, bad]]), promise = Promise.resolve(date);
        let evaluations = 0;
        const [retained, other] = [date, new Date(1969 + 0 * evaluations++, 11, 31, 23, 59, 59, suspend())];
        return [iso(), map.get(alias).toJSON(), date === alias, date === await promise,
            date === retained, date === other, date === new Date(-1), other.getTime(), Number.isNaN(bad.getTime()), evaluations];
    "#;
    let DurableOutcome::Suspended(bytes) = start_durable(checkpoint, host.clone(), limits.clone(), cancel()).await else {
        panic!("checkpoint fixture did not suspend");
    };
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    for (field, wrong) in [("ms", json!(8640000000000001_i64)), ("ms", json!(0.5)), ("id", json!(0))] {
        let mut corrupt: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(replace_date_field(&mut corrupt, field, &wrong));
        assert!(validate_checkpoint(&serde_json::to_vec(&corrupt).unwrap(), &host.catalog(), &limits).is_err());
    }
    expect(finished(resume_durable_with_value(&bytes, &json!(999), host.clone(), limits.clone(), cancel()).await),
        &json!(["1969-12-31T23:59:59.999Z", null, true, true, true, false, false, -1, true, 1]));

    let updated = r#"
        const date = new Date('bad'), alias = date, read = date.getTime;
        const map = new Map([[date, 'original']]);
        const updated = alias.setTime('0x10');
        const copy = new Date(date);
        alias.setUTCMilliseconds(23);
        suspend();
        const before = [read(), copy.getTime(), JSON.stringify(date), map.get(alias)];
        return [updated, before, Number.isNaN(alias.setTime()), date.toJSON(), copy.getTime()];
    "#;
    let DurableOutcome::Suspended(bytes) = start_durable(updated, host.clone(), limits.clone(), cancel()).await else {
        panic!("Date update checkpoint did not suspend");
    };
    let mut corrupt: Value = serde_json::from_slice(&bytes).unwrap();
    let updates = corrupt["heap"]["date_updates"].as_object_mut().unwrap();
    *updates.values_mut().next().unwrap() = json!(8640000000000001_i64);
    assert!(validate_checkpoint(&serde_json::to_vec(&corrupt).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!([16, [23, 16, "\"1970-01-01T00:00:00.023Z\"", "original"], true, null, 16]));

    for (script, kind) in [
        ("return new Date();", "unsupported"),
        ("return Date();", "unsupported"),
        ("return Date.now();", "unsupported"),
        ("const D = {ctor: Date}.ctor; return new D();", "unsupported"),
        ("const D = {ctor: Date}; return D.ctor();", "unsupported"),
        ("return {date: new Date(0)};", "type"),
        ("return await tools.demo.echo({date: new Date(0)});", "type"),
        ("return new Date('bad').toISOString();", "range"),
    ] {
        let ordinary = execute(script, host.clone(), limits.clone(), cancel()).await;
        let durable = finished(start_durable(script, host.clone(), limits.clone(), cancel()).await);
        for result in [ordinary, durable] {
            assert!(!result.ok, "{script}");
            assert_eq!(result.error.unwrap().kind, kind, "{script}");
        }
    }
    let rejected = "return ['1970-01-01T00:00','1970-01-01 00:00Z','Thu, 31 Feb 1970 00:00:00 GMT', '1970-01-01T00:00:60Z', '1970-01-01T24:01Z'].map(s => Number.isNaN(Date.parse(s)));";
    expect(execute(rejected, host.clone(), limits.clone(), cancel()).await, &json!([true, true, true, true, true]));
    expect(finished(start_durable(rejected, host, limits, cancel()).await), &json!([true, true, true, true, true]));
    println!("Date checkpoint resume, malformed snapshots, and deterministic/host JSON boundaries passed");
}