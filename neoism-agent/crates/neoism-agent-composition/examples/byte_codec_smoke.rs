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

fn corrupt_id(value: &mut Value, tag: &str, id: usize) -> bool {
    match value {
        Value::Object(o) if o.contains_key(tag) => { o.insert(tag.into(), json!(id)); true }
        Value::Object(o) => o.values_mut().any(|v| corrupt_id(v, tag, id)),
        Value::Array(a) => a.iter_mut().any(|v| corrupt_id(v, tag, id)),
        _ => false,
    }
}

fn wrong_view(value: &mut Value) -> bool {
    match value {
        Value::Object(o) if o.contains_key("byte_walk") => { o.insert("byte_walk".into(),json!(usize::MAX)); true }
        Value::Object(o) => o.values_mut().any(wrong_view),
        Value::Array(a) => a.iter_mut().any(wrong_view),
        _ => false,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let limits = Limits::default();
    let operations = json!({
        "bulk": [4,true,0,2,"AB",true,"!AaaBaa?",1,5,true,-1,0,1,"4142410000",8192],
        "numeric": [4,-258,"fffffefeffffffff",31,255,255],
        "legacyInputs": ["4142","000700",false,"97",2,"4142",false],
    });
    let expected = json!({
        "node": [true,true,true,true,true,2,true,true,"éCB","a941","Q0I=",")","-_8","abcdabcdab","CCC","0000","00","ff01","ÿ","🦀é",true,true,false,{"type":"Buffer","data":[67]}],
        "bufferCopies": [true,true,2,"085a","0750090a",0,4,2],
        "bufferStats": [2,6,3,6,1,2,2,true,false,false,false,false],
        "buffers": [5,"0000070000","002a","070000",1,true,true,true,0,true,true,false,false,false,2],
        "views": [true,2,2,{"read":1,"written":2},"é",[65,195,88],"2141c3592c",65,89,"4243","414243",4,0,1,"w1k=","89:195",[[0,195],[1,89]]],
        "writes": [" 0x101 ", 255, 1.0 - 2.9, "ff00", [true,true,false,false,false,false,false,false]],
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
    for (file, source, expected) in [
        ("uint8_instance.js", include_str!("fixtures/uint8_instance.js"), json!(["01010203",true,[0,1,2,3],"02060101","0307","03070202",[3,8,4,5],[true,true,3,7,2,3],[3722,2273],true,"07030202",[{"read":2,"written":1},{"read":0,"written":0},{"read":6,"written":1},{"read":4,"written":3}],4,"5aaaff090763",["01",true,true,true,true,10,"0901","01fe"]])),
        ("byte_codec_smoke.js", include_str!("fixtures/byte_codec_smoke.js"), expected),
        ("buffer_operations.js", include_str!("fixtures/buffer_operations.js"), operations),
    ] {
        for result in both(source, &limits).await {
            assert!(result.tool_calls.is_empty());
            expect(result, &expected);
        }
        let Some(reference) = std::env::args_os().nth(1) else { continue };
        let run = Command::new(reference).arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures").join(file))
            .output().expect("launch PsychoScript 0.1.3");
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        let output = String::from_utf8(run.stdout).unwrap();
        let data = output.lines().find_map(|line| line.strip_prefix("ok: ")).unwrap_or_else(|| panic!("{output}"));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
        println!("PsychoScript 0.1.3 matched {file}");
    }

    let walk = r#"
        const b = Uint8Array.of(90,3,2,1,99), a = b.subarray(1,-1);
        const view = a, set = a.setFromHex;
        let calls = 0;
        const result = view.map((v,i,view) => {
            calls++;
            if (i === 1) { view[2] = 8; suspend(); }
            return v+1;
        });
        let detached = false;
        try { set('ff'); } catch(e) { detached = true; }
        const count = a.setFromHex('0a');
        return [result.toHex(), b.toHex(), calls, count, detached];
    "#;
    let host = Arc::new(Host);
    let DurableOutcome::Suspended(saved) = start_durable(walk, host.clone(), limits.clone(), cancel()).await else { panic!("expected map callback pause"); };
    validate_checkpoint(&saved, &host.catalog(), &limits).unwrap();
    let mut bad: Value = serde_json::from_slice(&saved).unwrap();
    assert!(wrong_view(&mut bad));
    assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&saved,&Value::Null,host,limits.clone(),cancel()).await), &json!(["040309","5a0a020863",3,{"read":2,"written":1},true]));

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
    assert!(corrupt_id(&mut bad_handle["heap"]["envs"], "ByteCodec", 99999));
    for bad in [bad_handle, {
        let mut bad = saved.clone();
        // A large buffer is valid; a buffer larger than the recorded allocation is not.
        let claimed = bad["heap"]["allocated"].as_u64().unwrap() as usize;
        bad["heap"]["byte_codecs"][2] = json!({"Bytes": vec![0; claimed + 1]});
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
    for (sort, original) in [(sort.to_owned(), json!([4, 1, 250, 4, 7])), (sort.replace("toSorted", "sort"), json!([250, 7, 4, 4, 1]))] {
    let host = Arc::new(Host);
    let ordinary = execute(&sort.replace("PAUSE", "void 0"), host.clone(), limits.clone(), cancel()).await;
    assert!(ordinary.ok, "{:?}", ordinary.error);
    assert_eq!(ordinary.value[0], json!([250, 7, 4, 4, 1]));
    assert_eq!(ordinary.value[1], original);
    let DurableOutcome::Suspended(checkpoint) = start_durable(&sort.replace("PAUSE", "suspend()"), host.clone(), limits.clone(), cancel()).await else {
        panic!("expected a suspended byte comparison");
    };
    validate_checkpoint(&checkpoint, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&checkpoint, &Value::Null, host, limits.clone(), cancel()).await), &ordinary.value);
    }

    let stream = r#"
        const dst = Uint8Array.of(0, 0, 0, 0, 99), alias = dst;
        const into = new TextEncoder().encodeInto;
        const count = into('🌻é', dst);
        const decoder = new TextDecoder();
        const decode = decoder.decode;
        const stream = {stream: true};
        const first = decode(Uint8Array.of(239, 187), stream);
        const second = decode(Uint8Array.of(191, 240, 159), stream);
        suspend();
        const third = decode(Uint8Array.of(140, 187), stream);
        const fourth = decode(Uint8Array.of(239, 187, 191));
        const fifth = decode(Uint8Array.of(239, 187, 191, 65));
        return [first, second, third, fourth, fifth, count, alias.toHex(), into('é', dst), alias.toHex()];
    "#;
    let host = Arc::new(Host);
    let checkpoint = match start_durable(stream, host.clone(), limits.clone(), cancel()).await {
        DurableOutcome::Suspended(checkpoint) => checkpoint,
        DurableOutcome::Finished(result) => panic!("expected suspended UTF-8 stream: {:?}", result.error),
    };
    let mut corrupt: Value = serde_json::from_slice(&checkpoint).unwrap();
    let decoder = corrupt["heap"]["byte_codecs"].as_array_mut().unwrap().iter_mut()
        .find_map(|entry| entry.get_mut("DecoderStream")).unwrap();
    decoder["pending"] = json!([65]);
    assert!(validate_checkpoint(&serde_json::to_vec(&corrupt).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&checkpoint, &Value::Null, host, limits.clone(), cancel()).await),
        &json!(["", "", "\u{1f33b}", "\u{feff}", "A", {"read":2,"written":4}, "f09f8cbb63", {"read":1,"written":2}, "c3a98cbb63"]));

    let explicit = "return await tools.fixture.echo({ hex: new TextEncoder().encode('é').toHex() });";
    let node_script = r#"
        const b = Buffer.from('abcd'), v = b.slice(1,3), sub = v.subarray(1), text = sub.toString, c = Buffer.from(v);
        const read = sub.readUint8, write = sub.writeUint8;
        write(read() + suspend());
        return [Buffer.isBuffer(v), Buffer.isBuffer(sub), b.buffer === sub.buffer, b.toString(), text(), c.toString()];
    "#;
    let host = Arc::new(Host);
    let checkpoint = match start_durable(node_script, host.clone(), limits.clone(), cancel()).await {
        DurableOutcome::Suspended(checkpoint) => checkpoint,
        DurableOutcome::Finished(result) => panic!("expected suspended Buffer: {:?}", result.error),
    };
    validate_checkpoint(&checkpoint, &host.catalog(), &limits).unwrap();
    let mut bad: Value = serde_json::from_slice(&checkpoint).unwrap();
    bad["heap"]["byte_codecs"][3]["BufferView"]["owner"] = json!(1);
    assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&checkpoint, &json!(1), host, limits.clone(), cancel()).await),
        &json!([true,true,true,"abdd","d","bc"]));
    let views = r#"
        const owner = Uint8Array.of(99, 1, 2, 3, 88), window = owner.subarray(1, 4);
        const alias = window, sub = alias.subarray, tail = sub(1), hex = tail.toHex;
        const cursor = tail.values(), first = cursor.next().value;
        const buf = tail.buffer, tags = new Map([[buf, 'buffer'], [owner, 'bytes']]);
        const cut = buf.slice, before = cut(2, 4);
        tail[1] += suspend();
        return [first, cursor.next().value, hex(), sub(1).byteOffset, alias.toHex(), owner.toHex(),
            new Uint8Array(buf, 3, 1).toHex(), alias.buffer === buf, tags.get(owner.buffer), tags.get(owner),
            new Uint8Array(before).toHex(), new Uint8Array(cut(2, 4)).toHex()];
    "#;
    let host = Arc::new(Host);
    let checkpoint = match start_durable(views, host.clone(), limits.clone(), cancel()).await {
        DurableOutcome::Suspended(checkpoint) => checkpoint,
        DurableOutcome::Finished(result) => panic!("expected suspended byte view: {:?}", result.error),
    };
    validate_checkpoint(&checkpoint, &host.catalog(), &limits).unwrap();
    let saved: Value = serde_json::from_slice(&checkpoint).unwrap();
    assert_eq!(saved["heap"]["byte_codecs"][2], json!({"View":{"owner":0,"start":2,"len":2}}));
    for shape in [json!({"owner":2,"start":0,"len":1}), json!({"owner":1,"start":0,"len":1}),
        json!({"owner":3,"start":0,"len":0}), json!({"owner":0,"start":6,"len":0}),
        json!({"owner":0,"start":4,"len":2}), json!({"owner":0,"start":2,"len":u64::MAX})] {
        let mut bad = saved.clone();
        bad["heap"]["byte_codecs"][2]["View"] = shape;
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    }
    let mut undercharged = saved;
    let mut forged_buffer = undercharged.clone();
    assert!(corrupt_id(&mut forged_buffer["heap"]["envs"], "ArrayBuffer", 2));
    assert!(validate_checkpoint(&serde_json::to_vec(&forged_buffer).unwrap(), &host.catalog(), &limits).is_err());
    undercharged["heap"]["allocated"] = json!(3 * 64 + 5 - 1);
    assert!(validate_checkpoint(&serde_json::to_vec(&undercharged).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&checkpoint, &json!(7), host, limits.clone(), cancel()).await),
        &json!([2, 10, "020a", 2, "01020a", "6301020a58", "0a", true, "buffer", "bytes", "0203", "020a"]));
    let write = r#"
        let dst = Uint8Array.of(7, 0), alias = dst, key = 0, calls = 0;
        function rhs() { calls++; alias[0] = 90; key = 1; dst = Uint8Array.of(4); return suspend(); }
        const sum = (dst[key] += rhs());
        return [calls, sum, alias.toHex(), dst.toHex()];
    "#;
    let host = Arc::new(Host);
    let checkpoint = match start_durable(write, host.clone(), limits.clone(), cancel()).await {
        DurableOutcome::Suspended(checkpoint) => checkpoint,
        DurableOutcome::Finished(result) => panic!("expected suspended byte assignment: {:?}", result.error),
    };
    validate_checkpoint(&checkpoint, &host.catalog(), &limits).unwrap();
    let mut corrupt: Value = serde_json::from_slice(&checkpoint).unwrap();
    corrupt["heap"]["byte_codecs"][0] = json!("Encoder");
    assert!(validate_checkpoint(&serde_json::to_vec(&corrupt).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&checkpoint, &json!(250), host, limits.clone(), cancel()).await),
        &json!([1, 257, "0100", "04"]));
    for result in both(explicit, &limits).await { expect(result, &json!({"hex": "c3a9"})); }
    for result in both("const TextEncoder = 7; return TextEncoder;", &limits).await { expect(result, &json!(7)); }
    for (script, kind) in [
        ("return new TextEncoder();", "type"),
        ("return {nested: [new TextDecoder()]};", "type"),
        ("return await tools.fixture.echo({bytes: new Uint8Array([1])});", "type"),
        ("return JSON.stringify({bytes: new Uint8Array([1])});", "type"),
        ("return new TextDecoder().decode([65]);", "type"),
        ("return new TextDecoder().decode(new Uint8Array(), true);", "type"),
        ("const b = new Uint8Array([65]); const k = '01'; b[k] = 0;", "security"),
        ("const b = new Uint8Array([65]); b[0] = {};", "type"),
        ("const enc = new TextEncoder(); const k = 0; enc[k] = 7;", "security"),
        ("return new ArrayBuffer(-1).byteLength;", "range"),
        ("return new ArrayBuffer(1).slice({});", "type"),
        ("return Buffer.byteLength({});", "type"),
        ("return Buffer.from('x', 'bogus');", "type"),
        ("return Buffer.alloc(0.5);", "range"),
        ("return Buffer.alloc(8).slice(3,5).writeInt32BE(1);", "range"),
        ("return Buffer.alloc(8).readUIntLE(0,7);", "range"),
        ("return Buffer.alloc(8).writeBigUInt64BE(-1n);", "range"),
        ("return Buffer.alloc(8).writeBigUInt64BE(1);", "type"),
        ("return Buffer.alloc(3).swap32();", "range"),
        ("return new Buffer(4);", "type"),
        ("return await tools.fixture.echo(Buffer.of(1));", "type"),
        ("return ArrayBuffer(0);", "type"),
        ("return await tools.fixture.echo({buf: new ArrayBuffer()});", "type"),
        ("return Uint8Array.fromHex('zz').length;", "syntax"),
        ("return Uint8Array.fromBase64('YQ=', {}).length;", "syntax"),
        ("return Uint8Array.fromBase64('YWJj?X', {lastChunkHandling: 'stop-before-partial'}).length;", "syntax"),
        ("return Uint8Array.fromBase64('YQ', {lastChunkHandling: 'strict'}).length;", "syntax"),
        ("return Uint8Array.fromBase64('YQ', {alphabet: 7}).length;", "type"),
    ] {
        for result in both(script, &limits).await {
            assert_eq!(result.error.unwrap().kind, kind, "{script}");
            assert!(result.tool_calls.is_empty(), "{script}");
        }
    }
    let wide = "return [new Uint8Array(16385).length, new ArrayBuffer(16385).byteLength, Buffer.alloc(16385).length, Uint8Array.fromBase64('AAAA'.repeat(5462)).length, new TextEncoder().encode('é'.repeat(8193)).length];";
    for result in both(wide, &limits).await {
        expect(result, &json!([16385, 16385, 16385, 16386, 16386]));
    }
    let script = "return new TextDecoder().decode(new Uint8Array(4096)).length;";
    for result in both(script, &limits).await { expect(result, &json!(4096)); }
    for bounded in [Limits { max_steps: Some(1000), ..limits.clone() }, Limits { max_data_bytes: Some(8192), ..limits }] {
        for result in both(script, &bounded).await { assert_eq!(result.error.unwrap().kind, "limit"); }
    }
    println!("SillyScript ordinary and durable byte codec checks passed");
}