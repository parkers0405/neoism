//! Exercise synchronous generator structure and delegation without the Cargo test harness.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    DurableOutcome, ExecutionResult, Limits, ToolDescriptor, ToolHost, execute,
    resume_durable_with_value, start_durable, validate_checkpoint,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

struct Host;

impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        Vec::new()
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected tool call")
    }
}

fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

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

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(Host);
    let limits = Limits::default();
    let parity = r#"
        let evaluations = 0;
        let rows = [1, 2];
        const original = rows;
        function* source() { yield* (evaluations++, rows); return 99; }
        function* relay(inner) { yield* []; yield* inner; yield; return 7; }
        const inner = source(), outer = relay(inner);
        const lazy = evaluations === 0;
        const first = outer.next().value;
        original[1] = 20;
        original.push(30);
        rows = [100];
        const aliasItem = inner.next().value;
        const next = outer.next().value;
        const bare = outer.next();
        const end = outer.next();
        original.push(40);
        return [lazy, first, aliasItem, next, bare.done, bare.value === undefined,
            end.done, end.value, inner.next().done, outer.next().done, evaluations];
    "#;
    let expected = json!([true, 1, 20, 30, false, true, true, 7, true, true, 1]);
    expect(execute(parity, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(parity, host.clone(), limits.clone(), cancel()).await), &expected);

    let await_items = r#"
        function* relay(rows) { yield* rows; }
        const p = Promise.resolve(2), rows = [p, 3];
        const g = relay(rows), out = [g.next().value === p];
        for await (const n of relay(rows)) out.push(n);
        return out;
    "#;
    let expected = json!([true, 2, 3]);
    expect(execute(await_items, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(await_items, host.clone(), limits.clone(), cancel()).await), &expected);

    let text = r#"
        function* relay() { yield* 'a🌻'; }
        async function* asyncRelay() { yield* 'a🌻'; }
        const g = relay(), out = [g.next().value];
        MARK;
        out.push(g.next().value, g.next().done);
        for await (const item of asyncRelay()) out.push(item);
        return out;
    "#;
    let expected = json!(["a", "🌻", true, "a", "🌻"]);
    expect(execute(&text.replace("MARK", "void 0"), host.clone(), limits.clone(), cancel()).await, &expected);
    let DurableOutcome::Suspended(snapshot) = start_durable(&text.replace("MARK", "suspend()"),
        host.clone(), limits.clone(), cancel()).await else { panic!("expected string delegation checkpoint"); };
    expect(finished(resume_durable_with_value(&snapshot, &Value::Null, host.clone(), limits.clone(), cancel()).await), &expected);

    let terminate = r#"
        function* leaf() { yield 1; yield 2; }
        function* relay(child) { yield* child; yield 3; }
        const child = leaf(), outer = relay(child);
        const stop = outer.throw;
        const first = outer.next().value;
        suspend();
        let reason;
        try { stop('closed'); } catch (error) { reason = error.value; }
        return [first, reason, outer.next().done, child.next().done];
    "#;
    let DurableOutcome::Suspended(snapshot) = start_durable(terminate, host.clone(), limits.clone(), cancel()).await else {
        panic!("expected a delegated generator checkpoint");
    };
    expect(finished(resume_durable_with_value(&snapshot, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!([1, "closed", true, true]));

    let faults = r#"
        function* relay(inner) { yield* inner; yield 9; }
        function* leaf() { yield 1; throw 'propagated'; }
        async function* asyncLeaf() { yield 1; }
        function* link(box) { yield 0; yield* box.target; }
        const box = {target: null}, leafAlias = link(box), root = relay(leafAlias);
        box.target = root;
        const out = [root.next().value];
        try { leafAlias.next(); } catch (e) { out.push(e.kind); }
        out.push(root.next().done, leafAlias.next().done);
        const selfBox = {target: null}, self = link(selfBox);
        selfBox.target = self;
        self.next();
        try { self.next(); } catch (e) { out.push(e.kind); }
        for (const bad of [42, {}, asyncLeaf()]) {
            try { relay(bad).next(); } catch (e) { out.push(e.kind); }
        }
        const throwing = relay(leaf());
        out.push(throwing.next().value);
        try { throwing.next(); } catch (e) { out.push(e.value); }
        out.push(throwing.next().done);
        const untouched = leaf();
        function* dormant() { yield 5; yield* untouched; }
        for (const n of dormant()) { break; }
        out.push(untouched.next().value);
        return out;
    "#;
    let expected = json!([0, "type", true, true, "type", "type", "type", "type", 1, "propagated", true, 1]);
    expect(execute(faults, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(faults, host.clone(), limits.clone(), cancel()).await), &expected);

    let durable = r#"
        let evaluations = 0;
        const rows = [1, 2, 3];
        function* source() { yield* (evaluations++, rows); yield 99; }
        function* relay(inner) { yield* inner; yield 100; }
        async function* asyncLeaf() { yield 1; }
        const inner = source(), middle = relay(inner), outer = relay(middle), notSync = asyncLeaf();
        const first = outer.next().value;
        const aliasItem = inner.next().value;
        rows.pop(); rows.pop();
        suspend();
        rows.push(20, 30);
        let resumed = 0;
        for (const item of outer) { resumed = item; suspend(); break; }
        return [first, aliasItem, resumed, evaluations, inner.next().done, middle.next().done, outer.next().done];
    "#;
    let first = suspended(start_durable(durable, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();
    let snapshot: Value = serde_json::from_slice(&first).unwrap();
    assert!(snapshot["heap"]["generators"][3]["Ready"].get("delegate").is_none());
    let rejected = |edit: fn(&mut Value)| {
        let mut changed = snapshot.clone();
        edit(&mut changed["heap"]["generators"]);
        let bytes = serde_json::to_vec(&changed).unwrap();
        assert!(validate_checkpoint(&bytes, &[], &limits).is_err(), "accepted {changed}");
    };
    rejected(|g| { g[0]["Ready"]["delegate"]["Array"]["id"] = json!(99999); });
    rejected(|g| { g[0]["Ready"]["delegate"]["Array"]["next_index"] = json!(0); });
    rejected(|g| { g[0]["Ready"]["delegate"]["Array"]["next_index"] = json!(99999); });
    rejected(|g| { g[0]["Ready"]["delegate"] = Value::Null; });
    rejected(|g| { g[0]["Ready"]["next"] = json!(1); });
    rejected(|g| { g[1]["Ready"]["delegate"] = Value::Null; });
    rejected(|g| { g[1]["Ready"]["delegate"]["SyncGenerator"]["id"] = json!(1); });
    rejected(|g| { g[1]["Ready"]["delegate"]["SyncGenerator"]["id"] = json!(2); });
    rejected(|g| { g[1]["Ready"]["delegate"]["SyncGenerator"]["id"] = json!(3); });
    rejected(|g| { g[3]["Ready"]["delegate"] = g[0]["Ready"]["delegate"].clone(); });
    let second = suspended(resume_durable_with_value(&first, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&second, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!([1, 2, 30, 1, true, true, true]));

    let alias_done = r#"
        function* leaf() { yield 1; return 99; }
        function* relay(inner) { yield* inner; yield 2; }
        const inner = leaf(), outer = relay(inner);
        const first = outer.next().value, finishedByAlias = inner.next().value;
        suspend();
        return [first, finishedByAlias, outer.next().value, outer.next().done];
    "#;
    let bytes = suspended(start_durable(alias_done, host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!([1, 99, 2, true]));

    for (source, message) in [
        ("function* g(child) { yield* child(); }", "call-free"),
        ("function* g() { const v = yield* [1]; }", "standalone"),
    ] {
        let error = execute(source, host.clone(), limits.clone(), cancel()).await.error.unwrap();
        assert!(error.message.contains(message), "{error:?}");
    }

    let structured = include_str!("fixtures/sync_generator_structure_smoke.js");
    let expected = json!([0, 1, true, 5, 6, 7, 2, true, 12]);
    expect(execute(structured, host.clone(), limits.clone(), cancel()).await, &expected);
    expect(finished(start_durable(structured, host.clone(), limits.clone(), cancel()).await), &expected);
    if let Some(reference) = std::env::args_os().nth(1) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures/sync_generator_structure_smoke.js");
        let output = std::process::Command::new(reference).arg(path).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success());
        let value = stdout.lines().find_map(|line| line.strip_prefix("ok: ")).unwrap_or_else(|| panic!("{stdout}"));
        assert_eq!(serde_json::from_str::<Value>(value).unwrap(), expected);
        println!("PsychoScript 0.1.3 matched sync_generator_structure_smoke.js");
    }

    let parked = r#"
        let steps = 0;
        function* producer() {
            for (let i = 0; i < 2; i++) {
                const offset = 10 + i;
                const sent = yield (steps++, offset);
                yield* [sent + offset, offset];
            }
        }
        const g = producer();
        const a = g.next().value;
        const input = suspend();
        const b = g.next(input).value;
        suspend();
        return [a, b, g.next().value, g.next().value, g.next(4).value, g.next().value, g.next().done, steps];
    "#;
    let bytes = suspended(start_durable(parked, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    let cursor = &mut forged["heap"]["generators"][0]["Ready"];
    cursor["active_env"] = cursor["env"].clone();
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
    let bytes = suspended(resume_durable_with_value(&bytes, &json!(3), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    expect(finished(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await),
        &json!([10, 13, 10, 11, 15, 11, true, 2]));

    for source in ["function* g() { if (tools.demo.call({})) yield 1; }",
        "function* g() { for (; true; suspend()) yield 1; }",
        "function* g() { for (let x = suspend(); ; ) yield x; }",
        "function* g() { while (true) { let x = suspend(); yield x; } }",
        "function* g() { for (const x of [1]) yield x; }",
        "function* g() { try { yield 1; } finally {} }"] {
        assert_eq!(execute(source, host.clone(), limits.clone(), cancel()).await.error.unwrap().kind, "unsupported", "{source}");
    }
    let limited = "function* g() { while (true) {} } return g().next();";
    let tight = Limits { max_steps: 1000, ..limits.clone() };
    assert_eq!(finished(start_durable(limited, host, tight, cancel()).await).error.unwrap().kind, "limit");

    println!("Synchronous yield* smoke passed: live arrays, aliases, reentry, close, and durable validation");
}