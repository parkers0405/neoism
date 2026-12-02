//! Run with `nice -n 15 cargo run --locked --jobs 1 -p neoism-agent-composition --example async_yield_star_smoke`.
use futures::future::{pending, BoxFuture};
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, start_durable_with_pause, validate_checkpoint,
    DurableHostCall, DurableOutcome, ExecutionResult, Limits, PauseHandle, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, Arc};

#[derive(Default)]
struct Host {
    pause: Option<PauseHandle>,
    starts: AtomicUsize,
    attaches: AtomicUsize,
}

impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor { path: "demo.value".into(), description: "Local fixture".into(), signature: "tools.demo.value({n})".into() }]
    }

    fn call(&self, _: String, input: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async move { Ok(input["n"].clone()) })
    }

    fn start_durable_call(&self, _: &str, input: &Value, _: Arc<AtomicBool>) -> Option<BoxFuture<'static, Result<DurableHostCall, String>>> {
        let pause = self.pause.clone()?;
        self.starts.fetch_add(1, Ordering::SeqCst);
        let handle = input["n"].as_i64().unwrap().to_string();
        Some(Box::pin(async move {
            Ok(DurableHostCall { handle, result: Box::pin(async move { pause.request(); pending().await }) })
        }))
    }

    fn reattach_durable_call(&self, path: &str, handle: &str) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!(path, "demo.value");
        self.attaches.fetch_add(1, Ordering::SeqCst);
        let n = handle.parse::<i64>().unwrap();
        Box::pin(async move { if n < 0 { Err("durable rejection".into()) } else { Ok(json!(n)) } })
    }
}

fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }

fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected pause") };
    result
}

fn suspended(outcome: DurableOutcome) -> Vec<u8> {
    match outcome {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected pause: {result:?}"),
    }
}

fn expect(result: ExecutionResult, expected: Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
}

fn field_mut<'a>(value: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    match value {
        Value::Object(map) => {
            if map.contains_key(key) { map.get_mut(key) }
            else { map.values_mut().find_map(|v| field_mut(v, key)) }
        }
        Value::Array(values) => values.iter_mut().find_map(|v| field_mut(v, key)),
        _ => None,
    }
}

