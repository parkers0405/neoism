//! Shared thenable behavior plus SillyScript's narrower and durable boundaries.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome,
    ExecutionResult, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::{process::Command, sync::{atomic::AtomicBool, Arc}};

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

fn compare_reference(reference: &std::ffi::OsStr, fixture: &str, expected: &Value) {
    let output = Command::new(reference)
        .arg(format!("{}/examples/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR")))
        .output().expect("launch PsychoScript 0.1.3");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    let result = stdout.lines().find_map(|line| line.strip_prefix("ok: "))
        .unwrap_or_else(|| panic!("PsychoScript did not return a value: {stdout}"));
    assert_eq!(&serde_json::from_str::<Value>(result).unwrap(), expected, "{fixture}");
    println!("PsychoScript 0.1.3 matched {fixture}");
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let shared = include_str!("fixtures/promise_thenable_smoke.js");
    let expected = json!([8, 2, true, true, "rejected", "threw", true, 8, "caught", true, 7]);
    expect(execute(shared, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(shared, host.clone(), limits.clone(), cancel()).await), &expected);
    let reference = std::env::args_os().nth(1);
    if let Some(reference) = reference.as_deref() {
        compare_reference(reference, "promise_thenable_smoke.js", &expected);
    }

    let aggregate = include_str!("fixtures/promise_aggregate_thenable_smoke.js");
    let expected = json!([["first", "second"], [1, 2], 2, "rejected", 3, "rejected", 4, 5, true]);
    expect(execute(aggregate, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(aggregate, host.clone(), limits.clone(), cancel()).await), &expected);
    if let Some(reference) = reference.as_deref() {
        compare_reference(reference, "promise_aggregate_thenable_smoke.js", &expected);
    }

    let aggregate_boundaries = r#"
        let calls = 0;
        const raw = {};
        const ignored = {then: 0};
        const builtin = {then: Promise.reject};
        const promise = Promise.resolve(raw);
        raw.then = () => { calls++; };
        const rejected = {then: (resolve, reject) => reject(raw)};
        const [plain, plainAsync, plainBuiltin] = await Promise.all([promise, ignored, builtin]);
        const [bad, good] = await Promise.allSettled([rejected, promise]);
        let all, race, any;
        try { await Promise.all([rejected]); } catch (e) { all = e.value === raw; }
        try { await Promise.race([rejected]); } catch (e) { race = e.value === raw; }
        try { await Promise.any([rejected, {then: () => { throw 'second'; }}]); }
        catch (e) { any = e.kind === 'aggregate' && e.errors[0].value === raw && e.errors[1].value === 'second'; }
        return [plain === raw, plainAsync === ignored, plainBuiltin === builtin,
            bad.value === raw, typeof bad.reason === 'string', good.value === raw,
            (await Promise.any([promise])) === raw, (await Promise.race([promise])) === raw, all, race, any, calls];
    "#;
    let expected = json!([true, true, true, true, true, true, true, true, true, true, true, 0]);
    expect(execute(aggregate_boundaries, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(aggregate_boundaries, host.clone(), limits.clone(), cancel()).await), &expected);

    for (method, expected) in [
        ("all", json!([2, [10, 20]])),
        ("allSettled", json!([2, [{"status": "fulfilled", "value": 10}, {"status": "fulfilled", "value": 20}]])),
        ("any", json!([2, 10])),
        ("race", json!([2, 10])),
    ] {
        let source = r#"
            let calls = 0;
            const record = {then: resolve => {
                calls++;
                record.then = () => { throw 'already captured'; };
                resolve(suspend());
            }};
            const result = await Promise.METHOD([record, record]);
            return [calls, result];
        "#.replace("METHOD", method);
        let first = suspended(start_durable(&source, host.clone(), limits.clone(), cancel()).await);
        validate_checkpoint(&first, &[], &limits).unwrap();
        let second = suspended(resume_durable_with_value(&first, &json!(10), host.clone(), limits.clone(), cancel()).await);
        validate_checkpoint(&second, &[], &limits).unwrap();
        let result = resume_durable_with_value(&second, &json!(20), host.clone(), limits.clone(), cancel()).await;
        expect(finished(result), &expected);
    }

    let source = r#"
        const marks = [];
        const {promise: input, resolve: feed} = Promise.withResolvers();
        const record = {then: (resolve, reject) => {
            marks.push('entered', suspend());
            resolve(input);
            marks.push('claimed', suspend());
            reject('late');
            throw 'also late';
        }};
        const adopted = Promise.resolve(record), ignored = (record.then = () => { throw 'replacement'; }), gate = suspend();
        marks.push('root', gate);
        feed(42);
        return [marks, await adopted];
    "#;
    let mut checkpoint = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    for value in [10, 20, 30] {
        validate_checkpoint(&checkpoint, &[], &limits).unwrap();
        let outcome = resume_durable_with_value(&checkpoint, &json!(value), host.clone(), limits.clone(), cancel()).await;
        if value == 30 {
            expect(finished(outcome), &json!([["entered", 20, "claimed", 30, "root", 10], 42]));
        } else {
            checkpoint = suspended(outcome);
        }
    }

    let awaited = r#"
        const marks = [];
        let evaluations = 0, calls = 0;
        const record = {then: (resolve, reject) => {
            calls++;
            record.then = () => { throw 'must not restart'; };
            marks.push(suspend());
            resolve(42);
            marks.push(suspend());
            reject('late');
        }};
        function operand() { evaluations++; return record; }
        const result = await operand();
        return [evaluations, calls, marks, result];
    "#;
    let first = suspended(start_durable(awaited, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();
    let second = suspended(resume_durable_with_value(&first, &json!(10), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &[], &limits).unwrap();
    let result = resume_durable_with_value(&second, &json!(20), host.clone(), limits.clone(), cancel()).await;
    expect(finished(result), &json!([1, 1, [10, 20], 42]));

    let scope = r#"
        let calls = 0;
        const record = {};
        const asyncRecord = {then: 0};
        const builtin = {then: Promise.reject};
        const promise = Promise.resolve(record);
        record.then = () => { calls++; };
        const from = await Array.fromAsync([asyncRecord]);
        return [(await asyncRecord) === asyncRecord, (await builtin) === builtin, (await promise) === record,
            (await Promise.resolve(0).then(() => builtin)) === builtin, from[0] === asyncRecord,
            (await Promise.resolve(asyncRecord)) === asyncRecord, (await Promise.resolve(builtin)) === builtin, calls];
    "#;
    let expected = json!([true, true, true, true, true, true, true, 0]);
    expect(execute(scope, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(scope, host.clone(), limits.clone(), cancel()).await), &expected);

    let getter = include_str!("fixtures/promise_getter_thenable_smoke.js");
    let expected = json!([7, true, 9, true, true, 2]);
    if let Some(reference) = reference.as_deref() {
        compare_reference(reference, "promise_getter_thenable_smoke.js", &expected);
    }
    expect(execute(getter, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(getter, host.clone(), limits.clone(), cancel()).await), &expected);

    let source = r#"
        let reads = 0, calls = 0;
        const proto = {get then() {
            reads++;
            const a = suspend();
            return async function (resolve, reject) {
                calls++;
                const b = suspend();
                resolve(this.answer + a + b);
                reject('late');
            };
        }};
        const record = Object.create(proto);
        record.answer = 3;
        const adopted = await record;
        return [adopted, reads, calls];
    "#;
    let first = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();
    let second = suspended(resume_durable_with_value(&first, &json!(10), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&second, &json!(20), host.clone(), limits.clone(), cancel()).await), &json!([33, 1, 1]));

    let boundaries = r#"
        let reads = 0;
        const raw = {get then() { reads++; return Promise.reject; }};
        const invalid = {then: async () => { throw 'not the adoption rejection'; }};
        const skipped = {set then(value) { throw 'setter not invoked'; }};
        const result = await Promise.race([Promise.resolve(invalid).catch(() => 'incorrect'),
            {then: resolve => resolve('winner')}]);
        return [result, (await raw) === raw, (await skipped) === skipped, reads];
    "#;
    let expected = json!(["winner", true, true, 1]);
    expect(execute(boundaries, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(boundaries, host.clone(), limits.clone(), cancel()).await), &expected);

    let from = include_str!("fixtures/array_from_async_thenable.js");
    let expected = json!([[9], 1, 1, [6, 8], ["input", 0, 1]]);
    if let Some(reference) = reference.as_deref() {
        compare_reference(reference, "array_from_async_thenable.js", &expected);
    }
    expect(execute(from, host.clone(), limits.clone(), cancel()).await, &expected);
    let first = suspended(start_durable(&from.replace("/* PAUSE */", "suspend();"), host.clone(), limits.clone(), cancel()).await);
    let second = suspended(resume_durable_with_value(&first, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&second, &Value::Null, host.clone(), limits.clone(), cancel()).await), &expected);

    let tried = r#"
        let body = 0, adoption = 0;
        const pending = Promise.try(() => {
            body++;
            return {then: resolve => { adoption++; resolve(RESULT); }};
        });
        return [await pending, body, adoption];
    "#;
    expect(execute(&tried.replace("RESULT", "42"), host.clone(), limits.clone(), cancel()).await, &json!([42, 1, 1]));
    let saved = suspended(start_durable(&tried.replace("RESULT", "suspend()"), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&saved, &json!(42), host.clone(), limits.clone(), cancel()).await), &json!([42, 1, 1]));

    let resolvers = r#"
        let calls = 0;
        const {promise, resolve, reject} = Promise.withResolvers();
        const value = {then: finish => { calls++; finish(RESULT); }};
        resolve(value);
        reject('too late');
        const viaConstructor = new Promise(finish => finish({then: done => { calls++; done(8); }}));
        const cycle = Promise.withResolvers();
        cycle.resolve({then: r => r({then: done => done(cycle.promise)})});
        let rejected = false;
        try { await cycle.promise; } catch (error) { rejected = error.kind === 'type'; }
        return [await promise, await viaConstructor, calls, rejected];
    "#;
    let expected = json!([7, 8, 2, true]);
    expect(execute(&resolvers.replace("RESULT", "7"), host.clone(), limits.clone(), cancel()).await, &expected);
    let saved = suspended(start_durable(&resolvers.replace("RESULT", "suspend()"), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&saved, &json!(7), host.clone(), limits.clone(), cancel()).await), &expected);

    let reactions = r#"
        let calls = 0;
        const result = await Promise.reject('initial').catch(() => ({then: resolve => {
            calls++; resolve(RESULT);
        }})).finally(() => ({then: resolve => { calls++; resolve('ignored'); }}));
        let cycle;
        cycle = Promise.resolve(1).then(() => ({then: resolve => resolve(cycle)}));
        let rejected = false;
        try { await cycle; } catch (error) { rejected = error.kind === 'type'; }
        return [result, calls, rejected];
    "#;
    let expected = json!([9, 2, true]);
    expect(execute(&reactions.replace("RESULT", "9"), host.clone(), limits.clone(), cancel()).await, &expected);
    let saved = suspended(start_durable(&reactions.replace("RESULT", "suspend()"), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&saved, &json!(9), host.clone(), limits.clone(), cancel()).await), &expected);

    let returned = r#"
        let bodies = 0, calls = 0;
        async function answer() {
            bodies++;
            return {then: resolve => { calls++; resolve(RESULT); }};
        }
        let cycle;
        async function loop() { return {then: resolve => resolve(cycle)}; }
        cycle = loop();
        let rejected = false;
        try { await cycle; } catch (error) { rejected = error.kind === 'type'; }
        return [await answer(), bodies, calls, rejected];
    "#;
    let expected = json!([42, 1, 1, true]);
    expect(execute(&returned.replace("RESULT", "42"), host.clone(), limits.clone(), cancel()).await, &expected);
    let saved = suspended(start_durable(&returned.replace("RESULT", "suspend()"), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&saved, &json!(42), host.clone(), limits.clone(), cancel()).await), &expected);

    let iterated = r#"
        let calls = 0;
        const seen = [];
        const item = {then: resolve => { calls++; item.then = undefined; resolve(RESULT); }};
        const cursor = [item, 8].values();
        for await (const value of cursor) { seen.push(value); break; }
        return [seen, cursor.next().value, calls];
    "#;
    let expected = json!([[7], 8, 1]);
    expect(execute(&iterated.replace("RESULT", "7"), host.clone(), limits.clone(), cancel()).await, &expected);
    let saved = suspended(start_durable(&iterated.replace("RESULT", "suspend()"), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&saved, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&saved, &json!(7), host.clone(), limits.clone(), cancel()).await), &expected);

    let repeat = "const record = {then: resolve => resolve(record)}; return await Promise.resolve(record);";
    let bounded = Limits { max_depth: 24, ..limits.clone() };
    let result = finished(start_durable(repeat, host.clone(), bounded, cancel()).await);
    assert_eq!(result.error.unwrap().kind, "limit");

    let fatal = "try { await {then: () => { while (true) {} }}; } catch (error) { return 'caught'; } return 'continued';";
    let bounded = Limits { max_steps: 350, ..limits };
    for result in [
        execute(fatal, host.clone(), bounded.clone(), cancel()).await,
        finished(start_durable(fatal, host, bounded, cancel()).await),
    ] {
        assert_eq!(result.error.unwrap().kind, "limit");
    }
    println!("Promise.resolve, bare await, and aggregate scope, limits, and durable resume passed");
}