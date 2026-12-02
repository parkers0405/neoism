//! Single focused executable for generator-local catch and durable ownership.
use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint,
    DurableOutcome, ExecutionResult, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected tool call")
    }
}
fn cancel() -> Arc<AtomicBool> { Arc::new(false.into()) }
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
fn expect(result: ExecutionResult, expected: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(&result.value, expected);
}

async fn finally_case(host: &Arc<NoHost>, limits: &Limits) {
    let source = include_str!("fixtures/async_generator_finally_smoke.js");
    let expected = json!([[[false,0],[false,1],[false,"unwind"],[false,"throw"],[false,"cleanup"],[true,"body return"],
        [false,"body"],[false,"request cleanup"],[true,"returned"],
        [false,"body"],[false,"injected"],[false,"request cleanup"],[true,"undefined"],[true,"override"],
        [false,"body"],[false,"rejected input"],[false,"request cleanup"],[true,"undefined"]],
        ["normal","finally","local"]]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), &expected);
    if let Some(reference) = std::env::args_os().nth(1) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures/async_generator_finally_smoke.js");
        let output = std::process::Command::new(reference).arg(path).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let data = stdout.lines().find_map(|line| line.strip_prefix("ok: ")).unwrap_or_else(|| panic!("{stdout}"));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
        println!("PsychoScript 0.1.3 matched async_generator_finally_smoke.js");
    }

    // The head waits on its return input, then pauses in cleanup. The next
    // request receives the saved return after cleanup's yield, not a replay.
    let durable = r#"
        const trace = [], input = Promise.withResolvers(), payload = {n: 7};
        async function* g() {
            try { yield 1; } finally { yield (trace.push('once'), suspend()); }
        }
        const it = g();
        await it.next();
        const returning = it.return(input.promise), later = it.next();
        suspend(); input.resolve(payload);
        const first = await returning;
        suspend();
        const done = await later;
        return [first.value, done.done, done.value === payload, trace];
    "#;
    let first = suspended(start_durable(durable, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &host.catalog(), limits).unwrap();
    let second = suspended(resume_durable_with_value(&first, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &host.catalog(), limits).unwrap();
    let snapshot: Value = serde_json::from_slice(&second).unwrap();
    for pending in [Value::Null, json!({"Return":{"Object":999999}}), json!({"Jump":999999})] {
        let mut forged = snapshot.clone();
        forged["heap"]["generators"][0]["AsyncBusy"]["pending"] = pending;
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), limits).is_err());
    }
    let third = suspended(resume_durable_with_value(&second, &json!(2), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&third, &host.catalog(), limits).unwrap();
    expect(finished(resume_durable_with_value(&third, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!([2,true,true,["once"]]));

    // Verify every other completion kind survives a suspension in cleanup.
    let loop_owner = r#"
        async function* g() {
            for (let i = 0; i < 2; i++) {
                try { if (i === 0) continue; }
                finally { yield suspend(); }
            }
            try { throw 'saved fault'; } finally { yield suspend(); }
        }
        const values = [];
        try { for await (const value of g()) values.push(value); }
        catch (e) { values.push(e.value); }
        return values;
    "#;
    let mut bytes = suspended(start_durable(loop_owner, host.clone(), limits.clone(), cancel()).await);
    for value in [3, 4] {
        validate_checkpoint(&bytes, &host.catalog(), limits).unwrap();
        bytes = suspended(resume_durable_with_value(&bytes, &json!(value), host.clone(), limits.clone(), cancel()).await);
    }
    validate_checkpoint(&bytes, &host.catalog(), limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &json!(5), host.clone(), limits.clone(), cancel()).await),
        &json!([3,4,5,"saved fault"]));

    let fatal = r#"
        async function* g() { try { while (true) {} } finally { return 'wrong'; } }
        return await g().next();
    "#;
    let tight = Limits { max_steps: 1000, ..limits.clone() };
    assert_eq!(finished(start_durable(fatal, host.clone(), tight, cancel()).await).error.unwrap().kind, "limit");
}

