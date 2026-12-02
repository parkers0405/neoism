//! Source-level coverage for native regex literals and the pre-Oxc slash guard.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    DurableOutcome, Limits, ToolDescriptor, ToolHost, execute, resume_durable_with_value,
    start_durable, validate_checkpoint,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![]
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        unreachable!("empty tool catalog")
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let cancel = Arc::new(AtomicBool::new(false));
    let limits = Limits::default();
    let run = |source| execute(source, host.clone(), limits.clone(), cancel.clone());

    let source = r#"
        const pattern = /a\/[b]/ui;
        const equal = /=/;
        const viaConstructor = RegExp('a\\/[b]', 'ui');
        let division = 24 / 3 / 2;
        division /= 2;
        let matched = false;
        if (true) matched = /ab/i.test('AB');
        const fresh = () => /x/;
        return [pattern.test('A/b'), pattern.source, pattern.flags, equal.test('='),
                pattern.test('a/b') === viaConstructor.test('a/b'), division, matched,
                /ab/i.test('AB'), fresh() === fresh()];
    "#;
    let result = run(source).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([true, r"a\/[b]", "iu", true, true, 2, true, true, false]));

    // The parser does not compile the pattern: unsupported constructs still
    // follow the constructor's runtime error behavior, including catchability.
    let result = run("try { const re = /(?=x*)/; } catch (e) { return e.kind; }").await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!("unsupported"));

    for source in ["return RegExp('(?i:x)').test('é');", "return RegExp('(?m:^x$)').test('x\\r');"] {
        assert_eq!(run(source).await.error.unwrap().kind, "unsupported");
    }

    // A labelled break followed by ASI defeats an expression-end heuristic.
    // The division shadow can hide the suffix in a string, but the regexp
    // interpretation must still check it before Oxc sees the source.
    let hidden = format!("label: while (true) {{ break label\n/'/;{}0; // '\n}}", "!".repeat(257));
    let result = execute(&hidden, host.clone(), limits.clone(), cancel.clone()).await;
    assert_eq!(result.error.unwrap().kind, "limit");

    // Also keep the division path when a regexp would hide the recursive run.
    let hidden = format!("return 1 / {}1 / 2;", "!".repeat(257));
    let result = execute(&hidden, host.clone(), limits.clone(), cancel.clone()).await;
    assert_eq!(result.error.unwrap().kind, "limit");

    for source in ["return `${4 / 2}`;", "const x = /x/; return '`';"] {
        assert_eq!(run(source).await.error.unwrap().kind, "unsupported");
    }

    let initial = start_durable(
        "const re = /x/i; const unicode = RegExp('x', 'u'); const pattern = RegExp('(?<letter>[a-z])(?<digit>[0-9])?'); const named = 'x'.match(pattern); suspend(); const m = 'b42'.match('([0-9]+)'); return [re.test('X'), /y/.test('y'), 'aX'.search(re), '🌻x'.search(unicode), 'b42'.search('[0-9]+'), 'abc'.search(re), 'abc'.search(), m[0], m[1], m.index, m.input, 'abc'.match(re), 'abc'.match()[0], named.groups.letter, named.groups.digit === undefined, 'a1b'.replace(pattern, '$<digit>:$<letter>:$<absent>'), 'x'.replace(pattern, '$<broken$<')];",
        host.clone(), limits.clone(), cancel.clone(),
    ).await;
    let DurableOutcome::Suspended(snapshot) = initial else { panic!("expected suspension"); };
    let mut damaged: Value = serde_json::from_slice(&snapshot).unwrap();
    let capture = damaged["heap"]["regex"]["matches"].as_object_mut().unwrap().values_mut()
        .find(|entry| entry["groups"].get("letter").is_some()).expect("saved named capture");
    capture["groups"]["letter"] = json!([0, 1000]);
    assert!(validate_checkpoint(&serde_json::to_vec(&damaged).unwrap(), &host.catalog(), &limits).is_err());
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &snapshot, &Value::Null, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("unexpected second suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([true, true, 1, 2, 1, -1, 0, "42", "42", 1, "b42", null, "", "x", true, "1:a:b", "$<broken$<"]));

    const INDICES: &str = include_str!("fixtures/regex_indices.js");
    let expected = json!([true, "du", [2, 3], [2, 3], true, true, true, "uy", -1, 2, true, 3, true, "ab", 2,
        1, 2, ["x", "x"], 0, "<1><2>", "|🌻|", null]);
    compare_reference("regex_indices.js", &expected);
    let result = run(INDICES).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
    let DurableOutcome::Suspended(snapshot) = start_durable(
        &INDICES.replace("/* CHECKPOINT */", "suspend() ??"), host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("expected indices suspension"); };
    let mut damaged: Value = serde_json::from_slice(&snapshot).unwrap();
    let indexed = damaged["heap"]["regex"]["matches"].as_object_mut().unwrap().values_mut()
        .find(|entry| entry.get("indices").is_some()).expect("saved capture indices");
    indexed["indices"][0] = json!([1, 5]); // Byte one is inside the astral scalar.
    assert!(validate_checkpoint(&serde_json::to_vec(&damaged).unwrap(), &host.catalog(), &limits).is_err());
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &snapshot, &Value::Null, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("unexpected second suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);

    const ALL: &str = include_str!("fixtures/regex_match_all.js");
    let expected = json!(["x1", 2, [[4, "x", [5, 6]], [6, "x", [7, 8]]], true, 0, true, [0, 2]]);
    compare_reference("regex_match_all.js", &expected);
    let result = run(ALL).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
    let DurableOutcome::Suspended(snapshot) = start_durable(
        &ALL.replace("// CHECKPOINT", "suspend();"), host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("expected match cursor suspension"); };
    let mut damaged: Value = serde_json::from_slice(&snapshot).unwrap();
    damaged["heap"]["collection_iterators"][0]["position"] = json!(1);
    assert!(validate_checkpoint(&serde_json::to_vec(&damaged).unwrap(), &host.catalog(), &limits).is_err());
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &snapshot, &Value::Null, host, limits, cancel,
    ).await else { panic!("unexpected match cursor suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
    println!("Regex literals, capture indices, and durable match cursors passed");
}

fn compare_reference(name: &str, expected: &Value) {
    if let Some(reference) = std::env::args_os().nth(1) {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures").join(name);
        let output = std::process::Command::new(reference).arg(fixture).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let data = stdout.lines().find_map(|line| line.strip_prefix("ok: "))
            .unwrap_or_else(|| panic!("PsychoScript did not return a value: {stdout}"));
        assert_eq!(&serde_json::from_str::<Value>(data).unwrap(), expected);
    }
}