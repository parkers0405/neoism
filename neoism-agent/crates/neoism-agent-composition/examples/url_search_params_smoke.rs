//! `nice -n 15 cargo run --offline --locked --jobs 1 -p neoism-agent-composition --example url_search_params_smoke -- /tmp/neoism-psychoscript-reference-013/debug/examples/run`
use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome,
    ExecutionResult, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::{process::Command, sync::{atomic::AtomicBool, Arc}};

struct Host;

impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("query operations must not call the host")
    }
}

fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }

fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected pause") };
    result
}

fn expect(result: ExecutionResult, expected: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert!(result.tool_calls.is_empty());
    assert_eq!(&result.value, expected);
}

async fn both(source: &str, limits: &Limits) -> [ExecutionResult; 2] {
    [execute(source, Arc::new(Host), limits.clone(), cancel()).await,
        finished(start_durable(source, Arc::new(Host), limits.clone(), cancel()).await)]
}

fn corrupt(value: &mut Value, tag: &str, change: &impl Fn(&mut Value) -> bool) -> bool {
    match value {
        Value::Object(object) if object.len() == 1 && object.contains_key(tag) => change(object.get_mut(tag).unwrap()),
        Value::Object(object) => object.values_mut().any(|item| corrupt(item, tag, change)),
        Value::Array(items) => items.iter_mut().any(|item| corrupt(item, tag, change)),
        _ => false,
    }
}

#[track_caller]
fn reject(bad: Value, limits: &Limits) {
    assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &[], limits).is_err());
}