async fn nested_finally_case(host: &Arc<NoHost>, limits: &Limits) {
    let source = include_str!("fixtures/async_generator_nested_finally_smoke.js");
    let expected = json!([[1, 2, "override"], [10, 20, 11, 21, "kept"], [30, 31, "caught"], [40, "jump wins"],
        ["inner", "injected", "nested cleanup", "local jump", "local jump", "body fault"]]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), &expected);

    let source = r#"
        const seen = [];
        async function* g() {
            try {
                try { yield 0; }
                finally {
                    try { seen.push('inner'); }
                    finally { seen.push('nested'); suspend(); }
                }
            } finally { seen.push('outer'); suspend(); }
        }
        const it = g();
        for await (const item of it) { seen.push(item); break; }
        return [seen, (await it.next()).done];
    "#;
    let first = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &host.catalog(), limits).unwrap();
    let snapshot: Value = serde_json::from_slice(&first).unwrap();
    let path = ["heap", "generators"];
    for replacement in [json!([]), json!([[999999, "Normal"]]), json!([[0, {"Return":{"Object":999999}}]])] {
        let mut forged = snapshot.clone();
        let cursor = &mut forged[path[0]][path[1]][0]["AsyncBusy"];
        assert_eq!(cursor["outer_pending"].as_array().unwrap().len(), 1);
        cursor["outer_pending"] = replacement;
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), limits).is_err());
    }
    let second = suspended(resume_durable_with_value(&first, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &host.catalog(), limits).unwrap();
    expect(finished(resume_durable_with_value(&second, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!([[0, "inner", "nested", "outer"], true]));
}

async fn sync_finally_case(host: &Arc<NoHost>, limits: &Limits) {
    let source = r#"
        const trace = [];
        function* g(value) {
            try { try { yield 1; return value; } finally { yield 2; } }
            finally { yield 3; }
        }
        function* jumps() {
            for (let i = 0; i < 2; i++) {
                try { if (i === 0) continue; break; } finally { yield i + 4; }
            }
        }
        function* caught() {
            try { try { const sent = yield 6; } finally { yield 7; } }
            catch (e) { return e.value; }
        }
        const raw = Promise.resolve(8), it = g(raw), early = g(9), asyncLoop = g(9), t = caught();
        const values = [it.next().value, it.return(raw).value, it.next().value, it.next().value === raw, it.next().done];
        for (const item of early) { trace.push(item); break; }
        for await (const item of asyncLoop) { trace.push(item); break; }
        for (const item of jumps()) trace.push(item);
        const injected = [t.next().value, t.throw('injected').value, t.next().value];
        return [values, trace, early.next().value, early.next().done, asyncLoop.next().value, injected];
    "#;
    let expected = json!([[1,2,3,true,true], [1,1,4,5], 3, true, 3, [6,7,"injected"]]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), &expected);

    let durable = r#"
        function* g(p) {
            try { return p; } finally { try {} finally { yield 1; } }
        }
        const p = Promise.resolve(9), it = g(p), first = it.next();
        suspend();
        const last = it.next();
        return [first.value, last.done, last.value === p];
    "#;
    let bytes = suspended(start_durable(durable, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    let cursor = &mut forged["heap"]["generators"][0]["Ready"];
    let operand = json!({"at":0,"kind":{"YieldStar":{"at":0,"kind":{"Array":[]}}}});
    cursor["function"]["body"].as_array_mut().unwrap().push(operand);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), limits).is_err());
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await), &json!([1,true,true]));

    let reject_target = r#"
        function* target() { try { yield 1; } finally { yield 2; } }
        function* outer(source) { yield* source; }
        const it = target();
        try { outer(it).next(); } catch (e) { return [e.kind, it.next().value, it.return().value]; }
    "#;
    expect(execute(reject_target, host.clone(), limits.clone(), cancel()).await, &json!(["unsupported",1,2]));
}

