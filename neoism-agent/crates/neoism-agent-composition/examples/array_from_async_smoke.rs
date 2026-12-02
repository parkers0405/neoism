//! Run with `nice -n 15 cargo run -p neoism-agent-composition --example array_from_async_smoke --locked --jobs 1`.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome,
    ExecutionResult, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![]
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        unreachable!("empty tool catalog")
    }
}

fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[track_caller]
fn finished(outcome: DurableOutcome) -> ExecutionResult {
    match outcome {
        DurableOutcome::Finished(result) => result,
        DurableOutcome::Suspended(_) => panic!("unexpected suspension"),
    }
}

fn suspended(outcome: DurableOutcome, limits: &Limits) -> Vec<u8> {
    match outcome {
        DurableOutcome::Suspended(bytes) => {
            validate_checkpoint(&bytes, &[], limits).unwrap();
            bytes
        }
        DurableOutcome::Finished(result) => panic!("expected suspension: {result:?}"),
    }
}

#[track_caller]
fn expect(result: ExecutionResult, value: Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, value);
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let source = r#"
        const from = Array['fromAsync'], trace = [];
        const {promise, resolve} = Promise.withResolvers();
        const input = [promise, Promise.resolve(4)];
        const mapped = from(input, async (value, index) => {
            trace.push('begin', index, value);
            const answer = await Promise.resolve(value + index);
            trace.push('end', index);
            return answer;
        });
        input[1] = 99;
        resolve(3);
        const cursor = new Set([1, 2, 3]).values();
        cursor.next();
        const consumed = from(cursor);
        const like = {0: Promise.resolve(7), length: '3.8'};
        const copied = from(like, value => value === undefined ? 'missing' : value);
        like[0] = 9;
        const payload = {reason: 'mapper'}, rejected = {reason: 'input'};
        const failed = from([0], () => { throw payload; });
        const badInput = from([Promise.reject(rejected), 1], () => trace.push('unexpected'));
        const noMapper = from([], 3), noSource = from(null);
        const thenable = {then: () => trace.push('unexpected')};
        return [await mapped, trace, await consumed, cursor.next().done,
                await copied, await from('a😀'), await from(new Map([['a', 1]])),
                await failed.catch(e => e.value === payload),
                await badInput.catch(e => e.value === rejected),
                await noMapper.catch(e => e.kind), await noSource.catch(e => e.kind),
                (await from([thenable]))[0] === thenable, await from([])];
    "#;
    let expected = json!([[3, 5], ["begin", 0, 3, "end", 0, "begin", 1, 4, "end", 1], [2, 3], true,
        [7, "missing", "missing"], ["a", "😀"], [["a", 1]], true, true, "type", "type", true, []]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), expected);

    let source = r#"
        const trace = [], input = Promise.withResolvers(), gate = Promise.withResolvers();
        const output = Promise.withResolvers();
        const mapped = Array.fromAsync([input.promise, 2], async (item, index) => {
            trace.push('begin', index, item);
            const add = await gate.promise;
            trace.push('after await', index, add);
            if (index === 0) return item + add + suspend();
            return output.promise;
        });
        input.resolve(suspend());
        gate.resolve(suspend());
        output.resolve(suspend());
        return [await mapped, trace];
    "#;
    // Save a waiting input, the mapper's internal await, an explicit suspend
    // owned by the mapper, and finally a pending promise returned by the mapper.
    let mut saved = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await, &limits);
    for value in [3, 4, 5] {
        saved = suspended(resume_durable_with_value(&saved, &json!(value), host.clone(), limits.clone(), cancel()).await, &limits);
    }
    expect(finished(resume_durable_with_value(&saved, &json!(6), host.clone(), limits.clone(), cancel()).await),
        json!([[12, 6], ["begin", 0, 3, "after await", 0, 4, "begin", 1, 2, "after await", 1, 4]]));

    let generators = r#"
        const trace = [], payload = {reason: 'same object'};
        const two = Promise.resolve(2);
        function* inner() { yield two; yield 3; }
        function* outer(inner) { yield* inner; return 900; }
        const rejection = Promise.reject(payload);
        function* rejected() { yield rejection; yield 900; }
        const delegate = inner(), closing = outer(delegate), badInput = rejected();
        const failed = await Array.fromAsync(closing, () => Promise.reject(payload)).catch(e => e.value === payload);
        const inputFailed = await Array.fromAsync(badInput).catch(e => e.value === payload);
        const intact = inner();
        const badMapper = await Array.fromAsync(intact, 0).catch(e => e.kind);
        const start = Promise.withResolvers();
        async function* queued() {
            yield start.promise;
            trace.push('pull for collector'); yield Promise.resolve(2);
            yield 3;
            trace.push('last'); yield 4;
            return Promise.resolve(900);
        }
        const gate = Promise.withResolvers(), g = queued(), before = g.next();
        const values = Array.fromAsync(g, async (item, index) => {
            trace.push('map', item, index);
            await gate.promise;
            return item * 10 + index;
        });
        const after = g.next();
        let busy = 'not busy';
        try { for await (const item of g) trace.push('unexpected', item); } catch (e) { busy = e.kind; }
        start.resolve(1);
        const afterValue = (await after).value;
        gate.resolve();
        async function* rejectedReturn() { yield 1; return Promise.reject(payload); }
        async function* closeAsync() { yield 1; yield 900; }
        const raised = rejectedReturn(), closed = closeAsync();
        const pullFailed = await Array.fromAsync(raised).catch(e => e.value === payload);
        const mapFailed = await Array.fromAsync(closed, () => { throw payload; }).catch(e => e.value === payload);
        const pending = Promise.withResolvers();
        async function* shared() { yield 1; yield pending.promise; yield 3; }
        const alias = shared();
        const failedWithAlias = Array.fromAsync(alias, () => { throw payload; }).catch(e => e.value === payload);
        const aliasPull = alias.next();
        const aliasFailure = await failedWithAlias;
        pending.resolve(2);
        return [await Array.fromAsync(outer(inner()), (n, i) => n + i), failed, closing.next().done,
            delegate.next().done, inputFailed, badInput.next().done, badMapper, await Array.fromAsync(intact),
            (await before).value, afterValue, await values, busy, trace,
            pullFailed, (await raised.next()).done, mapFailed, (await closed.next()).done,
            aliasFailure, (await aliasPull).value, (await alias.next()).value];
    "#;
    let expected = json!([[2, 4], true, true, true, true, true, "type", [2, 3],
        1, 3, [20, 41], "type", ["pull for collector", "map", 2, 0, "last", "map", 4, 1], true, true, true, true, true, 2, 3]);
    expect(execute(generators, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(generators, host.clone(), limits.clone(), cancel()).await), expected);

    let async_pulls = r#"
        const trace = [], start = Promise.withResolvers();
        async function* producer() {
            await start.promise; trace.push('first'); yield suspend();
            trace.push('second'); yield suspend();
            trace.push('return'); return suspend();
        }
        const g = producer();
        const output = Array.fromAsync(g, (value, index) => {
            trace.push('map', value, index);
            return value + suspend();
        });
        const competing = g.next();
        start.resolve();
        return [await output, (await competing).value, (await g.next()).done, trace];
    "#;
    let mut saved = suspended(start_durable(async_pulls, host.clone(), limits.clone(), cancel()).await, &limits);
    for value in [3, 4, 5] {
        saved = suspended(resume_durable_with_value(&saved, &json!(value), host.clone(), limits.clone(), cancel()).await, &limits);
    }
    expect(finished(resume_durable_with_value(&saved, &json!(900), host.clone(), limits.clone(), cancel()).await),
        json!([[7], 5, true, ["first", "map", 3, 0, "second", "return"]]));

    let sync_pull = r#"
        const trace = [], pulls = [0, 0], input = Promise.withResolvers(), output = Promise.withResolvers();
        function* producer() { pulls[0]++; yield input.promise; pulls[1]++; yield 2; }
        const mapped = Array.fromAsync(producer(), (value, index) => {
            trace.push('map', value, index, pulls[1]);
            return index === 0 ? output.promise : value;
        });
        input.resolve(suspend());
        output.resolve(suspend());
        return [await mapped, trace, pulls];
    "#;
    let saved = suspended(start_durable(sync_pull, host.clone(), limits.clone(), cancel()).await, &limits);
    let saved = suspended(resume_durable_with_value(&saved, &json!(7), host.clone(), limits.clone(), cancel()).await, &limits);
    expect(finished(resume_durable_with_value(&saved, &json!(8), host.clone(), limits.clone(), cancel()).await),
        json!([[8, 2], ["map", 7, 0, 0, "map", 2, 1, 1], [1, 1]]));

    for source in [
        "try { await Array.fromAsync({length: 9007199254740991}); } catch (e) { return 'caught'; }",
        "try { await Array.fromAsync([0], async () => { while (true) {} }).catch(() => 'caught'); } catch (e) { return 'caught'; }",
        "const items = 'abcdefghijklmnopqrstuvwxyz'.repeat(10); function* many() { yield* items; } return await Array.fromAsync(many(), n => n).catch(() => 'caught');",
        "async function* many() { yield* 'abcdefghijklmnopqrstuvwxyz'.repeat(10); } return await Array.fromAsync(many(), n => n).catch(() => 'caught');",
    ] {
        let bounded = Limits { max_steps: 500, ..limits.clone() };
        for result in [
            execute(source, host.clone(), bounded.clone(), cancel()).await,
            finished(start_durable(source, host.clone(), bounded, cancel()).await),
        ] {
            assert_eq!(result.error.as_ref().map(|e| e.kind.as_str()), Some("limit"), "{source}: {result:?}");
        }
    }
    println!("Array.fromAsync smoke passed: snapshots, generator queues and close, durable resume, and limits");
}