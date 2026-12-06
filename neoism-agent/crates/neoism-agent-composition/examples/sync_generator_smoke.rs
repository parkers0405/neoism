//! Exercise structured synchronous pulls and their parked checkpoint state.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    DurableOutcome, ExecutionResult, Limits, ToolDescriptor, ToolHost, execute,
    resume_durable_with_value, start_durable, validate_checkpoint,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        Vec::new()
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected tool call")
    }
}

const SOURCE: &str = r#"
    function* inner() { do yield* [20, 21]; while (false); }
    function* linear() { const sent = yield 5; return sent; }
    let checks = 0;
    function* producer(delegate) {
        let i = 90;
        for (let i = 0; (++checks, i < 4); i++) {
            if (i === 1) { continue; }
            if (i === 2) { break; }
            { const sent = yield i; yield sent + 10; }
        }
        let j = 0;
        do {
            j++;
            { if (j === 1) continue; }
            yield j;
        } while (j < 2);
        while (j < 4) {
            j++;
            if (j === 3) yield* delegate;
            else yield j;
        }
        return i;
    }
    const delegate = inner(), g = producer(delegate), old = linear(), out = [];
    PARK_BEFORE_START;
    out.push(g.next(999).value, old.next().value);
    PARK_AT_RECEIVER;
    out.push(g.next(7).value, old.next(6).value, g.next().value, g.next().value);
    PARK_AT_DELEGATE;
    out.push(g.next(999).value, g.next().value);
    const last = g.next();
    return [out, checks, last.value, last.done, g.next().done, delegate.next().done];
"#;

fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

fn expect(result: ExecutionResult, expected: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(&result.value, expected);
}

