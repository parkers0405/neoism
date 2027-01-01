use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, DurableOutcome, ExecutionResult, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        Vec::new()
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        unreachable!("RegExp must not dispatch to the host")
    }
}

async fn run(code: &str, limits: Limits) -> ExecutionResult {
    execute(code, Arc::new(NoTools), limits, Arc::new(AtomicBool::new(false))).await
}

#[tokio::test]
async fn constructors_and_stateless_test_match_the_probed_subset() {
    let outcome = run(r#"
        const pattern = RegExp('^(a+)(b)?$', 'i');
        const test = pattern.test;
        return [test('AAb'), pattern['test']('xx'), pattern.test('AAb'),
                RegExp().test(''), RegExp(undefined, undefined).test('x'),
                RegExp(12).test(12), RegExp('undefined').test(),
                RegExp('.', 's').test('\n'), RegExp('.').test('\r'),
                RegExp('^x$', 'm').test('a\nx\nb'), RegExp('x$').test('x\n'),
                RegExp('\\d').test('١'), RegExp('[\\sA-Z]').test('\u00A0'),
                RegExp('\\bcat\\b').test(' cat '), RegExp('^.$', 'u').test('😀'),
                RegExp(pattern) === pattern, RegExp(pattern, '') === pattern];
    "#, Limits::default()).await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert_eq!(outcome.value, json!([
        true, false, true, true, true, true, true, true, false, true, false,
        false, true, true, true, true, false
    ]));
}

#[tokio::test]
async fn exec_captures_and_regex_identity_survive_checkpoints() {
    let code = r#"
        const pattern = RegExp('([A-Z]+)([0-9])?', 'u');
        const original = pattern.exec('😀ABC');
        const test = pattern.test;
        const other = pattern.exec(suspend());
        return [original.length, original[0], original[1], original[2] === undefined,
                original.index, original.input, original.groups === undefined, other[0],
                other[2], other.index, test('X'), RegExp(pattern) === pattern,
                pattern.exec('!') === null];
    "#;
    let host = Arc::new(NoTools);
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(snapshot) = start_durable(code, host.clone(), Limits::default(), cancel.clone()).await else {
        panic!("expected a checkpoint with a live RegExp, capture array and bound methods");
    };
    let DurableOutcome::Finished(outcome) = resume_durable_with_value(&snapshot, &json!("aZ2"), host, Limits::default(), cancel).await else {
        panic!("expected the resumed RegExp call to finish");
    };
    assert!(outcome.ok, "{:?}", outcome.error);
    assert_eq!(outcome.value, json!([3, "ABC", "ABC", true, 2, "😀ABC", true, "Z2", "2", 1, true, true, true]));
}

#[tokio::test]
async fn regex_rejects_syntax_outside_the_slice_and_enforces_resource_limits() {
    for (code, kind) in [
        ("return RegExp('x', 'gg');", "syntax"),
        ("return RegExp('x', 'ii');", "syntax"),
        ("return RegExp('(');", "syntax"),
        ("return RegExp('a(?=b*)').test('ab');", "unsupported"),
        (r"return RegExp('(a+)\\1');", "unsupported"),
        ("return RegExp('(a)+').exec('a');", "unsupported"),
        ("return RegExp({});", "type"),
        (r"return RegExp('^x$', 'm').test('a\rx\rb');", "unsupported"),
    ] {
        let outcome = run(code, Limits::default()).await;
        assert_eq!(outcome.error.as_ref().map(|e| e.kind.as_str()), Some(kind), "{code}: {:?}", outcome.error);
    }
    let large = r#"const text = 'a'.repeat(16385);
        return [RegExp('a{65}').test(text), RegExp('(?:a{64}){64}').test(text),
            RegExp('a'.repeat(513)).test(text), RegExp('a').test(text),
            RegExp('(?:[ab]){64}').exec(text)[0].length];"#;
    let outcome = run(large, Limits::default()).await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert_eq!(outcome.value, json!([true, true, true, true, 64]));
    for limits in [
        Limits { max_steps: Some(400), ..Limits::default() },
        Limits { max_data_bytes: Some(128 * 1024), ..Limits::default() },
    ] {
        let outcome = run("return RegExp('a').test('a'.repeat(150000));", limits).await;
        assert_eq!(outcome.error.unwrap().kind, "limit");
    }
    let outcome = run("return RegExp('^(a+)+b$').test('a'.repeat(200));", Limits::default()).await;
    assert!(outcome.ok, "{:?}", outcome.error);
    assert_eq!(outcome.value, json!(false));
}