fn compare_reference(reference: &std::ffi::OsStr, fixture: &str, expected: &Value) {
    let output = Command::new(reference).arg(format!("{}/examples/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR")))
        .output().expect("launch installed PsychoScript 0.1.3");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let data = stdout.lines().find_map(|line| line.strip_prefix("ok: "))
        .unwrap_or_else(|| panic!("PsychoScript did not return a value: {stdout}"));
    assert_eq!(&serde_json::from_str::<Value>(data).unwrap(), expected);
    println!("Installed PsychoScript 0.1.3 matches {fixture}");
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let limits = Limits::default();
    let script = include_str!("fixtures/url_search_params_smoke.js");
    let expected = json!({
        "reads": [7, null, "1", ["1", "2"], " +", "�", "", "blank", true, false, true],
        "mutated": "a=new&space=+%2B&tilde=%7E&bad=%EF%BF%BD&flag=&=blank&z=true",
        "copy": "a=1&a=2&space=+%2B&tilde=%7E&bad=%EF%BF%BD&flag=&=blank",
        "pairs": "=null&%F0%90%80%80=false&%EE%80%80=1&%EE%80%80=2",
        "map": "a=1&b=true", "record": "a=1&b=false&c=undefined",
        "primitives": ["", "null=", "true=", "42=", "%3Fx=y"],
        "errors": ["requires new", "requires value", "requires name", "pair arity"],
        "linked": ["https://example.org/p?q=a%20b&raw=~#frag", "?q=a+b&raw=%7E", "q=a+b&raw=%7E",
            "https://example.org/p?q=a%2Bb&raw=%7E#frag", "https://example.org/p#frag", "", 0, true, "mailto:a#f", "b"],
        "json": r#"[{},"https://example.org/p#frag"]"#,
    });
    let reference = std::env::args_os().nth(1);
    if let Some(reference) = &reference {
        compare_reference(reference, "url_search_params_smoke.js", &expected);
    }
    for result in both(script, &limits).await { expect(result, &expected); }

    let script = r#"
        const url = new URL('https://example.org/?x=1');
        const linked = url.searchParams, copy = new URLSearchParams(linked);
        const map = new Map([[linked, 'linked'], [copy, 'copy']]);
        const promise = Promise.resolve(linked), stringify = copy.toString;
        linked.append('x', suspend());
        return [url.href, linked === await promise, linked === url.searchParams,
            map.get(url.searchParams), map.get(copy), stringify(), linked.getAll('x')];
    "#;
    let DurableOutcome::Suspended(bytes) = start_durable(script, Arc::new(Host), limits.clone(), cancel()).await else {
        panic!("URLSearchParams fixture did not suspend");
    };
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    for tag in ["Owned", "Linked"] {
        let mut bad = saved.clone();
        assert!(corrupt(&mut bad, tag, &|id| { *id = json!(99999); true }));
        reject(bad, &limits);
    }
    let mut bad = saved.clone();
    assert!(corrupt(&mut bad["frames"], "Linked", &|id| { *id = json!(99999); true }));
    reject(bad, &limits);
    let mut bad = saved.clone();
    assert!(corrupt(&mut bad["frames"], "Method", &|method| {
        if method[1] != "append" { return false; }
        method[1] = json!("href");
        true
    }));
    reject(bad, &limits);
    for arena in [Value::Null, json!([]), json!([[ ["x", 42] ]]), json!([[ ["x".repeat(65536), ""] ]])] {
        let mut bad = saved.clone();
        bad["heap"]["search_params"] = arena;
        reject(bad, &limits);
    }
    let mut bad = saved.clone();
    bad["heap"]["allocated"] = json!(128);
    reject(bad, &limits);
    expect(finished(resume_durable_with_value(&bytes, &json!("a+b"), Arc::new(Host), limits.clone(), cancel()).await),
        &json!(["https://example.org/?x=1&x=a%2Bb", true, true, "linked", "copy", "x=1", ["1", "a+b"]]));

    let script = include_str!("fixtures/url_search_params_iteration_smoke.js");
    let expected = json!([
        [true, false, "b", "a", "b", ["a", "", "bad"]], ["0", "1", "2", " +", "�"],
        ["b", "not stored"], ["a", "1"], ["bad", "�"], [], true, true,
        "q", ["z", "end"], [["q", "0"], ["z", "2"], ["end", "3"]], "?q=1&z=2&end=3",
        [["", " +", true], ["b", "changed", true], ["bad", "�", true], ["later", "ignored by exhausted cursor", true]],
        [["q", "1"], ["z", "2"], ["end", "3"]], ["q1", "z2", "end3"], [["q", "1"], ["z", "2"], ["end", "3"]], [["q", "1"]],
        {"q": "1", "z": "2", "end": "3"}, "2", [1, 255],
        [["0", "length"], ["0", "1", "length"], ["end", "q", "z"], []]
    ]);
    if let Some(reference) = &reference {
        compare_reference(reference, "url_search_params_iteration_smoke.js", &expected);
    }
    for result in both(script, &limits).await { expect(result, &expected); }

    let script = r#"
        const p = new URLSearchParams('a=1&a=2'), url = new URL('https://example.org/?q=0&q=1');
        const make = url.searchParams['entries'], linked = make(), next = linked.next;
        const values = p.values(), alias = Promise.resolve(values), seen = [];
        values.next(); values.next();
        next();
        p.delete('a');
        for (const [k, v] of url.searchParams) {
            seen.push([k, v]);
            if (v === '0') {
                url.searchParams.delete('q');
                url.searchParams.append('skip', suspend());
                url.searchParams.append('see', 'yes');
                p.append('one', 'first'); p.append('two', 'second'); p.append('three', 'third');
            }
        }
        const copy = new URLSearchParams(linked);
        return [seen, copy.toString(), linked.next().done, values === await alias, values.next().value];
    "#;
    let DurableOutcome::Suspended(bytes) = start_durable(script, Arc::new(Host), limits.clone(), cancel()).await else {
        panic!("URLSearchParams iteration did not suspend");
    };
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(saved["heap"].get("collections").is_none());
    assert_eq!(saved["heap"]["collection_iterators"][1]["position"], 2);
    for (cursor, field, invalid) in [
        (0, "target", json!({"Linked": 99999})),
        (1, "target", json!({"Owned": 99999})),
        (0, "target", json!(0)),
        (0, "position", json!(8193)),
        (1, "position", json!(32769)),
        (0, "projection", json!("Unknown")),
    ] {
        let mut bad = saved.clone();
        bad["heap"]["collection_iterators"][cursor][field] = invalid;
        reject(bad, &limits);
    }
    let mut bad = saved.clone();
    bad["heap"]["allocated"] = json!(128);
    reject(bad, &limits);
    let mut bad = saved.clone();
    assert!(corrupt(&mut bad["heap"]["promises"], "CollectionIterator", &|id| { *id = json!(99999); true }));
    reject(bad, &limits);
    let mut bad = saved.clone();
    assert!(corrupt(&mut bad, "CollectionIteratorLoop", &|frame| { frame["iterator"] = json!(99999); true }));
    reject(bad, &limits);
    let mut bad = saved.clone();
    assert!(corrupt(&mut bad["heap"]["envs"], "Method", &|method| {
        if method[1] != "next" { return false; }
        method[1] = json!("entries");
        true
    }));
    reject(bad, &limits);
    expect(finished(resume_durable_with_value(&bytes, &json!("no"), Arc::new(Host), limits.clone(), cancel()).await),
        &json!([[ ["q", "0"], ["see", "yes"] ], "see=yes", true, true, "third"]));

    for (script, expected) in [
        ("return new URLSearchParams('a=1');", "type"),
        ("const u = new URL('https://example.org'); u.searchParams = new URLSearchParams();", "type"),
        ("const p = new URLSearchParams(); p.size = 2;", "security"),
        ("const p = new URLSearchParams(); const key = 'forEach'; return p[key](1);", "type"),
        ("return new URLSearchParams('a=1').entries();", "type"),
        ("return JSON.stringify(new URLSearchParams('a=1').entries());", "type"),
        ("return new URLSearchParams('x'.repeat(16385)).size;", "limit"),
    ] {
        for result in both(script, &limits).await {
            assert!(result.tool_calls.is_empty());
            assert_eq!(result.error.unwrap().kind, expected, "{script}");
        }
    }
    let wide_steps = Limits { max_steps: Some(1_000_000), ..limits.clone() };
    for (script, message) in [
        ("const p = new URLSearchParams(); p.append('x', 'a'.repeat(16384)); p.append('y', 'a'.repeat(16384)); p.append('z', 'a'.repeat(16384)); p.append('w', 'a'.repeat(16384));", "64 KiB decoded list"),
        ("const u = new URL('https://example.org'); u.searchParams.set('x', '%'.repeat(5500));", "URL exceeds the 16 KiB"),
    ] {
        for result in both(script, &wide_steps).await {
            let error = result.error.unwrap();
            assert_eq!(error.kind, "limit");
            assert!(error.message.contains(message), "{script}: {error:?}");
        }
    }
    let script = "return new URLSearchParams('a=xy&'.repeat(600)).getAll('a').length;";
    for result in both(script, &limits).await { expect(result, &json!(600)); }
    for restricted in [Limits { max_steps: Some(500), ..limits.clone() }, Limits { max_data_bytes: Some(24 * 1024), ..limits.clone() }] {
        for result in both(script, &restricted).await { assert_eq!(result.error.unwrap().kind, "limit"); }
    }
    let script = "const url = new URL('https://example.org/?' + 'a=1&'.repeat(30)); let n = 0; for (const _ of url.searchParams) n++; return n;";
    for result in both(script, &limits).await { expect(result, &json!(30)); }
    for result in both(script, &Limits { max_steps: Some(2500), ..limits.clone() }).await {
        assert_eq!(result.error.unwrap().kind, "limit");
    }
    let script = "const p = new URLSearchParams('a=1&a=2'); for (let i = 0; i < 100; i++) p.entries(); return p.size;";
    for result in both(script, &limits).await { expect(result, &json!(2)); }
    for result in both(script, &Limits { max_data_bytes: Some(8 * 1024), ..limits }).await {
        assert_eq!(result.error.unwrap().kind, "limit");
    }
    let callbacks = r#"
        const url = new URL('https://example.test/?a=1&a=2');
        const params = url.searchParams;
        const seen = [];
        params.forEach((value, key, owner) => {
            seen.push([key, value, owner === params]);
            if (value === '1') params.append('b', PAUSE);
        });
        return [seen, url.search];
    "#;
    let expected = json!([[ ["a", "1", true], ["a", "2", true] ], "?a=1&a=2&b=3"]);
    expect(execute(&callbacks.replace("PAUSE", "'3'"), Arc::new(Host), limits.clone(), cancel()).await, &expected);
    let DurableOutcome::Suspended(bytes) = start_durable(&callbacks.replace("PAUSE", "suspend()"),
        Arc::new(Host), limits.clone(), cancel()).await else { panic!("expected a query callback checkpoint"); };
    expect(finished(resume_durable_with_value(&bytes, &json!("3"), Arc::new(Host), limits, cancel()).await), &expected);
    println!("Ordinary and durable URLSearchParams iteration, callbacks, checkpoint validation/resume, budgets, and no-host boundary passed");
}