fn suspended(outcome: DurableOutcome) -> Vec<u8> {
    match outcome {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected checkpoint, got {result:?}"),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let expected = json!([[0, 5, 17, 6, 2, 20, 21, 4], 3, 90, true, true, true]);
    let markers = ["PARK_BEFORE_START", "PARK_AT_RECEIVER", "PARK_AT_DELEGATE"];
    let direct = markers.into_iter().fold(SOURCE.to_string(), |code, mark| code.replace(mark, ""));
    expect(execute(&direct, host.clone(), limits.clone(), cancel()).await, &expected);

    let durable = markers.into_iter().fold(SOURCE.to_string(), |code, mark| code.replace(mark, "suspend()"));
    let mut outcome = start_durable(&durable, host.clone(), limits.clone(), cancel()).await;
    for stage in 0..markers.len() {
        let bytes = suspended(outcome);
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        let mut checkpoint: Value = serde_json::from_slice(&bytes).unwrap();
        let slots = &checkpoint["heap"]["generators"];
        match stage {
            0 => assert!(slots[1]["Ready"].get("active_env").is_none()),
            1 => {
                let linear = &slots[2]["Ready"];
                assert_eq!(linear["next"], json!(1));
                assert!(linear.get("active_env").is_none());
                assert!(slots[1]["Ready"]["active_env"].is_number());
                let mut bad_scope = checkpoint.clone();
                let parked = &mut bad_scope["heap"]["generators"][1]["Ready"];
                parked["active_env"] = parked["env"].clone();
                assert!(validate_checkpoint(&serde_json::to_vec(&bad_scope).unwrap(), &[], &limits).is_err());

                // A serialized header still must not suspend a synchronous pull.
                let test = &mut checkpoint["heap"]["generators"][1]["Ready"]["function"]["body"][1]["kind"]["For"][1];
                assert!(test.is_object());
                test["kind"] = json!({"Await": test.clone()});
                assert!(validate_checkpoint(&serde_json::to_vec(&checkpoint).unwrap(), &[], &limits).is_err());
            }
            2 => {
                assert_eq!(slots[0]["Ready"]["next"], json!(0));
                assert!(slots[0]["Ready"]["delegate"].is_object());
                assert!(slots[1]["Ready"]["delegate"].is_object());
            }
            _ => unreachable!(),
        }
        outcome = resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await;
    }
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected checkpoint") };
    expect(result, &expected);

    let caught = r#"
        function* producer() {
            try { const unused = yield 1; throw 'body'; }
            catch (error) {
                const key = 'value';
                const {[key]: value, missing = 3} = error;
                const [answer, ...tail] = [value, missing];
                yield answer;
                return tail[0];
            }
            return 3;
        }
        const injected = producer(), ordinary = producer();
        injected.next(); ordinary.next();
        const first = injected.throw('injected').value;
        suspend();
        return [first, injected.next().value, ordinary.next().value, ordinary.next().done];
    "#;
    let bytes = suspended(start_durable(caught, host.clone(), limits.clone(), cancel()).await);
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &bytes, &Value::Null, host.clone(), limits.clone(), cancel(),
    ).await else { panic!("unexpected catch checkpoint") };
    expect(result, &json!(["injected", 3, "body", true]));

    for body in [
        "{ yield await 1; }",
        "if (probe()) yield 1;",
        "if (true) { yield probe(); }",
        "while (probe()) yield 1;",
        "do yield 1; while (probe());",
        "for (let i = probe(); i < 1; i++) yield i;",
        "for (let i = 0; i < 1; i += probe()) yield i;",
        "for (let i = 0; [0][probe()]; i++) yield i;",
        "for (const i of probe()) yield i;",
        "for (const [i = Math.abs(0)] of [[]]) yield i;",
        "let i; for (i of [0]) yield i;",
        "for (var i of [0]) yield i;",
        "for (const i in [0]) yield i;",
        "for (const i of [0]) { try { yield i; } finally {} } yield* [1];",
        "try { yield 1; } catch (error) { yield probe(); }",
        "const [value = probe()] = []; yield value;",
        "const {[probe()]: value} = {}; yield value;",
    ] {
        let source = format!("function probe() {{ return 1; }} function* g() {{ {body} }} return 42;");
        let result = execute(&source, host.clone(), limits.clone(), cancel()).await;
        assert!(!result.ok, "unexpectedly accepted: {body}");
    }
    let source = r#"
        let opened = 0, index = 0;
        function* walk(array, bytes, cursor, trace) {
            const x = 'outer';
            for (let x of (++opened, array)) {
                try { if (x === 1) continue; if (x === 4) break; yield x; }
                finally { trace[index] = x; index++; }
            }
            for (const ch of 'a🙂') for (const byte of bytes) yield [ch, byte];
            for (const x of cursor) { yield x; break; }
            try { for (const item of {next: 0}) yield item; }
            catch (error) { yield error.kind; }
            return x;
        }
        const array = [1,2,3,4], cursor = new Set([5,6,7]).values(), trace = [0,0,0,0];
        const it = walk(array, new Uint8Array([8]), cursor, trace), a = it.next();
        array[2] = 9;
        suspend();
        const b = it.next(), c = it.next(), d = it.next(), e = it.next();
        const alias = cursor.next();
        suspend();
        return [[a.value,b.value,c.value,d.value,e.value,it.next().value,it.next().value], opened, trace, alias.value, cursor.next().value];
    "#;
    let bytes = suspended(start_durable(source, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    let cursor = &mut forged["heap"]["generators"][0]["Ready"];
    assert_eq!(cursor["item_loops"][0][1]["Array"]["next_index"], 2);
    cursor["item_loops"] = json!([]);
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &host.catalog(), &limits).is_err());
    let bytes = suspended(resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await);
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await else { panic!("unexpected pause"); };
    expect(result, &json!([[2,9,["a",8],["🙂",8],5,"type","outer"],1,[1,2,9,4],6,7]));

    let close = r#"
        function* g(items) { for (const value of items) { try { yield value; } finally { yield 'clean'; } } }
        const items = new Set([1,2]).values(), it = g(items);
        for (const value of it) break;
        return [it.next().done, items.next().value];
    "#;
    expect(execute(close, host.clone(), limits.clone(), cancel()).await, &json!([true,2]));
    println!("structured synchronous generator smoke passed");
}