async fn async_for_of_case(host: &Arc<NoHost>, limits: &Limits) {
    let source = r#"
        const cursor = new Set([4, 5, 6]).values(), trace = [], input = [1, 2, 3];
        const raw = Promise.resolve(9);
        async function* g() {
            const item = 'outer';
            for (const n of input) {
                try {
                    if (n === 1) continue;
                    for (let item of (trace.push('source'), await suspend(), cursor)) {
                        yield item;
                        break;
                    }
                    if (n === 8) break;
                } finally { try { trace.push(n); } finally { suspend(); } }
            }
            for (const value of [raw]) yield value === raw;
            for (const ch of '🙂') yield ch;
            for (const byte of new Uint8Array([7])) yield byte;
            return item;
        }
        const it = g();
        const a = await it.next();
        input[2] = 8;
        const alias = cursor.next();
        const b = await it.next(), c = await it.next();
        return [a.value, alias.value, b.value, c.value, (await it.next()).value,
            (await it.next()).value, (await it.next()).value, trace];
    "#;
    let mut bytes = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    for pause in 0..5 {
        validate_checkpoint(&bytes, &host.catalog(), limits).unwrap();
        if pause == 1 {
            let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
            let cursor = &mut forged["heap"]["generators"][0]["AsyncBusy"];
            assert_eq!(cursor["item_loops"].as_array().unwrap().len(), 1);
            cursor["item_loops"][0][0] = json!(999999);
            assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), limits).is_err());
        }
        let resumed = resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await;
        if pause == 4 {
            expect(finished(resumed), &json!([4,5,6,true,"🙂",7,"outer",[1,"source",2,"source",8]]));
        } else {
            bytes = suspended(resumed);
        }
    }

    let guards = r#"
        async function* g() {
            try { for (const x of Promise.resolve([1])) yield x; }
            catch (error) { yield error.kind; }
            try { for (const x of await Promise.reject('no source')) yield x; }
            catch (error) { yield error.value; }
        }
        const it = g();
        return [(await it.next()).value, (await it.next()).value, (await it.next()).done];
    "#;
    let expected = json!(["type", "no source", true]);
    expect(execute(guards, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(guards, host.clone(), limits.clone(), cancel()).await), &expected);
}