async fn receive_checkpoints(host: &Arc<Host>, limits: &Limits) {
    let parked = r#"
        function* sync() { const value = yield 1; return value; }
        async function* structured() { { let value = yield 2; value += 1; return value; } }
        const s = sync(), a = structured();
        const first = s.next(90).value, second = (await a.next(91)).value;
        const data = suspend();
        return [first, second, s.next(data).value, (await a.next(data)).value];
    "#;
    let bytes = suspended(start_durable(parked, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    let env = forged["heap"]["generators"][0]["Ready"]["env"].as_u64().unwrap() as usize;
    forged["heap"]["envs"][env]["vars"]["value"] = json!(["Undefined", true]);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &json!(6), host.clone(), limits.clone(), cancel()).await), json!([1, 2, 6, 7]));

    // The head is waiting on a host promise that its receiving yield produced.
    // Its successors hold distinct input handles; no input is awaited eagerly.
    let source = r#"
        const trace = [], payload = {x: 13}, sent = Promise.resolve(21);
        async function* g() {
            const a = yield (trace.push('first'), tools.demo.value({n: 7}));
            const b = yield (trace.push('second'), a.x);
            return [a === payload, b === sent, await b];
        }
        const it = g(), first = it.next(100), second = it.next(payload), third = it.next(sent);
        return [(await first).value, (await second).value, (await third).value, trace];
    "#;
    let pause = PauseHandle::default();
    let parked_host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
    let bytes = suspended(start_durable_with_pause(source, parked_host.clone(), limits.clone(), cancel(), &pause).await);
    validate_checkpoint(&bytes, &parked_host.catalog(), limits).unwrap();
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    let jobs = snapshot["heap"]["promises"].as_array().unwrap();
    let head = jobs.iter().position(|p| p["Native"]["GeneratorPull"]["active"].is_object()).unwrap();
    assert_eq!(jobs[head + 1]["Native"]["GeneratorPull"]["previous"], json!(head));
    assert_eq!(jobs[head + 2]["Native"]["GeneratorPull"]["previous"], json!(head + 1));
    assert!(jobs[head + 1]["Native"]["GeneratorPull"]["request"]["NextValue"]["Object"].is_number());
    assert!(jobs[head + 2]["Native"]["GeneratorPull"]["request"]["NextValue"]["Promise"].is_number());
    for (job, key, replacement) in [
        (head, "request", json!({"NextValue": {"Object": 0}})),
        (head, "active", Value::Null),
        (head + 1, "request", json!({"NextValue": {"Object": 999999}})),
        (head + 2, "request", json!({"NextValue": {"Promise": head + 2}})),
        (head + 2, "request", json!({"NextValue": {"Method": [{"Promise": head + 2}, "then"]}})),
        (head + 2, "previous", json!(head)),
    ] {
        let mut forged = snapshot.clone();
        forged["heap"]["promises"][job]["Native"]["GeneratorPull"][key] = replacement;
        let bad_bytes = serde_json::to_vec(&forged).unwrap();
        assert!(validate_checkpoint(&bad_bytes, &parked_host.catalog(), limits).is_err());
        let result = finished(resume_durable_with_value(&bad_bytes, &Value::Null, parked_host.clone(), limits.clone(), cancel()).await);
        assert_eq!(result.error.unwrap().kind, "checkpoint");
        assert_eq!(parked_host.attaches.load(Ordering::SeqCst), 0);
    }
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, parked_host.clone(), limits.clone(), cancel()).await),
        json!([7, 13, [true, true, 21], ["first", "second"]]));
    assert_eq!(parked_host.starts.load(Ordering::SeqCst), 1);
    assert_eq!(parked_host.attaches.load(Ordering::SeqCst), 1);

    // The next pull binds x before it parks in a second operand. Restore must
    // resume the operand exactly once, not apply the request to x again.
    for (open, close) in [("", ""), ("{", "}")] {
        let source = format!(r#"
            const trace = [];
            async function* g() {{ {open}
                const x = yield 1;
                const y = yield (trace.push(x), suspend());
                return [x, y];
            {close} }}
            const it = g(), a = it.next(), b = it.next('input'), c = it.next('last');
            return [(await a).value, (await b).value, (await c).value, trace];
        "#);
        let bytes = suspended(start_durable(&source, host.clone(), limits.clone(), cancel()).await);
        validate_checkpoint(&bytes, &host.catalog(), limits).unwrap();
        expect(finished(resume_durable_with_value(&bytes, &json!(2), host.clone(), limits.clone(), cancel()).await),
            json!([1, 2, ["input", "last"], ["input"]]));
    }

    // The loop continuation, rather than a direct request, owns this operand.
    let loop_source = r#"
        async function* producer() { { const x = yield suspend(); yield x === undefined; } }
        const out = [];
        for await (const item of producer()) out.push(item);
        return out;
    "#;
    let bytes = suspended(start_durable(loop_source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &json!(5), host.clone(), limits.clone(), cancel()).await), json!([5, true]));
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let limits = Limits::default();
    let host = Arc::new(Host::default());
    let requests = include_str!("fixtures/async_generator_request_smoke.js");
    let expected = json!([{"value":1,"done":false}, {"value":7,"done":true}, true, true,
        {"value":8,"done":true}, true, true, true, true, true, true, ["start", "start"]]);
    expect(execute(requests, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(requests, host.clone(), limits.clone(), cancel()).await), expected.clone());
    let collections = include_str!("fixtures/collection_yield_star_smoke.js");
    let collection_expected = json!([["a", 1], ["a", 1], ["c", 30], ["b", 20], "end", true,
        "a", "c", "b", "end", true, 5, 7, 8, "end", ["p", "p"], 9, ["q", "q"],
        ["a", "1"], "1", ["y", "4"], "4", ["z", "5"], "5", "6", ["z", "6"], "end", "end", true,
        "?x=3&y=4&z=5&z=6&w=7"]);
    expect(execute(collections, host.clone(), limits.clone(), cancel()).await, collection_expected.clone());
    expect(finished(start_durable(collections, host.clone(), limits.clone(), cancel()).await), collection_expected.clone());
    let receives = include_str!("fixtures/generator_receive_smoke.js");
    let receive_expected = json!([["ready", 7, true, "sent", true, true],
        [[false, 0], [false, "one"], [false, 1], [false, "two"], [false, "undefined"],
            [true, ["one", "two", true, "native promise"]], [true, "undefined"]], [3, true, 4, true]]);
    expect(execute(receives, host.clone(), limits.clone(), cancel()).await, receive_expected.clone());
    expect(finished(start_durable(receives, host.clone(), limits.clone(), cancel()).await), receive_expected.clone());
    let forwarding = include_str!("fixtures/generator_delegate_input_smoke.js");
    let forwarding_expected = json!([[0, 1, true, "after", true], [true, "after"],
        [3, true, "after", true], [4, 5, "after", 6, 7, 8, "after", true]]);
    expect(execute(forwarding, host.clone(), limits.clone(), cancel()).await, forwarding_expected.clone());
    expect(finished(start_durable(forwarding, host.clone(), limits.clone(), cancel()).await), forwarding_expected.clone());
    let binding = include_str!("fixtures/generator_delegate_binding_smoke.js");
    let binding_expected = json!([[1, "sync", true], [1, "async", true], [true, "mutable"], 3, [true, "mutable"], 2]);
    expect(execute(binding, host.clone(), limits.clone(), cancel()).await, binding_expected.clone());
    expect(finished(start_durable(binding, host.clone(), limits.clone(), cancel()).await), binding_expected.clone());
    let throws = include_str!("fixtures/generator_delegate_throw_smoke.js");
    let throws_expected = json!([[1, 2, 15, true], [1, 17, true], [3, "uncaught", true],
        [4, true, 5, true, 6, true, true]]);
    expect(execute(throws, host.clone(), limits.clone(), cancel()).await, throws_expected.clone());
    expect(finished(start_durable(throws, host.clone(), limits.clone(), cancel()).await), throws_expected.clone());
    let returns = include_str!("fixtures/generator_delegate_return_smoke.js");
    let returns_expected = json!([[1, true, true, true, true, true], [1, 7, true, true, true],
        [1, "no return", false, 2, true], [4, 8, true, 5]]);
    expect(execute(returns, host.clone(), limits.clone(), cancel()).await, returns_expected.clone());
    expect(finished(start_durable(returns, host.clone(), limits.clone(), cancel()).await), returns_expected.clone());
    let async_delegates = include_str!("fixtures/async_to_async_delegate_smoke.js");
    let async_expected = json!([1, 7, 10, true, true, true, ["operand", "operand", true]]);
    expect(execute(async_delegates, host.clone(), limits.clone(), cancel()).await, async_expected.clone());
    expect(finished(start_durable(async_delegates, host.clone(), limits.clone(), cancel()).await), async_expected.clone());
    let async_abrupt = include_str!("fixtures/async_delegate_abrupt_smoke.js");
    let abrupt_expected = json!([[1, 3, false, ["normal", ["normal", 5]], true], "normal", true, true,
        [6, true, false, ["normal", 9]], [13, true], "rejected", 2, ["cleanup", "done", 1, "cleanup", "done"]]);
    expect(execute(async_abrupt, host.clone(), limits.clone(), cancel()).await, abrupt_expected.clone());
    expect(finished(start_durable(async_abrupt, host.clone(), limits.clone(), cancel()).await), abrupt_expected.clone());
    if let Some(reference) = std::env::args_os().nth(1) {
        for (fixture, expected) in [("async_generator_request_smoke.js", expected), ("collection_yield_star_smoke.js", collection_expected),
            ("generator_receive_smoke.js", receive_expected), ("generator_delegate_input_smoke.js", forwarding_expected),
            ("generator_delegate_binding_smoke.js", binding_expected), ("generator_delegate_throw_smoke.js", throws_expected),
            ("generator_delegate_return_smoke.js", returns_expected), ("async_to_async_delegate_smoke.js", async_expected),
            ("async_delegate_abrupt_smoke.js", abrupt_expected)] {
            let output = std::process::Command::new(&reference)
                .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures").join(fixture))
                .output().expect("launch PsychoScript 0.1.3");
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            let stdout = String::from_utf8(output.stdout).unwrap();
            let data = stdout.lines().find_map(|line| line.strip_prefix("ok: "))
                .unwrap_or_else(|| panic!("PsychoScript did not return a value for {fixture}: {stdout}"));
            assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected, "{fixture}");
            println!("PsychoScript 0.1.3 matched {fixture}");
        }
    }
    receive_checkpoints(&host, &limits).await;

    let boundaries = r#"
        function* sync() { yield* [1, 2]; }
        async function* asyncItems() { yield* new Set([3, 4]); }
        const s = sync(), a = asyncItems(), out = [];
        out.push(s.next(100).value);
        out.push(s.next(100).value, s.next(undefined).done);
        const first = a.next(100), second = a.next(100), third = a.next();
        out.push((await first).value, (await second).value, (await third).done);
        async function* stop() { const x = yield 7; yield x; }
        const t = stop(), p = t.next(100), q = t.return(8), r = t.next(9);
        return [out, (await p).value, (await q).value, (await r).done];
    "#;
    let expected_boundaries = json!([[1, 2, true, 3, 4, true], 7, 8, true]);
    expect(execute(boundaries, host.clone(), limits.clone(), cancel()).await, expected_boundaries.clone());
    expect(finished(start_durable(boundaries, host.clone(), limits.clone(), cancel()).await), expected_boundaries);

    let rejected_delegates = r#"
        async function* child() { yield 1; }
        function* sync(source) { yield* source; }
        async function* relay(source) { yield* source; }
        const out = [];
        try { sync(child()).next(); } catch (error) { out.push(error.kind); }
        try { await relay({next: () => ({value: 1, done: false})}).next(); } catch (error) { out.push(error.kind); }
        return out;
    "#;
    expect(execute(rejected_delegates, host.clone(), limits.clone(), cancel()).await, json!(["type", "type"]));
    expect(finished(start_durable(rejected_delegates, host.clone(), limits.clone(), cancel()).await), json!(["type", "type"]));

    for (drive, expected) in [
        ("const first = await it.next(), done = it.return(10), next = it.next(); return [first.value, (await done).value, (await done).done, (await next).value, effects];", json!([1, 7, false, 11, 1])),
        ("const seen = []; for await (const item of it) { seen.push(item); break; } return [seen, (await it.next()).value, effects];", json!([[1], 101, 1])),
        ("const first = await it.next(); let reason; try { await it.throw('payload'); } catch (e) { reason = e.value; } return [first.value, reason, (await it.next()).done, effects];", json!([1, "payload", true, 1])),
    ] {
        let source = format!(r#"
            let effects = 0;
            async function* child() {{ try {{ yield 1; }} finally {{ yield (++effects, tools.demo.value({{n: 7}})); }} }}
            async function* relay(source) {{ const v = yield* source; return (v === undefined ? 100 : v) + 1; }}
            const it = relay(child());
            {drive}
        "#);
        // A throw also yields from finally first. The next pull observes the saved throw.
        let source = source.replace("try { await it.throw('payload'); }", "try { await it.throw('payload'); await it.next(); }");
        let pause = PauseHandle::default();
        let parked = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&source, parked.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &parked.catalog(), &limits).unwrap();
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, parked.clone(), limits.clone(), cancel()).await), expected);
        assert_eq!(parked.starts.load(Ordering::SeqCst), 1);
        assert_eq!(parked.attaches.load(Ordering::SeqCst), 1);
    }

    let protected = r#"
        const trace = [];
        function* sync() { yield 1; return 4; }
        async function* child() { try { yield 2; } finally { yield 3; } }
        async function* g(source) {
            try { const end = yield* source; trace.push(end === undefined ? 'child done' : end); return 5; }
            catch (e) { trace.push(e.value); return 6; }
            finally { try { yield* [7]; } finally { trace.push('outer'); } }
        }
        const s = g(sync());
        const a = [(await s.next()).value, (await s.next()).value, (await s.next()).value];
        const c = g(child());
        const b = [(await c.next()).value, (await c.return(8)).value, (await c.next()).value, (await c.next()).value];
        const r = g(child());
        const d = [(await r.next()).value, (await r.return(Promise.reject('rejected'))).value, (await r.next()).value];
        async function* boom() { yield 10; }
        const t = g(boom());
        const e = [(await t.next()).value, (await t.throw('forwarded')).value, (await t.next()).value];
        const loop = g([11]);
        for await (const value of loop) { trace.push(value); break; }
        return [a,b,d,e,(await loop.next()).done,trace];
    "#;
    let protected_expected = json!([[1,7,5],[2,3,7,5],[2,7,6],[10,7,6],true,
        [4,"outer",8,"outer","rejected","outer","forwarded","outer",11,"outer"]]);
    expect(execute(protected, host.clone(), limits.clone(), cancel()).await, protected_expected.clone());
    expect(finished(start_durable(protected, host.clone(), limits.clone(), cancel()).await), protected_expected);

    for (body, expected) in [
        ("const it = g(); const a = await it.next(), b = await it.next(), c = await it.next(), d = await it.next(); return [a.value,b.value,c.value,d.value,trace];", json!([1,7,8,9,["operand","tool","end"]])),
        ("const it = g(); const values = []; for await (const value of it) { values.push(value); break; } const c = await it.next(), d = await it.next(); return [values,c.value,d.done,trace];", json!([[1],8,true,["operand","tool","end"]])),
    ] {
        let source = format!(r#"
            const trace = [];
            async function* child() {{ yield (trace.push('tool'), tools.demo.value({{n:7}})); }}
            async function* g() {{
                try {{ yield* [1]; return 9; }}
                finally {{
                    try {{ yield* (trace.push('operand'), child()); yield 8; }}
                    finally {{ trace.push('end'); }}
                }}
            }}
            {body}
        "#);
        let pause = PauseHandle::default();
        let parked = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&source, parked.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &parked.catalog(), &limits).unwrap();
        let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
        forged["heap"]["generators"][0]["AsyncBusy"]["pending"] = Value::Null;
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &parked.catalog(), &limits).is_err());
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, parked.clone(), limits.clone(), cancel()).await), expected);
        assert_eq!(parked.starts.load(Ordering::SeqCst), 1);
        assert_eq!(parked.attaches.load(Ordering::SeqCst), 1);
    }

    let item_await = r#"
        const trace = [], gate = Promise.withResolvers();
        const items = [gate.promise, Promise.resolve(6)];
        const cursor = new Set([8,9]).values();
        async function* g() {
            try { return 10; }
            finally {
                try {
                    for await (const x of (trace.push('source'), await Promise.resolve(items))) {
                        if (x === 6) continue;
                        yield x;
                    }
                } finally { trace.push('inner'); }
                for await (let x of cursor) { yield x; break; }
                for await (const x of '🙂') yield x;
                for await (const x of new Uint8Array([7])) yield x;
            }
        }
        const it = g(), a = it.next(), b = it.next();
        suspend();
        items[0] = 99;
        gate.resolve(5);
        return [(await a).value, (await b).value, (await it.next()).value, (await it.next()).value,
            (await it.next()).value, cursor.next().value, trace];
    "#;
    let bytes = suspended(start_durable(item_await, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    *field_mut(&mut forged, "ItemAwait").expect("parked on the already-pulled array item") = json!(999999);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([5,8,"🙂",7,10,9,["source","inner"]]));

    let thenable_item = r#"
        let calls = 0;
        const cursor = [{then: resolve => { calls++; resolve(suspend()); }}, 8].values();
        async function* g() { for await (const item of cursor) yield item; }
        const it = g();
        return [(await it.next()).value, cursor.next().value, (await it.next()).done, calls];
    "#;
    let bytes = suspended(start_durable(thenable_item, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &json!(7), host.clone(), limits.clone(), cancel()).await),
        json!([7,8,true,1]));

    let thenable_completions = r#"
        let calls = 0, operands = 0;
        function record(value) {
            operands++;
            return {then: resolve => { calls++; PAUSE; resolve(value); }};
        }
        async function* g() { const sent = yield record(7); return record(sent); }
        const it = g();
        const first = await it.next(), last = await it.next(9);
        return [first.value, first.done, last.value, last.done, operands, calls];
    "#;
    let expected = json!([7,false,9,true,2,2]);
    expect(execute(&thenable_completions.replace("PAUSE", "void 0"), host.clone(), limits.clone(), cancel()).await, expected.clone());
    let bytes = suspended(start_durable(&thenable_completions.replace("PAUSE", "suspend()"), host.clone(), limits.clone(), cancel()).await);
    let bytes = suspended(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await), expected);

    let delegated_thenables = r#"
        let calls = 0;
        function record(value) { return {then: resolve => { calls++; PAUSE; resolve(value); }}; }
        const first = record(7), completion = record(8);
        function* child() { yield first; return completion; }
        async function* outer() {
            try { const result = yield* child(); yield result; }
            finally { calls += 10; }
        }
        const it = outer();
        const a = await it.next(), b = await it.next(), c = await it.return(record(9));
        return [a.value, b.value, c.value, c.done, calls];
    "#;
    let expected = json!([7,8,9,true,13]);
    expect(execute(&delegated_thenables.replace("PAUSE", "void 0"), host.clone(), limits.clone(), cancel()).await, expected.clone());
    let mut bytes = suspended(start_durable(&delegated_thenables.replace("PAUSE", "suspend()"), host.clone(), limits.clone(), cancel()).await);
    for _ in 0..2 {
        validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
        bytes = suspended(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    }
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await), expected);

    let live_collections = r#"
        const map = new Map([['first', 1], ['removed', 2]]);
        const set = new Set([4]);
        const params = new URLSearchParams('x=1');
        function* pairs() { for (const pair of map) yield pair; }
        async function* rest() {
            for await (const value of set) yield value;
            for (const pair of params) yield pair;
        }
        const pairsIter = pairs(), restIter = rest();
        const first = [pairsIter.next().value, (await restIter.next()).value];
        suspend();
        map.delete('removed'); map.set('added', 3);
        set.add(5); params.append('y', '2');
        return [first, Array.from(pairsIter), await Array.fromAsync(restIter)];
    "#;
    let bytes = suspended(start_durable(live_collections, host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([[ ["first",1],4 ], [["added",3]], [5,["x","1"],["y","2"]]]));

    let pattern_loops = r#"
        const rows = [[{n: 7}, 8, 9], [{}, 11]], key = 'n';
        let defaults = 0;
        function* sync() {
            for (const [{[key]: n = 10 + defaults++}, ...tail] of rows) yield [n, tail];
        }
        async function* asyncRows() {
            for await (let [{[key]: n = 20 + defaults++}, ...tail] of rows) yield [n, tail];
        }
        const a = sync(), b = asyncRows();
        const first = [a.next().value, (await b.next()).value];
        suspend();
        return [first, Array.from(a), await Array.fromAsync(b), defaults];
    "#;
    let bytes = suspended(start_durable(pattern_loops, host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([[[7, [8, 9]], [7, [8, 9]]], [[10, [11]]], [[21, [11]]], 2]));

    let own_keys = r#"
        const row = {a: 1, b: 2};
        function* sync() { for (const key in row) yield key; }
        async function* asyncKeys() { for (let key in await Promise.resolve(row)) yield key; }
        const a = sync(), b = asyncKeys();
        const first = [a.next().value, (await b.next()).value];
        suspend();
        delete row.b;
        row.c = 3;
        return [first, Array.from(a), await Array.fromAsync(b)];
    "#;
    let bytes = suspended(start_durable(own_keys, host.clone(), limits.clone(), cancel()).await);
    let mut invalid_keys: Value = serde_json::from_slice(&bytes).unwrap();
    let cursor = &invalid_keys["heap"]["generators"][0]["Ready"]["item_loops"][0][1]["Array"];
    let keys = cursor["id"].as_u64().unwrap() as usize;
    invalid_keys["heap"]["arrays"][keys][1] = json!("Undefined");
    assert!(validate_checkpoint(&serde_json::to_vec(&invalid_keys).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([["a", "a"], ["b"], ["b"]]));

    let rejected_items = r#"
        async function* unsupported() { yield 9; }
        async function* g() {
            try {
                try { for await (const item of [Promise.reject('item')]) yield item; }
                finally { yield 'cleanup'; }
            } catch (e) { yield e.value; }
            try { for (const item of unsupported()) yield item; }
            catch (e) { yield e.kind; }
            try { for await (const item of Promise.resolve([1])) yield item; }
            catch (e) { yield e.kind; }
        }
        const it = g();
        return [(await it.next()).value, (await it.next()).value, (await it.next()).value,
            (await it.next()).value, (await it.next()).done];
    "#;
    let expected = json!(["cleanup", "item", "type", "type", true]);
    expect(execute(rejected_items, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(rejected_items, host.clone(), limits.clone(), cancel()).await), expected);

    let sync_items = r#"
        function* child(value) { try { yield value; yield 'wrong'; } finally { yield 'cleanup'; } }
        function* syncOuter(source) { for (const value of source) { yield value; break; } return 8; }
        async function* plain(source, raw) { for (const value of source) { yield value === raw; break; } }
        async function* awaiting(source) {
            try { return 9; } finally { for await (const value of source) { yield value; break; } }
        }
        const gate = Promise.withResolvers(), leaf = child(gate.promise), it = awaiting(leaf);
        const first = it.next(), second = it.next();
        suspend();
        gate.resolve(7);
        const sLeaf = child(2), s = syncOuter(sLeaf);
        const raw = Promise.resolve(3), pLeaf = child(raw), p = plain(pLeaf, raw);
        function* cyclic() { try { for (const value of self) yield value; } catch (e) { yield e.kind; } }
        const self = cyclic();
        return [(await first).value, (await second).value, leaf.next().done,
            s.next().value, s.next().value, sLeaf.next().done, (await p.next()).value,
            (await p.next()).done, pLeaf.next().done, self.next().value];
    "#;
    let bytes = suspended(start_durable(sync_items, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let mut snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(field_mut(&mut snapshot, "ItemAwait").is_some());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([7,9,true,2,8,true,true,true,true,"type"]));

    let generator_items = r#"
        const trace = [];
        async function* child() {
            try { yield 1; yield 2; }
            finally { trace.push('close'); yield tools.demo.value({n: 7}); trace.push('resumed'); }
        }
        async function* parent(source) {
            try { for await (const item of source) { yield item; break; } }
            finally { trace.push('outer'); }
            return 8;
        }
        const leaf = child(), it = parent(leaf), a = it.next(), b = it.next(), c = it.next();
        return [(await a).value, (await b).value, (await c).done, (await leaf.next()).done, trace];
    "#;
    let pause = PauseHandle::default();
    let parked = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
    let bytes = suspended(start_durable_with_pause(generator_items, parked.clone(), limits.clone(), cancel(), &pause).await);
    validate_checkpoint(&bytes, &parked.catalog(), &limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    *field_mut(&mut forged, "GeneratorItemClose").expect("saved child close") = json!(999999);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &parked.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, parked.clone(), limits.clone(), cancel()).await),
        json!([1,8,true,true,["close","outer","resumed"]]));
    assert_eq!(parked.starts.load(Ordering::SeqCst), 1);
    assert_eq!(parked.attaches.load(Ordering::SeqCst), 1);

    let generator_abrupt = r#"
        const trace = [];
        async function* child() { try { yield 1; yield 2; } finally { trace.push('close'); } }
        async function* outer(source) {
            try { for await (const item of source) yield item; }
            catch (e) { yield e.value; }
            finally { trace.push('outer'); }
        }
        const a = outer(child()), b = outer(child()), c = outer(child());
        const first = await a.next(), done = await a.return(9);
        await b.next(); const thrown = await b.throw('boom'); await b.next();
        const all = []; for await (const item of c) all.push(item);
        return [first.value, done.value, done.done, thrown.value, all, trace];
    "#;
    let expected = json!([1,9,true,"boom",[1,2],["close","outer","close","outer","close","outer"]]);
    expect(execute(generator_abrupt, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(generator_abrupt, host.clone(), limits.clone(), cancel()).await), expected);

    let async_pending = r#"
        let operands = 0, effects = 0;
        async function* child() {
            const sent = yield 1;
            yield (++effects, tools.demo.value({n: sent}));
            return 8;
        }
        async function* outer(source) { const end = yield* (++operands, source); return end + 1; }
        const it = outer(child()), a = it.next(), b = it.next(7), c = it.next();
        return [(await a).value, (await b).value, (await c).value, (await c).done, operands, effects];
    "#;
    let pause = PauseHandle::default();
    let parked = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
    let bytes = suspended(start_durable_with_pause(async_pending, parked.clone(), limits.clone(), cancel(), &pause).await);
    validate_checkpoint(&bytes, &parked.catalog(), &limits).unwrap();
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    let mut forged = snapshot.clone();
    *field_mut(&mut forged, "AsyncDelegate").expect("outer waiting on child") = json!(0);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &parked.catalog(), &limits).is_err());
    let mut forged = snapshot;
    *field_mut(&mut forged, "delegate_owner").expect("child queue owner") = json!(999);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &parked.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, parked.clone(), limits.clone(), cancel()).await),
        json!([1, 7, 9, true, 1, 1]));
    assert_eq!(parked.starts.load(Ordering::SeqCst), 1);
    assert_eq!(parked.attaches.load(Ordering::SeqCst), 1);

    let loop_child = r#"
        async function* leaf() { yield suspend(); yield 2; }
        async function* outer() { yield* leaf(); }
        const seen = [];
        for await (const item of outer()) seen.push(item);
        return seen;
    "#;
    let bytes = suspended(start_durable(loop_child, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &json!(1), host.clone(), limits.clone(), cancel()).await), json!([1, 2]));

    for source in [
        "function* g() { const [x] = yield [1]; }",
        "function* g() { const x = yield 1, y = 2; }",
        "function* g() { const x = 1 + (yield 2); }",
        "function* g() { const x = yield tools.demo.value({n: 7}); }",
        "function* g() { const [x] = yield* [1]; }",
        "async function* g() { let x = yield* [1], y = 2; }",
        "function* g() { const x = yield* suspend(); }",
        "function* g() { try { let x = yield* [1]; } finally {} }",
        "async function* g() { for (let x = yield* [1]; ;) {} }",
        "async function* g() { for (let x = yield 1; ;) {} }",
    ] {
        for result in [execute(source, host.clone(), limits.clone(), cancel()).await,
            finished(start_durable(source, host.clone(), limits.clone(), cancel()).await)] {
            assert_eq!(result.error.unwrap().kind, "unsupported", "{source}");
            assert!(result.tool_calls.is_empty());
        }
    }
    let raw = r#"
        function* receive() { const incoming = yield 1; return incoming; }
        const g = receive(); g.next();
        return await tools.demo.value({n: g.next(g).value});
    "#;
    for result in [execute(raw, host.clone(), limits.clone(), cancel()).await,
        finished(start_durable(raw, host.clone(), limits.clone(), cancel()).await)] {
        assert!(!result.ok, "generator handle crossed the tool JSON boundary");
        assert!(result.tool_calls.is_empty());
    }

    let live = r#"
        function* sync(source) { yield* source; }
        async function* relay(source) { yield* source; }
        const url = new URL('https://example.test/?a=1&b=2'), params = url.searchParams;
        const cursor = params.values(), g = sync(cursor), a = relay(params);
        const first = [g.next().value, (await a.next()).value];
        suspend();
        const alias = url.searchParams;
        alias.delete('a'); alias.delete('b');
        alias.append('x', '3'); alias.append('y', '4'); alias.append('z', '5');
        return [first, cursor.next().value, g.next().value, g.next().done, (await a.next()).value];
    "#;
    let bytes = suspended(start_durable(live, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    let slots = snapshot["heap"]["generators"].as_array().unwrap();
    assert_eq!(slots.len(), 2);
    for index in 0..slots.len() {
        let mut bad = snapshot.clone();
        let delegate = &mut bad["heap"]["generators"][index]["Ready"]["delegate"]["CollectionIterator"];
        assert!(delegate["id"].is_number());
        delegate["id"] = json!(99999);
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    }
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([["1", ["a", "1"]], "4", "5", true, ["y", "4"]]));

    let ownership = r#"
        function* leaf() { yield 1; yield 2; }
        function* relay(child) { yield* child; yield 3; }
        async function* g(source) { yield* source; yield 4; }
        const values = [], leaf1 = leaf(), chain = relay(leaf1), it = g(chain);
        values.push((await it.next()).value);
        const {promise, resolve} = Promise.withResolvers();
        const closing = it.return(promise), queued = it.next();
        try { for await (const n of it) values.push('wrong'); }
        catch (e) { values.push(e.kind); }
        resolve(5);
        values.push((await closing).value, (await queued).done, chain.next().done, leaf1.next().done);
        const leaf2 = leaf(), other = g(leaf2);
        await other.next();
        try { await other.throw('abrupt'); } catch (e) { values.push(e.value); }
        values.push(leaf2.next().done, (await other.next()).done);
        const blocked = Promise.withResolvers(), entered = Promise.withResolvers();
        async function* looping() { entered.resolve(); yield* [blocked.promise, 9]; yield 4; }
        const loop = looping();
        async function attempt() {
            await entered.promise;
            try { await loop.return(11); } catch (e) { values.push(e.kind); }
            try { await loop.throw('wrong'); } catch (e) { values.push(e.kind); }
            blocked.resolve(8);
        }
        const run = attempt();
        for await (const n of loop) values.push(n);
        await run;
        return values;
    "#;
    let expected = json!([1, "type", 5, true, true, true, "abrupt", true, true, "type", "type", 8, 9, 4]);
    expect(execute(ownership, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(ownership, host.clone(), limits.clone(), cancel()).await), expected);

    for (n, expected) in [(7, json!([1, 2, 7, true, true, null, 1])), (-1, json!([1, 2, "tool", false, true, 3, 1]))] {
        let source = format!(r#"
            let operands = 0;
            function* child() {{ yield 1; yield 2; yield 3; }}
            async function* relay(source) {{
                try {{ const value = yield* (operands++, source); yield ['wrong', value]; }}
                catch (error) {{ yield error.kind; }}
            }}
            const leaf = child(), it = relay(leaf);
            const first = await it.next(), closing = it.return(tools.demo.value({{n: {n}}})), queued = it.next();
            const aliased = leaf.next();
            const result = await closing;
            const later = leaf.next();
            return [first.value, aliased.value, result.value, result.done, (await queued).done,
                later.done ? null : later.value, operands];
        "#);
        let pause = PauseHandle::default();
        let parked = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&source, parked.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &parked.catalog(), &limits).unwrap();
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"AwaitInjectedReturn\""));
        let mut forged = saved;
        let ready = field_mut(&mut forged["heap"]["generators"][1], "Ready").expect("outer parked before return");
        assert!(ready["delegate"].get("SyncGenerator").is_some());
        // Turn it into an unstarted cursor: a pending injected return cannot own it.
        ready["delegate"] = Value::Null;
        ready["active_env"] = Value::Null;
        ready["next"] = json!(0);
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &parked.catalog(), &limits).is_err());
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, parked.clone(), limits.clone(), cancel()).await), expected);
        assert_eq!(parked.starts.load(Ordering::SeqCst), 1);
        assert_eq!(parked.attaches.load(Ordering::SeqCst), 1);
    }

    let catch_delegate = r#"
        function* child() { try { yield 1; } catch (e) { throw e.value + ':child'; } }
        async function* relay(source) {
            try { const result = yield* source; yield result; }
            catch (e) { yield (suspend(), e.value + ':outer'); }
        }
        const it = relay(child()), a = it.next(), b = it.throw('failure'), c = it.next();
        return [(await a).value, (await b).value, (await c).done];
    "#;
    let bytes = suspended(start_durable(catch_delegate, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([1, "failure:child:outer", true]));

    // Explicit pause under next preserves later, not-yet-started requests.
    let queued = r#"
        async function* g() { yield suspend(); yield 'wrong'; }
        const it = g(), a = it.next(), b = it.return(6), c = it.throw('reason'), d = it.next();
        let reason;
        try { await c; } catch (e) { reason = e.value; }
        return [(await a).value, (await b).value, reason, (await d).done];
    "#;
    let bytes = suspended(start_durable(queued, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    let jobs = saved["heap"]["promises"].as_array().unwrap();
    assert!(jobs.iter().any(|job| job["Native"]["GeneratorPull"]["request"].get("Return").is_some()));
    assert!(jobs.iter().any(|job| job["Native"]["GeneratorPull"]["request"].get("Throw").is_some()));
    expect(finished(resume_durable_with_value(&bytes, &json!(3), host.clone(), limits.clone(), cancel()).await), json!([3, 6, "reason", true]));

    // An awaiting delegated return owns the FIFO while the delegate stays
    // parked. A rejection must leave the delegate available to its caller.
    for n in [7, -1] {
        let source = format!(r#"
            function* child() {{ yield 1; yield 2; }}
            async function* g(source) {{ yield* source; yield 'wrong'; }}
            const inner = child(), it = g(inner);
            await it.next();
            const a = it.return(tools.demo.value({{n: {n}}})), b = it.next();
            let value;
            try {{ value = (await a).value; }} catch (e) {{ value = e.kind; }}
            return [value, (await b).done, inner.next().done];
        "#);
        let pause = PauseHandle::default();
        let parked_host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&source, parked_host.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &parked_host.catalog(), &limits).unwrap();
        let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        let index = snapshot["heap"]["promises"].as_array().unwrap().iter().position(|promise| {
            promise["Native"]["GeneratorPull"]["request"].get("AwaitInjectedReturn").is_some()
        }).expect("return did not park on the original host promise");
        assert_eq!(snapshot["heap"]["promises"][index + 1]["Native"]["GeneratorPull"]["previous"], json!(index));
        let mut bad = snapshot.clone();
        bad["heap"]["promises"][index]["Native"]["GeneratorPull"]["request"]["AwaitInjectedReturn"] = json!(index);
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &parked_host.catalog(), &limits).is_err());
        let mut bad = snapshot;
        let format = bad["format"].as_str().unwrap().replace("/14", "/12");
        bad["format"] = json!(format);
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &parked_host.catalog(), &limits).is_err());
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, parked_host.clone(), limits.clone(), cancel()).await),
            json!([if n > 0 { json!(n) } else { json!("tool") }, true, n > 0]));
        assert_eq!(parked_host.starts.load(Ordering::SeqCst), 1);
        assert_eq!(parked_host.attaches.load(Ordering::SeqCst), 1);
    }

    let fatal = r#"
        function exhaust() { while (true) {} }
        async function* g() { yield exhaust(); }
        const it = g(), a = it.next(), b = it.return(3), c = it.throw('wrong');
        try { await c; } catch (e) { return 'caught'; }
        return [await a, await b];
    "#;
    let tight = Limits { max_steps: 2_000, ..limits.clone() };
    for result in [execute(fatal, host.clone(), tight.clone(), cancel()).await,
        finished(start_durable(fatal, host.clone(), tight, cancel()).await)] {
        assert!(!result.ok, "fatal generator fault was caught: {result:?}");
        assert_eq!(result.error.unwrap().kind, "limit");
    }
    let parity = r#"
        const rows = [Promise.resolve(1), 2], trace = [];
        function* leaf(p, end) { yield p; yield 9; return end; }
        function* relay(inner) { yield* inner; yield 10; }
        async function* items(source) { yield* []; yield* (trace.push('operand'), source); yield 3; }
        const g = items(rows);
        const a = (await g.next()).value;
        rows[1] = Promise.resolve(20); rows.push(30);
        const b = g.next(), c = g.next(), d = g.next(), e = g.next();
        const values = [a, (await b).value, (await c).value, (await d).value, (await e).done];
        const shorter = items(rows);
        await shorter.next(); rows.pop(); rows.pop(); rows.pop();
        values.push((await shorter.next()).value);
        const child = leaf(Promise.resolve(4), 5), chain = relay(child);
        for await (const n of items(chain)) { values.push(n); break; }
        values.push(child.next().done, chain.next().done);
        const bad = leaf(Promise.reject('item'), 0), badChain = relay(bad);
        try { await items(badChain).next(); } catch (e) { values.push(e.value); }
        values.push(bad.next().done, badChain.next().done);
        function* ending(end) { return end; }
        try { for await (const n of items(ending(Promise.reject('end')))) values.push(n); }
        catch (e) { values.push(e.value); }
        const asyncChild = items([99]);
        values.push((await items(asyncChild).next()).value);
        values.push((await asyncChild.next()).value);
        const {promise, resolve} = Promise.withResolvers();
        async function* blocked() { yield* [promise, 6]; }
        const pending = blocked(), first = pending.next(), second = pending.next();
        try { for await (const n of pending) values.push('wrong'); }
        catch (e) { values.push(e.kind); }
        resolve(5);
        values.push((await first).value, (await second).value);
        return [values, trace];
    "#;
    let expected = json!([[1, 20, 30, 3, true, 3, 4, true, true, "item", true, true, "end", 99, 3, "type", 5, 6],
        ["operand", "operand", "operand", "operand", "operand", "operand", "operand"]]);
    expect(execute(parity, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(parity, host.clone(), limits.clone(), cancel()).await), expected);

    let operand = r#"
        const trace = [];
        async function* g() { yield* (trace.push('operand'), suspend()); yield 3; }
        const producer = g(), a = producer.next(), b = producer.next(), c = producer.next();
        return [trace, (await a).value, (await b).value, (await c).value];
    "#;
    let bytes = suspended(start_durable(operand, host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&bytes, &json!([1, 2]), host.clone(), limits.clone(), cancel()).await),
        json!([["operand"], 1, 2, 3]));

    // Park before the operand returns, then after the completion was bound,
    // while the original linear cursor still points at the delegated yield.
    let binding_operand = r#"
        let operands = 0;
        async function* g(source) {
            const result = yield* (operands++, suspend(), source);
            yield [result === undefined, suspend()];
        }
        const it = g([1]);
        const first = await it.next(99), next = await it.next(88);
        return [first.value, next.value, (await it.next()).done, operands];
    "#;
    let bytes = suspended(start_durable(binding_operand, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let bytes = suspended(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &json!(2), host.clone(), limits.clone(), cancel()).await),
        json!([1, [true, 2], true, 1]));

    // Each tool parks the interpreter after the delegate has already stepped.
    // Cover loop owners (root and branch), queued owners, and termination waits.
    for (source, expected) in [
        (r#"
            const rows = [], trace = [];
            async function* g() { yield* (trace.push('operand'), rows.push(tools.demo.value({n: 7}), 2), rows); }
            for await (const n of g()) { trace.push(n); rows[1] = 20; }
            return trace;
        "#, json!(["operand", 7, 20])),
        (r#"
            const trace = [];
            let steps = 0;
            function* child(p) { yield (steps++, p); yield 2; }
            async function* g() { yield* (trace.push('operand'), child(tools.demo.value({n: 7}))); yield 3; }
            const it = g(), a = it.next(), b = it.next(), c = it.next();
            return [trace, (await a).value, (await b).value, (await c).value, steps];
        "#, json!([["operand"], 7, 2, 3, 1])),
        (r#"
            let operands = 0, steps = 0;
            function* child(p) {
                const sent = yield 1;
                const later = yield (steps++, sent === p ? sent : -1);
                yield later;
            }
            async function* g(inner) { { yield* (operands++, inner); } yield 3; }
            const p = tools.demo.value({n: 7}), it = g(child(p));
            const a = it.next(99), b = it.next(p), c = it.next(8), d = it.next(88);
            return [(await a).value, (await b).value, (await c).value, (await d).value, operands, steps];
        "#, json!([1, 7, 8, 3, 1, 1])),
        (r#"
            const trace = [];
            let endings = 0;
            function* child(end) { yield 1; return (endings++, end); }
            async function* g(inner) { yield* inner; yield 2; }
            async function consume() {
                for await (const n of g(child(tools.demo.value({n: 7})))) trace.push(n);
                return [trace, endings];
            }
            return await consume();
        "#, json!([[1, 2], 1])),
        (r#"
            let steps = 0, endings = 0;
            function* child(end) { const sent = yield 1; return (steps += sent, endings++, end); }
            async function* relay(inner) { { const result = yield* inner; yield result + 1; } }
            const it = relay(child(tools.demo.value({n: 7})));
            const a = it.next(), b = it.next(5), c = it.next(99);
            return [(await a).value, (await b).value, (await c).done, steps, endings];
        "#, json!([1, 8, true, 5, 1])),
        (r#"
            let handled = 0, operands = 0;
            function* child(waiting) {
                try { yield 1; } catch (e) { ++handled; const sent = yield waiting; return sent; }
            }
            async function* relay(inner) { { const result = yield* (operands++, inner); yield result; } }
            const it = relay(child(tools.demo.value({n: 7}))), a = it.next(), b = it.throw('once'), c = it.next(9), d = it.next();
            return [(await a).value, (await b).value, (await c).value, (await d).done, handled, operands];
        "#, json!([1, 7, 9, true, 1, 1])),
        (r#"
            let handled = 0;
            function* child(waiting) { try { yield 1; } catch { ++handled; return waiting; } }
            async function* relay(inner) { const result = yield* inner; yield result + 1; }
            const it = relay(child(tools.demo.value({n: 7}))), a = it.next(), b = it.throw('once'), c = it.next();
            return [(await a).value, (await b).value, (await c).done, handled];
        "#, json!([1, 8, true, 1])),
        (r#"
            let after = false;
            function* child(end) { yield 1; return end; }
            async function* relay(inner) { const result = yield* inner; after = true; yield result; }
            const it = relay(child(tools.demo.value({n: -1})));
            const a = it.next(), b = it.next(), c = it.next();
            let kind;
            try { await b; } catch (error) { kind = error.kind; }
            return [(await a).value, kind, (await c).done, after];
        "#, json!([1, "tool", true, false])),
        (r#"
            function* child(p) { yield p; yield 9; }
            let inner;
            async function* g() { yield* (inner = child(tools.demo.value({n: -1}))); yield 2; }
            const it = g(), a = it.next(), b = it.next();
            let kind;
            try { await a; } catch (e) { kind = e.kind; }
            return [kind, (await b).done, inner.next().done];
        "#, json!(["tool", true, true])),
    ] {
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(source, host.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
        let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"Delegated\""), "did not park on a stepped value");
        if let Some(last) = snapshot["frames"].as_array().and_then(|frames| frames.last()) {
            if last.get("AsyncGeneratorPull").is_some() {
                for (key, value) in [("index", json!(99)), ("generator", json!(99)),
                    ("phase", json!({"Delegated": {"promise": 0, "delegate": {"Array": {"id": 0, "next_index": 2}}, "done": false}}))] {
                    let mut bad = snapshot.clone();
                    bad["frames"].as_array_mut().unwrap().last_mut().unwrap()["AsyncGeneratorPull"][key] = value;
                    assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
                }
                let mut bad = snapshot.clone();
                bad["frames"].as_array_mut().unwrap().pop();
                assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
            }
        }
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await), expected);
        assert_eq!(host.starts.load(Ordering::SeqCst), 1);
        assert_eq!(host.attaches.load(Ordering::SeqCst), 1);
    }

    let pending_cursor = r#"
        const {promise} = Promise.withResolvers();
        const cursor = [promise, 7].values();
        async function* relay() {
            try { yield* cursor; } catch (error) { yield error.kind; }
        }
        const iter = relay();
        return [(await iter.next()).value, cursor.next().value, (await iter.next()).done];
    "#;
    expect(finished(start_durable(pending_cursor, host.clone(), limits.clone(), cancel()).await),
        json!(["unsupported", 7, true]));

    // Park after a collection is exhausted and the next delegate is waiting.
    // Cover both owners and reject a forged phase even with an in-bounds cursor.
    for pull in [
        "return [(await g.next()).value, (await g.next()).value, (await g.next()).value, cursor.next().done];",
        "const out = []; for await (const value of g) out.push(value); out.push(cursor.next().done); return out;",
    ] {
        let source = format!(r#"
            async function* relay(source) {{ yield* source; yield* [tools.demo.value({{n: 7}})]; yield* ['tail']; }}
            const cursor = new Set([1]).values(), g = relay(cursor);
            {pull}
        "#);
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&source, host.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
        let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        let prior = &snapshot["heap"]["generators"][0]["AsyncBusy"]["delegate"]["CollectionIterator"]["id"];
        assert_eq!(*prior, json!(0));
        for id in [0, 99999] {
            let mut bad = snapshot.clone();
            let delegated = field_mut(&mut bad, "Delegated").expect("parked on the array promise");
            assert!(delegated["delegate"].get("Array").is_some());
            delegated["delegate"] = json!({"CollectionIterator": {"id": id}});
            let bad = serde_json::to_vec(&bad).unwrap();
            assert!(validate_checkpoint(&bad, &host.catalog(), &limits).is_err());
            let result = finished(resume_durable_with_value(&bad, &Value::Null, host.clone(), limits.clone(), cancel()).await);
            assert_eq!(result.error.unwrap().kind, "checkpoint");
        }
        let mut bad = snapshot;
        bad["heap"]["generators"][0]["AsyncBusy"]["delegate"]["CollectionIterator"]["id"] = json!(99999);
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
        assert_eq!(host.attaches.load(Ordering::SeqCst), 0);
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await), json!([1, 7, "tail", true]));
        assert_eq!(host.starts.load(Ordering::SeqCst), 1);
        assert_eq!(host.attaches.load(Ordering::SeqCst), 1);
    }
    println!("Async generator request and yield* smoke passed");
}