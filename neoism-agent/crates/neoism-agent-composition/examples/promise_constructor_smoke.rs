//! Native Promise executor ordering, settlement and durable resumption.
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

fn expect(result: ExecutionResult, expected: Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let source = r#"
        const Make = Promise, trace = [], payload = {n: 7};
        const {promise: input, resolve: settleInput} = Promise.withResolvers();
        const adoption = new Make((resolve, reject) => {
            trace.push('executor');
            resolve(input);
            reject('too late');
            throw 'also too late';
        }, trace.push('argument'));
        trace.push('after');
        settleInput(4);
        const thrown = new Promise(() => { throw payload; });
        const rejected = new Promise((resolve, reject) => {
            reject('first rejection'); resolve(5); throw 'too late';
        });
        let settleLater;
        const ignored = new Promise(resolve => {
            settleLater = resolve;
            return Promise.resolve('ignored');
        });
        const race = await Promise.race([ignored, 'other']);
        const data = {then: () => trace.push('unexpected then')};
        settleLater(data);
        try { new Promise(); } catch (e) { trace.push(e.kind); }
        try { new Promise(Promise.resolve); } catch (e) { trace.push(e.kind); }
        try { Promise(() => {}); } catch (e) { trace.push(e.kind); }
        return [trace, await adoption, await thrown.catch(e => e.value === payload),
                await rejected.catch(e => e.value), race, (await ignored) === data];
    "#;
    let expected = json!([["argument", "executor", "after", "type", "type", "type"],
                          4, true, "first rejection", "other", true]);
    expect(execute(source, host.clone(), limits.clone(), cancel()).await, expected.clone());
    expect(finished(start_durable(source, host.clone(), limits.clone(), cancel()).await), expected);

    let source = r#"
        const trace = [];
        const adopted = new Promise(resolve => {
            trace.push('entered');
            resolve(suspend());
            trace.push('resolved', suspend());
            throw 'too late';
        });
        trace.push('returned');
        const rejected = new Promise(() => { throw suspend(); });
        return [trace, await adopted, await rejected.catch(e => e.value)];
    "#;
    let first = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&first, &[], &limits).unwrap();
    let second = suspended(resume_durable_with_value(&first, &json!(10), host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&second, &[], &limits).unwrap();
    let third = suspended(resume_durable_with_value(&second, &json!(20), host.clone(), limits.clone(), cancel()).await);
    expect(finished(resume_durable_with_value(&third, &json!(30), host.clone(), limits.clone(), cancel()).await),
        json!([["entered", "resolved", 20, "returned"], 10, 30]));

    let fatal = "try { new Promise(resolve => { resolve(1); while (true) {} }); } catch (e) { return 'caught'; } return 'swallowed';";
    let bounded = Limits { max_steps: 300, ..limits };
    for result in [
        execute(fatal, host.clone(), bounded.clone(), cancel()).await,
        finished(start_durable(fatal, host, bounded, cancel()).await),
    ] {
        assert_eq!(result.error.unwrap().kind, "limit");
    }
}