async fn omitted_binding_case(host: &Arc<NoHost>, limits: &Limits) {
    let sync = r#"
        function* g(fail) {
            const label = 'outer';
            try { const sent = yield 1; if (fail) throw 'body'; }
            catch { const label = 'handler'; yield label; }
            return label;
        }
        const normal = g(false), fault = g(true), injected = g(false);
        normal.next(); fault.next(); injected.next();
        return [normal.next().value, fault.next().value, fault.next().value,
            injected.throw('injected').value, injected.next().value];
    "#;
    let expected = json!(["outer", "handler", "outer", "handler", "outer"]);
    expect(execute(sync, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(sync, host.clone(), limits.clone(), cancel()).await), &expected);

    let durable = r#"
        const trace = [];
        async function* g() {
            try { throw 'outer'; } catch (error) {
                try { const sent = yield 1; }
                catch {
                    yield (trace.push(error.value), suspend());
                    return 'caught';
                } finally { yield (trace.push('finally'), suspend()); }
            }
        }
        async function* rejected() {
            try { yield Promise.reject('discarded'); } catch { yield 'recovered'; }
        }
        const it = g();
        const first = await it.next(), caught = await it.throw('inner');
        const cleanup = await it.next(), done = await it.next();
        return [first.value, caught.value, cleanup.value, done.value, done.done,
            (await rejected().next()).value, trace];
    "#;
    let first = suspended(start_durable(durable, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &host.catalog(), limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&first).unwrap();
    let scope = forged["heap"]["generators"][0]["AsyncBusy"]["active_env"].as_u64().unwrap() as usize;
    assert!(forged["heap"]["envs"][scope]["vars"].as_object().unwrap().is_empty());
    let parent = forged["heap"]["envs"][scope]["parent"].clone();
    forged["heap"]["generators"][0]["AsyncBusy"]["active_env"] = parent;
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), limits).is_err());
    let second = suspended(resume_durable_with_value(&first, &json!(2), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &host.catalog(), limits).unwrap();
    expect(finished(resume_durable_with_value(&second, &json!(3), host.clone(), limits.clone(), cancel()).await),
        &json!([1, 2, 3, "caught", true, "recovered", ["outer", "finally"]]));

    let tight = Limits { max_steps: 1000, ..limits.clone() };
    for source in [
        "function* g() { try { while (true) {} } catch { return 'wrong'; } } return g().next();",
        "async function* g() { try { while (true) {} } catch { return 'wrong'; } finally { return 'wrong'; } } return await g().next();",
    ] {
        assert_eq!(execute(source, host.clone(), tight.clone(), cancel()).await.error.unwrap().kind, "limit");
        assert_eq!(finished(start_durable(source, host.clone(), tight.clone(), cancel()).await).error.unwrap().kind, "limit");
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let source = include_str!("fixtures/async_generator_catch_smoke.js");
    let expected = json!([[[false,"standalone"],[false,0],[false,"receiving"],[false,1],
        [false,2],[false,"rethrow"],[true,"awaited"],[true,"undefined"]],
        ["one","two","returned","operand","yielded"]]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), &expected);
    if let Some(reference) = std::env::args_os().nth(1) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures/async_generator_catch_smoke.js");
        let output = std::process::Command::new(reference).arg(path).output().expect("launch PsychoScript 0.1.3");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let data = stdout.lines().find_map(|line| line.strip_prefix("ok: ")).unwrap_or_else(|| panic!("{stdout}"));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
        println!("PsychoScript 0.1.3 matched async_generator_catch_smoke.js");
    }

    // Restore first in a protected operand, then in the catch entered by the
    // queued throw. The await after the second restore rejects into that handler.
    let durable = r#"
        const trace = [], reason = {name: 'sent'};
        async function* g() {
            try {
                const unbound = yield (trace.push('protected'), suspend());
                trace.push('wrong');
            } catch (error) {
                trace.push(error.value === reason);
                yield (trace.push('handler'), suspend());
            }
            try { yield (trace.push('rejecting'), Promise.reject('rejected')); }
            catch (error) { return error.value; }
        }
        const it = g(), first = it.next(), second = it.throw(reason), third = it.next();
        return [(await first).value, (await second).value, (await third).value, trace];
    "#;
    let first = suspended(start_durable(durable, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &host.catalog(), &limits).unwrap();
    let second = suspended(resume_durable_with_value(&first, &json!(10), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &host.catalog(), &limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&second).unwrap();
    let scope = forged["heap"]["generators"][0]["AsyncBusy"]["active_env"].as_u64().unwrap() as usize;
    forged["heap"]["envs"][scope]["vars"]["error"] = json!([{"Object":999999},true]);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), &limits).is_err());
    expect(finished(resume_durable_with_value(&second, &json!(20), host.clone(), limits.clone(), cancel()).await),
        &json!([10,20,"rejected",["protected",true,"handler","rejecting"]]));

    // A native loop may own the generator instead of a queued request. An
    // explicit pause inside an operand still must not replay the side effect.
    let loop_owner = r#"
        const trace = [];
        async function* g() {
            try { yield (trace.push('once'), suspend(), Promise.reject('operand')); }
            catch (error) { yield error.value; }
        }
        for await (const item of g()) trace.push(item);
        return trace;
    "#;
    let bytes = suspended(start_durable(loop_owner, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!(["once","operand"]));

    let boundaries = r#"
        async function* g(delegate) {
            try { if (delegate) yield* [1, 2]; else yield 3; }
            catch (error) { yield error.kind; }
        }
        const out = [], unstarted = g(false), active = g(true), returning = g(false);
        try { await unstarted.throw('early'); } catch (e) { out.push(e.value); }
        try { await unstarted.throw('closed'); } catch (e) { out.push(e.value); }
        out.push((await active.next()).value);
        out.push((await active.throw('delegate')).value);
        out.push((await active.next()).done);
        await returning.next();
        out.push((await returning.return(7)).value);
        return out;
    "#;
    let expected = json!(["early","closed",1,"type",true,7]);
    expect(execute(boundaries, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(boundaries, host.clone(), limits.clone(), cancel()).await), &expected);

    let fatal = "async function* g() { try { while (true) {} } catch (e) { yield 'wrong'; } } return await g().next();";
    let tight = Limits { max_steps: 1000, ..limits.clone() };
    for result in [execute(fatal, host.clone(), tight.clone(), cancel()).await,
        finished(start_durable(fatal, host.clone(), tight, cancel()).await)] {
        assert_eq!(result.error.unwrap().kind, "limit");
    }
    for source in ["function* g() { try { try { yield 1; } finally {} } finally { yield* [2]; } }",
        "async function* g() { try { yield 1; } catch ({value}) {} }",
        "async function* g() { try { yield 1; } catch (__proto__) {} finally {} }",
        "function* g() { yield* [0]; try { yield 1; } finally {} }",
        "function* g() { try { yield 1; } finally { yield suspend(); } }",
        "function* g() { try { yield 1; } finally { yield await 2; } }",
        "function* g() { try { yield 1; } catch { yield suspend(); } }"] {
        assert!(!execute(source, host.clone(), limits.clone(), cancel()).await.ok, "{source}");
    }
    println!("Async generator catch smoke passed");
    finally_case(&host, &limits).await;
    println!("Async generator finally smoke passed");
    nested_finally_case(&host, &limits).await;
    println!("Async generator nested finally smoke passed");
    sync_finally_case(&host, &limits).await;
    println!("Sync generator finally smoke passed");
    async_for_of_case(&host, &limits).await;
    println!("Async generator for-of smoke passed");
    omitted_binding_case(&host, &limits).await;
    println!("Omitted generator catch binding smoke passed");
}