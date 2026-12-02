//! Focused ordinary, durable, and optional PsychoScript 0.1.3 comparison.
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
        vec![ToolDescriptor { path: "fixture.echo".into(), description: "JSON fixture".into(), signature: "tools.fixture.echo(value)".into() }]
    }

    fn call(&self, path: String, value: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!(path, "fixture.echo");
        assert_eq!(value, json!({"hex": "c3a9"}));
        Box::pin(async move { Ok(value) })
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

async fn both(script: &str, limits: &Limits) -> [ExecutionResult; 2] {
    [execute(script, Arc::new(Host), limits.clone(), cancel()).await,
        finished(start_durable(script, Arc::new(Host), limits.clone(), cancel()).await)]
}

fn corrupt_id(value: &mut Value) -> bool {
    match value {
        Value::Object(o) if o.contains_key("ByteCodec") => { o.insert("ByteCodec".into(), json!(99999)); true }
        Value::Object(o) => o.values_mut().any(corrupt_id),
        Value::Array(a) => a.iter_mut().any(corrupt_id),
        _ => false,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let limits = Limits::default();
    let expected = json!({
        "details": ["utf-8", "utf-8", false, true, true],
        "bytes": [7, 7, 0, 195, 128, true, true, "41c3a9f09fa680"],
        "identity": [false, true, 9],
        "decoded": ["Aé🦀", "A", "A", "\u{feff}A", "�A��", ""],
        "arrays": [[65, 195, 169, 240, 159, 166, 128], [65, 196, 171, 243, 163, 171, 134]],
        "iterated": [65, 195, 0, 255],
        "coercion": ["", "313233", "0000", "00ff010000"],
        "binary": [1, 1, "+/8=", "-_8", "fbff", "ff", "61", "616263", "616263", true],
        "copies": ["01ff", "ff", 0, true, "fb00", "0104"],
        "searches": [true, false, 2, 2, 0, -1],
        "cursors": [[0, 1], [251, 255], [[0, 251], [1, 255]]],
        "delegated": [[251, 255], [251, 255]],
        "text": ["251:255", "251,255", ""],
        "changedCopies": ["fffb", "fb01", "0202030c", "fbff", "0c030202"],
        "errors": [true, true, true]
    });
    for result in both(include_str!("fixtures/byte_codec_smoke.js"), &limits).await {
        assert!(result.tool_calls.is_empty());
        expect(result, &expected);
    }
    if let Some(reference) = std::env::args_os().nth(1) {
        let run = Command::new(reference).arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/byte_codec_smoke.js"))
            .output().expect("launch PsychoScript 0.1.3");
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        let output = String::from_utf8(run.stdout).unwrap();
        let data = output.lines().find_map(|line| line.strip_prefix("ok: ")).unwrap_or_else(|| panic!("{output}"));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
        println!("PsychoScript 0.1.3 matched the shared UTF-8 fixture");
    }

    let script = r#"
        const enc = new TextEncoder(), dec = new TextDecoder(undefined, {fatal: true});
        const bytes = enc.encode('é'), hex = bytes.toHex, base64 = bytes.toBase64, decode = dec.decode, slice = bytes.slice;
        const map = new Map([[bytes, dec]]), promise = Promise.resolve(bytes);
        let calls = 0;
        const cursor = bytes.entries();
        const head = cursor.next().value;
        function* delegated() { yield* bytes; }
        const reader = delegated();
        const firstByte = reader.next().value;
        function* source() { yield 4; yield 5; }
        const copied = Uint8Array.from(source(), (value, index) => {
            calls++;
            if (index === 1) { suspend(); }
            return value + index;
        });
        const alias = bytes;
        return [bytes === alias, bytes === await promise, map.get(alias) === dec,
            bytes === new Uint8Array(bytes), hex(), base64(), decode(alias), slice(-1).toHex(), copied.toHex(), calls,
            head, Array.from(cursor), firstByte, Array.from(reader)];
    "#;
    let host = Arc::new(Host);
    let DurableOutcome::Suspended(checkpoint) = start_durable(script, host.clone(), limits.clone(), cancel()).await else {
        panic!("unexpected completed checkpoint fixture");
    };
    validate_checkpoint(&checkpoint, &host.catalog(), &limits).unwrap();
    let saved: Value = serde_json::from_slice(&checkpoint).unwrap();
    let mut bad_handle = saved.clone();
    assert!(corrupt_id(&mut bad_handle["heap"]["envs"]));
    for bad in [bad_handle, {
        let mut bad = saved.clone();
        bad["heap"]["byte_codecs"][2] = json!({"Bytes": vec![0; 16385]});
        bad
    }, {
        let mut bad = saved.clone();
        bad["heap"]["byte_codecs"][2] = json!({"Bytes": [256]});
        bad
    }, {
        let mut bad = saved.clone();
        bad["heap"]["byte_codecs"][1] = json!("Encoder");
        bad
    }, {
        let mut bad = saved.clone();
        bad["heap"]["allocated"] = json!(0);
        bad
    }] {
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    }
    expect(finished(resume_durable_with_value(&checkpoint, &json!("!"), host, limits.clone(), cancel()).await),
        &json!([true, true, true, false, "c3a9", "w6k=", "é", "a9", "0406", 2, [0, 195], [[1, 169]], 195, [169]]));

    let sort = r#"
        const original = Uint8Array.of(4, 1, 250, 4, 7);
        const comparisons = [];
        const sorted = original.toSorted((left, right) => {
            comparisons.push([left, right]);
            if (comparisons.length === 4) { PAUSE; }
            return right - left;
        });
        return [Array.from(sorted), Array.from(original), comparisons];
    "#;
    let host = Arc::new(Host);
    let ordinary = execute(&sort.replace("PAUSE", "void 0"), host.clone(), limits.clone(), cancel()).await;
    assert!(ordinary.ok, "{:?}", ordinary.error);
    assert_eq!(ordinary.value[0], json!([250, 7, 4, 4, 1]));
    assert_eq!(ordinary.value[1], json!([4, 1, 250, 4, 7]));
    let DurableOutcome::Suspended(checkpoint) = start_durable(&sort.replace("PAUSE", "suspend()"), host.clone(), limits.clone(), cancel()).await else {
        panic!("expected a suspended byte comparison");
    };
    validate_checkpoint(&checkpoint, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&checkpoint, &Value::Null, host, limits.clone(), cancel()).await), &ordinary.value);

    let stream = r#"
        const decoder = new TextDecoder();
        const decode = decoder.decode;
        const stream = {stream: true};
        const first = decode(Uint8Array.of(239, 187), stream);
        const second = decode(Uint8Array.of(191, 240, 159), stream);
        suspend();
        const third = decode(Uint8Array.of(140, 187), stream);
        const fourth = decode(Uint8Array.of(239, 187, 191));
        const fifth = decode(Uint8Array.of(239, 187, 191, 65));
        return [first, second, third, fourth, fifth];
    "#;
    let host = Arc::new(Host);
    let DurableOutcome::Suspended(checkpoint) = start_durable(stream, host.clone(), limits.clone(), cancel()).await else {
        panic!("expected suspended UTF-8 stream");
    };
    let mut corrupt: Value = serde_json::from_slice(&checkpoint).unwrap();
    let decoder = corrupt["heap"]["byte_codecs"].as_array_mut().unwrap().iter_mut()
        .find_map(|entry| entry.get_mut("DecoderStream")).unwrap();
    decoder["pending"] = json!([65]);
    assert!(validate_checkpoint(&serde_json::to_vec(&corrupt).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&checkpoint, &Value::Null, host, limits.clone(), cancel()).await),
        &json!(["", "", "\u{1f33b}", "\u{feff}", "A"]));

    let explicit = "return await tools.fixture.echo({ hex: new TextEncoder().encode('é').toHex() });";
    for result in both(explicit, &limits).await { expect(result, &json!({"hex": "c3a9"})); }
    for result in both("const TextEncoder = 7; return TextEncoder;", &limits).await { expect(result, &json!(7)); }
    for (script, kind) in [
        ("return new TextEncoder();", "type"),
        ("return {nested: [new TextDecoder()]};", "type"),
        ("return await tools.fixture.echo({bytes: new Uint8Array([1])});", "type"),
        ("return JSON.stringify({bytes: new Uint8Array([1])});", "type"),
        ("return new TextDecoder().decode([65]);", "type"),
        ("return new TextDecoder().decode(new Uint8Array(), true);", "type"),
        ("const b = new Uint8Array([65]); b[0] = 0;", "security"),
        ("return new Uint8Array(16385).length;", "limit"),
        ("return Uint8Array.fromHex('zz').length;", "syntax"),
        ("return Uint8Array.fromBase64('YQ=', {}).length;", "syntax"),
        ("return Uint8Array.fromBase64('YWJj?X', {lastChunkHandling: 'stop-before-partial'}).length;", "syntax"),
        ("return Uint8Array.fromBase64('YQ', {lastChunkHandling: 'strict'}).length;", "syntax"),
        ("return Uint8Array.fromBase64('YQ', {alphabet: 7}).length;", "type"),
        ("return Uint8Array.fromBase64('AAAA'.repeat(5462)).length;", "limit"),
        ("return new TextEncoder().encode('é'.repeat(8193)).length;", "limit"),
    ] {
        for result in both(script, &limits).await {
            assert_eq!(result.error.unwrap().kind, kind, "{script}");
            assert!(result.tool_calls.is_empty(), "{script}");
        }
    }
    let script = "return new TextDecoder().decode(new Uint8Array(4096)).length;";
    for result in both(script, &limits).await { expect(result, &json!(4096)); }
    for bounded in [Limits { max_steps: 1000, ..limits.clone() }, Limits { max_data_bytes: 8192, ..limits }] {
        for result in both(script, &bounded).await { assert_eq!(result.error.unwrap().kind, "limit"); }
    }
    println!("SillyScript ordinary and durable byte codec checks passed");
}