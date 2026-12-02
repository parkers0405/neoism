use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable, start_durable, DurableOutcome, ExecutionResult, Limits, ToolDescriptor,
    ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        Vec::new()
    }

    fn call(
        &self,
        _: String,
        _: Value,
        _: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        panic!("the script has no tools")
    }
}

fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else {
        panic!("expected a finished run");
    };
    result
}

fn suspended(outcome: DurableOutcome) -> Vec<u8> {
    match outcome {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected a checkpoint: {result:?}"),
    }
}

#[tokio::test]
async fn explicit_values_keep_identity_through_statement_and_promise_finally() {
    let script = r#"
        const payload = {n: 1, toString: 'not a coercion hook'};
        let statement;
        try {
            try { throw payload; } finally {
                if (pause) suspend();
                payload.n = 2;
            }
        } catch (e) {
            let deletion;
            try { delete e.value; } catch (blocked) { deletion = blocked.kind; }
            const alias = e.value;
            statement = [e.kind, e.message, e.line > 0, e.column > 0,
                         alias === payload, alias.n, deletion, String(e)];
        }

        const list = [payload];
        const rejected = Promise.reject(list);
        const forwarded = rejected.finally(() => {
            if (pause) suspend();
            list.push(3);
        });
        const observed = await Promise.race([Promise.all([forwarded])]).then(null, e =>
            [e.kind, e.message, e.line, e.column, e.value === list, e.value.length]);

        async function fail() { throw payload; }
        async function adopt() { return fail(); }
        const adopted = adopt();
        const caught = await adopted.catch(e => e.value === payload);
        const settled = await Promise.allSettled([adopted, rejected, Promise.reject()]);
        let primitive;
        try { throw false; } catch ({kind, message, value}) { primitive = [kind, message, value]; }
        let internal;
        try { throw Math; } catch (e) { internal = [e.kind, Object.hasOwn(e, 'value')]; }
        const any = Promise.any([rejected, Promise.reject()]);
        if (pause) suspend();
        const aggregate = await any.then().finally(() => {}).catch(e => [
            e.kind, Object.hasOwn(e, 'value'), e.errors[0].value === list,
            e.errors[0].truncated, Object.hasOwn(e.errors[1], 'value'), e.errors[1].value === undefined]);
        const nested = await Promise.any([any]).catch(e =>
            [e.errors[0].kind, e.errors[0].truncated, Object.hasOwn(e.errors[0], 'errors')]);
        return [statement, observed, caught, settled[0].reason, settled[0].value === payload,
                settled[1].value === list, Object.hasOwn(settled[2], 'value'),
                settled[2].value === undefined, primitive, internal, aggregate, nested];
    "#;
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let plain = execute(
        &format!("const pause = false;{script}"), host.clone(), limits.clone(), cancel(),
    ).await;
    assert!(plain.ok, "{plain:?}");
    assert_eq!(plain.value, json!([
        ["throw", "[object Object]", true, true, true, 2, "unsupported", "throw: [object Object]"],
        ["reject", "[object Array]", null, null, true, 2], true, "[object Object]", true,
        true, true, true, ["throw", "false", false], ["type", false],
        ["aggregate", false, true, false, true, true], ["aggregate", true, false]
    ]));

    let first = suspended(start_durable(
        &format!("const pause = true;{script}"), host.clone(), limits.clone(), cancel(),
    ).await);
    let second = suspended(resume_durable(&first, host.clone(), limits.clone(), cancel()).await);
    let third = suspended(resume_durable(&second, host.clone(), limits.clone(), cancel()).await);
    let mut saved: Value = serde_json::from_slice(&third).unwrap();
    let details = saved["heap"]["promises"].as_array_mut().unwrap().iter_mut()
        .find_map(|promise| promise.get_mut("Err")?.get_mut("any_rejection")).unwrap();
    details["errors"][0][1]["explicit_value"] = json!({"Array": 999});
    let invalid = finished(resume_durable(
        &serde_json::to_vec(&saved).unwrap(), host.clone(), limits.clone(), cancel(),
    ).await);
    assert_eq!(invalid.error.unwrap().kind, "checkpoint");
    let durable = finished(resume_durable(&third, host, limits, cancel()).await);
    assert!(durable.ok, "{durable:?}");
    assert_eq!(durable.value, plain.value);
}

#[tokio::test]
async fn saved_fault_without_payload_stays_diagnostic_only_and_bad_ids_are_rejected() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let bytes = suspended(start_durable(
        "const p = Promise.reject({}); suspend(); return await p.catch(e => [e.kind, e.message, Object.hasOwn(e, 'value')]);",
        host.clone(), limits.clone(), cancel(),
    ).await);
    let mut saved: Value = serde_json::from_slice(&bytes).unwrap();
    let explicit = &mut saved["heap"]["promises"][0]["Err"]["explicit_value"];
    assert_eq!(*explicit, json!({"Object": 0}));
    *explicit = json!({"Object": 999});
    let invalid = finished(resume_durable(
        &serde_json::to_vec(&saved).unwrap(), host.clone(), limits.clone(), cancel(),
    ).await);
    assert!(!invalid.ok);
    assert_eq!(invalid.error.unwrap().kind, "checkpoint");

    // A pre-change fault stored only these diagnostic fields, even for an
    // explicit rejection. The missing value is not reconstructed from text.
    saved["heap"]["promises"][0]["Err"].as_object_mut().unwrap().remove("explicit_value");
    let legacy = finished(resume_durable(
        &serde_json::to_vec(&saved).unwrap(), host, limits, cancel(),
    ).await);
    assert!(legacy.ok, "{legacy:?}");
    assert_eq!(legacy.value, json!(["reject", "[object Object]", false]));
}

#[tokio::test]
async fn fatal_faults_still_skip_promise_and_statement_handlers() {
    let code = "
        try {
            await Promise.any([Promise.reject('ordinary'), Promise.resolve().then(() => { while (true) {} })])
                .catch(e => console.log('promise catch'))
                .finally(() => console.log('promise finally'));
        } catch (e) { console.log('statement catch'); }
        finally { console.log('statement finally'); }
    ";
    let limits = Limits { max_steps: 2000, ..Limits::default() };
    let host = Arc::new(NoTools);
    let plain = execute(code, host.clone(), limits.clone(), cancel()).await;
    let durable = finished(start_durable(code, host, limits, cancel()).await);
    for result in [plain, durable] {
        assert!(!result.ok);
        assert!(result.logs.is_empty(), "{result:?}");
        assert_eq!(result.error.unwrap().kind, "limit");
    }
}