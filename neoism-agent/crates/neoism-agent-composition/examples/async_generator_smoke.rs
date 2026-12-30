//! Exercise native async producer pulls and durable restoration without external tools.
use futures::future::{pending, BoxFuture};
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, start_durable_with_pause, validate_checkpoint,
    DurableHostCall, DurableOutcome, ExecutionResult, Limits, PauseHandle, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

#[derive(Default)]
struct Host {
    calls: AtomicUsize,
    starts: AtomicUsize,
    attaches: AtomicUsize,
    pause: Option<PauseHandle>,
}

impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            path: "demo.value".into(),
            description: "Local smoke fixture".into(),
            signature: "tools.demo.value({n})".into(),
        }]
    }

    fn call(&self, _: String, input: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(input["n"].clone()) })
    }

    fn start_durable_call(&self, _: &str, input: &Value, _: Arc<AtomicBool>) -> Option<BoxFuture<'static, Result<DurableHostCall, String>>> {
        let pause = self.pause.clone()?;
        self.starts.fetch_add(1, Ordering::SeqCst);
        let handle = input["n"].as_i64().unwrap().to_string();
        Some(Box::pin(async move {
            Ok(DurableHostCall {
                handle,
                result: Box::pin(async move {
                    pause.request();
                    pending().await
                }),
            })
        }))
    }

    fn reattach_durable_call(&self, path: &str, handle: &str) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!(path, "demo.value");
        self.attaches.fetch_add(1, Ordering::SeqCst);
        let value = json!(handle.parse::<i64>().unwrap());
        Box::pin(async { Ok(value) })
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

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let limits = Limits::default();
    let parity = r#"
        let turns = 0;
        async function* producer(n) {
            turns++;
            const a = await tools.demo.value({n}), b = a + 1;
            yield Promise.resolve(b);
            turns++;
            yield await tools.demo.value({n: b + 1});
            turns++;
            return tools.demo.value({n: 99});
        }
        async function* rejecting() { yield 1; return Promise.reject('return rejected'); }
        async function* rejectedYield() { yield Promise.reject('yield rejected'); }
        const g = producer(10), out = [];
        const alias = g;
        async function borrowRunning() {
            try { for await (const n of busy) out.push(n); }
            catch (e) { return e.kind; }
        }
        async function* reentrant() { yield await borrowRunning(); yield 'still open'; }
        const busy = reentrant();
        const lazy = turns === 0;
        try { for (const n of g) out.push(n); } catch (e) { out.push(e.kind); }
        outer: for await (const n of g) {
            out.push(n);
            if (n === 11) continue outer;
            break;
        }
        for await (const n of alias) out.push(n);
        try { for await (const n of rejecting()) out.push(n); } catch (e) { out.push(e); }
        try { for await (const n of rejectedYield()) out.push(n); } catch (e) { out.push(e); }
        for await (const n of busy) out.push(n);
        return [lazy, turns, out];
    "#;
    let expected = json!([true, 2, ["type", 11, 12, 1, "return rejected", "yield rejected", "type", "still open"]]);
    let host = Arc::new(Host::default());
    expect(execute(parity, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(parity, host.clone(), limits.clone(), cancel()).await), expected);
    assert_eq!(host.calls.load(Ordering::SeqCst), 4);

    for rejected_source in [
        "function* g() { yield Promise.resolve(1); } return g();",
        "async function* g() { const v = yield* [1]; } for await (const n of g()) {}",
        "async function* g() { while (true) { try { yield 1; } finally {} } } for await (const n of g()) {}",
        "async function* g() { for (const i of [0, 1]) yield i; } for await (const n of g()) {}",
    ] {
        assert!(!execute(rejected_source, host.clone(), limits.clone(), cancel()).await.ok);
        assert!(!finished(start_durable(rejected_source, host.clone(), limits.clone(), cancel()).await).ok);
    }

    // The same bounded producer works with both native consumers. Exercise an
    // in-flight tool await and, separately, a parked cursor after the tool's
    // result was already yielded. Neither kind of restore may replay the turn.
    let producer = r#"
        const trace = [];
        async function* producer() {
            let i = 0;
            while (i < 3) {
                const index = i++;
                if (index === 1) {
                    trace.push('before tool');
                    const n = await tools.demo.value({n: 20});
                    yield n + index;
                    trace.push('after tool yield');
                } else {
                    const index = i * 10;
                    yield index;
                }
            }
            return 99;
        }
        const g = producer(), out = [];
    "#;
    let loop_consumer = "for await (const n of g) out.push(n); return [out, trace];";
    let next_consumer = "out.push((await g.next()).value, (await g.next()).value, (await g.next()).value); const last = await g.next(); return [out, trace, last.done, last.value];";
    for (consumer, expected) in [
        (loop_consumer, json!([[10, 21, 30], ["before tool", "after tool yield"]])),
        (next_consumer, json!([[10, 21, 30], ["before tool", "after tool yield"], true, 99])),
    ] {
        let source = format!("{producer}{consumer}");
        let host = Arc::new(Host::default());
        expect(execute(&source, host.clone(), limits.clone(), cancel()).await, expected.clone());
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);

        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&source, host.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await), expected);
        assert_eq!(host.starts.load(Ordering::SeqCst), 1);
        assert_eq!(host.attaches.load(Ordering::SeqCst), 1);
        assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    }
    let source = format!("{producer} out.push((await g.next()).value, (await g.next()).value); suspend(); {loop_consumer}");
    let host = Arc::new(Host::default());
    let bytes = suspended(start_durable(&source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let mut corrupt: Value = serde_json::from_slice(&bytes).unwrap();
    corrupt["heap"]["generators"][0]["Ready"]["active_env"] = json!(usize::MAX);
    assert!(validate_checkpoint(&serde_json::to_vec(&corrupt).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        json!([[10, 21, 30], ["before tool", "after tool yield"]]));
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);

    let conditional = r#"
        async function* producer() {
            if (Promise.resolve(false)) yield 'not implicitly awaited';
            if (await tools.demo.value({n: 1})) {
                yield* [Promise.resolve(2), 3];
            } else yield 0;
        }
        const out = [];
        for await (const n of producer()) out.push(n);
        return out;
    "#;
    let expected = json!(["not implicitly awaited", 2, 3]);
    let host = Arc::new(Host::default());
    expect(execute(conditional, host, limits.clone(), cancel()).await, expected.clone());
    let pause = PauseHandle::default();
    let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
    let bytes = suspended(start_durable_with_pause(conditional, host.clone(), limits.clone(), cancel(), &pause).await);
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await), expected);
    assert_eq!(host.starts.load(Ordering::SeqCst), 1);
    assert_eq!(host.attaches.load(Ordering::SeqCst), 1);

    let post_test = r#"
        let visits = 0;
        async function* g() {
            do {
                const item = ++visits;
                if (item === 1) { continue; }
                yield item;
                { break; }
            } while (visits < 2 && CHECK);
        }
        const items = [];
        for await (const item of g()) items.push(item);
        return [items, visits];
    "#;
    let host = Arc::new(Host::default());
    expect(execute(&post_test.replace("CHECK", "true"), host.clone(), limits.clone(), cancel()).await, json!([[2], 2]));
    let DurableOutcome::Suspended(bytes) = start_durable(&post_test.replace("CHECK", "suspend()"),
        host.clone(), limits.clone(), cancel()).await else { panic!("expected a post-test loop checkpoint"); };
    expect(finished(resume_durable_with_value(&bytes, &json!(true), host, limits.clone(), cancel()).await), json!([[2], 2]));

    let classic_for = r#"
        const readers = [];
        let updates = 0;
        async function* g() {
            for (let i = 0; i < 3; i += (++updates, CHECK)) {
                readers.push(() => i);
                if (i === 0) continue;
                yield i;
                if (i === 2) break;
            }
        }
        const items = [];
        for await (const item of g()) items.push(item);
        return [items, readers.map(read => read()), updates];
    "#;
    let host = Arc::new(Host::default());
    let expected = json!([[1, 2], [0, 1, 2], 2]);
    expect(execute(&classic_for.replace("CHECK", "1"), host.clone(), limits.clone(), cancel()).await, expected.clone());
    let DurableOutcome::Suspended(bytes) = start_durable(&classic_for.replace("CHECK", "updates === 1 ? suspend() : 1"),
        host.clone(), limits.clone(), cancel()).await else { panic!("expected an update checkpoint"); };
    expect(finished(resume_durable_with_value(&bytes, &json!(1), host, limits.clone(), cancel()).await), expected);

    let header = r#"
        const trace = [];
        async function* g() {
            for (let i = (trace.push('init'), suspend());
                 i < 2 && (trace.push(i), i !== 0 || suspend()); i++) {
                yield i;
            }
        }
        const items = [];
        for await (const item of g()) items.push(item);
        return [items, trace];
    "#;
    let host = Arc::new(Host::default());
    let init = suspended(start_durable(header, host.clone(), limits.clone(), cancel()).await);
    let test = suspended(resume_durable_with_value(&init, &json!(0), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&test, &json!(true), host, limits.clone(), cancel()).await),
        json!([[0, 1], ["init", 0, 1]]));

    let forever = "async function* g() { while (true); } await g().next();";
    let bounded = Limits { max_steps: Some(200), ..limits.clone() };
    let host = Arc::new(Host::default());
    let ordinary = execute(forever, host.clone(), bounded.clone(), cancel()).await;
    let durable = finished(start_durable(forever, host, bounded, cancel()).await);
    for result in [ordinary, durable] {
        assert_eq!(result.error.unwrap().kind, "limit");
    }

    let explicit = r#"
        const trace = [];
        async function* producer() {
            const n = await tools.demo.value({n: 10});
            yield (trace.push('before'), n + suspend());
            trace.push('after');
            yield 30;
        }
        const g = producer();
        for await (const n of g) { trace.push(n, suspend()); break; }
        for await (const n of g) trace.push(n);
        return trace;
    "#;
    let host = Arc::new(Host::default());
    let first = suspended(start_durable(explicit, host.clone(), limits.clone(), cancel()).await);
    let second = suspended(resume_durable_with_value(&first, &json!(5), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&second, &json!(20), host.clone(), limits.clone(), cancel()).await),
        json!(["before", 15, 20]));
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);

    for (statement, output) in [
        ("yield 1 + await tools.demo.value({n: 20});", json!([21])),
        ("yield tools.demo.value({n: 20});", json!([20])),
        ("return tools.demo.value({n: 20});", json!([])),
    ] {
        // Put the consumer inside a native async job so a producer stop is
        // owned by the scheduler's branch, not by the root continuation.
        let code = format!(r#"
            const trace = [];
            async function* producer() {{ trace.push('entered'); {statement} }}
            async function consume() {{
                const out = [];
                for await (const n of producer()) out.push(n);
                return [trace, out];
            }}
            return await consume();
        "#);
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&code, host.clone(), limits.clone(), cancel(), &pause).await);
        assert_eq!(host.starts.load(Ordering::SeqCst), 1);
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
            json!([["entered"], output]));
        assert_eq!(host.starts.load(Ordering::SeqCst), 1);
        assert_eq!(host.attaches.load(Ordering::SeqCst), 1);
        assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    }

    let direct = r#"
        const trace = [];
        const {promise, resolve} = Promise.withResolvers();
        async function* producer() {
            trace.push('first'); yield await promise;
            trace.push('second'); yield Promise.resolve(2);
            trace.push('return'); return Promise.resolve(3);
        }
        async function* rejecting() { throw 'denied'; }
        const g = producer(), bad = rejecting(), alias = g;
        const a = g.next(), b = alias.next(), c = g.next(), d = g.next();
        try { for await (const n of g) trace.push('unexpected', n); }
        catch (e) { trace.push(e.kind === 'type' ? 'busy' : 'wrong error'); }
        resolve(1);
        const results = await Promise.all([a, b, c, d]);
        const rejected = bad.next(), after = bad.next();
        const failure = await rejected.catch(e => e);
        const mixed = producer();
        const one = (await mixed.next()).value, rest = [];
        for await (const x of mixed) rest.push(x);
        return [trace.filter(x => x !== 'busy'), trace.includes('busy'),
            results.map(r => [r.done, r.value ?? null]), failure, (await after).done,
            one, rest, (await mixed.next()).done];
    "#;
    let expected = json!([["first", "second", "return", "first", "second", "return"], true,
        [[false, 1], [false, 2], [true, 3], [true, null]], "denied", true, 1, [2], true]);
    let host = Arc::new(Host::default());
    expect(execute(direct, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(direct, host.clone(), limits.clone(), cancel()).await), expected);

    let reverse_mix = r#"
        async function borrow() {
            try { await g.next(); return 'unexpected'; } catch (e) { return e.kind; }
        }
        async function* producer() { yield await borrow(); yield 2; }
        const g = producer(), items = [];
        for await (const x of g) items.push(x);
        return items;
    "#;
    expect(execute(reverse_mix, host.clone(), limits.clone(), cancel()).await, json!(["type", 2]));
    expect(finished(start_durable(reverse_mix, host.clone(), limits.clone(), cancel()).await), json!(["type", 2]));

    let explicit_direct = r#"
        const map = new Map([[1, 'kept']]);
        const iter = map.values();
        async function* producer() { yield suspend(); return suspend(); }
        const g = producer(), a = g.next(), b = g.next();
        return [(await a).value, (await b).value, iter.next().value, suspend()];
    "#;
    let first = suspended(start_durable(explicit_direct, host.clone(), limits.clone(), cancel()).await);
    let second = suspended(resume_durable_with_value(&first, &json!(10), host.clone(), limits.clone(), cancel()).await);
    let third = suspended(resume_durable_with_value(&second, &json!(20), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&third, &json!(30), host.clone(), limits.clone(), cancel()).await),
        json!([10, 20, "kept", 30]));

    for (statement, done, value) in [
        ("yield 1 + await tools.demo.value({n: 20});", false, 21),
        ("yield tools.demo.value({n: 20});", false, 20),
        ("return tools.demo.value({n: 20});", true, 20),
    ] {
        let code = format!(r#"
            const trace = [];
            async function* producer() {{ trace.push('entered'); {statement} }}
            const g = producer(), a = g.next(), b = g.next();
            const {{resolve, promise}} = Promise.withResolvers();
            resolve(promise === a ? 'unexpected' : 'resolver kept');
            const out = await Promise.all([a, b]);
            return [trace, out[0].done, out[0].value, out[1].done, await promise];
        "#);
        let pause = PauseHandle::default();
        let host = Arc::new(Host { pause: Some(pause.clone()), ..Host::default() });
        let bytes = suspended(start_durable_with_pause(&code, host.clone(), limits.clone(), cancel(), &pause).await);
        validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
        let mut snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(snapshot["format"].as_str().unwrap().ends_with("/12+raw-reasons"));
        let pending = snapshot["heap"]["promises"].as_array_mut().unwrap().iter_mut()
            .find(|slot| slot["Native"]["GeneratorPull"]["previous"].is_number()).unwrap();
        pending["Native"]["GeneratorPull"]["previous"] = Value::Null;
        assert!(validate_checkpoint(&serde_json::to_vec(&snapshot).unwrap(), &host.catalog(), &limits).is_err());
        expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
            json!([["entered"], done, value, true, "resolver kept"]));
        assert_eq!(host.starts.load(Ordering::SeqCst), 1);
        assert_eq!(host.attaches.load(Ordering::SeqCst), 1);
        assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    }

    let bounded = "async function* producer() {} const g = producer(); for (let i = 0; i < 4097; i++) g.next();";
    let roomy = Limits { max_data_bytes: Some(16 * 1024 * 1024), max_steps: Some(1_000_000), ..limits };
    let ordinary = execute(bounded, host.clone(), roomy.clone(), cancel()).await;
    let durable = finished(start_durable(bounded, host, roomy, cancel()).await);
    for result in [ordinary, durable] {
        let error = result.error.expect("pulls must consume promise slots");
        assert_eq!(error.kind, "limit");
        assert_eq!(error.message, "Promise count limit exceeded");
    }

    println!("Async generator smoke passed: queued pulls, consumer conflicts, limits, and checkpoints without replay");
}