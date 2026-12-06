//! Differential, durable and boundary checks for native wide element windows.
use futures::future::BoxFuture;
use neoism_agent_composition::*;
use serde_json::{json, Value};
use std::{
    process::Command,
    sync::{atomic::AtomicBool, Arc},
};

struct Host;
impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            path: "test.echo".into(),
            description: "fixture".into(),
            signature: "test.echo(arg)".into(),
        }]
    }
    fn call(
        &self,
        _: String,
        _: Value,
        _: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected host call")
    }
}
fn cancel() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}
fn expect(result: ExecutionResult, want: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(&result.value, want);
}

fn forge_method(value: &mut Value) -> bool {
    match value {
        Value::Object(o) => {
            if let Some(method) = o.get_mut("Method") {
                if method[1] == "fill" {
                    method[1] = json!("toHex"); // A valid Uint8Array method, invalid on this view.
                    return true;
                }
            }
            o.values_mut().any(forge_method)
        }
        Value::Array(a) => a.iter_mut().any(forge_method),
        _ => false,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let source = include_str!("fixtures/wide_arrays.js");
    let expected = json!([
        2,
        4,
        8,
        true,
        true,
        false,
        true,
        4,
        4,
        4,
        "00000201ffff010201020000",
        "3,4",
        [0, 258],
        [[1, 65535], [2, 513], [3, 513]],
        [0, 1],
        [16777216, 3],
        -1,
        "4294967295:2147483648",
        true,
        -1,
        3,
        4,
        "4294967295,1",
        "0102"
    ]);
    if let Some(reference) = std::env::args_os().nth(1) {
        let run = Command::new(reference)
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/examples/fixtures/wide_arrays.js"
            ))
            .output()
            .unwrap();
        assert!(run.status.success());
        let stdout = String::from_utf8(run.stdout).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(
                stdout.lines().find_map(|l| l.strip_prefix("ok: ")).unwrap()
            )
            .unwrap(),
            expected
        );
    }
    let host = Arc::new(Host);
    let limits = Limits::default();
    expect(
        execute(source, host.clone(), limits.clone(), cancel()).await,
        &expected,
    );
    let paused = source
        .replace("const f =", "const saved = sub.fill; const f =")
        .replace("const d =", "saved(513, 1); const d =")
        .replace(
            "(x,i) => x+i",
            "(x,i) => { if (i === 1) { suspend(); } return x+i; }",
        );
    let DurableOutcome::Suspended(checkpoint) =
        start_durable(&paused, host.clone(), limits.clone(), cancel()).await
    else {
        panic!("expected paused mapper")
    };
    validate_checkpoint(&checkpoint, &host.catalog(), &limits).unwrap();
    let mut bad_method: Value = serde_json::from_slice(&checkpoint).unwrap();
    assert!(forge_method(&mut bad_method["heap"]["envs"]));
    assert!(validate_checkpoint(&serde_json::to_vec(&bad_method).unwrap(), &host.catalog(), &limits).is_err());
    for (key, v) in [
        ("start", json!(1)),
        ("len", json!(7)),
        ("len", json!(14)),
        ("owner", json!(99999)),
        ("kind", json!("Int16Array")),
    ] {
        let mut bad: Value = serde_json::from_slice(&checkpoint).unwrap();
        let view = bad["heap"]["byte_codecs"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| e.get("WideView").is_some())
            .unwrap();
        view["WideView"][key] = v;
        assert!(validate_checkpoint(
            &serde_json::to_vec(&bad).unwrap(),
            &host.catalog(),
            &limits
        )
        .is_err());
    }
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &checkpoint,
        &Value::Null,
        host.clone(),
        limits.clone(),
        cancel(),
    )
    .await
    else {
        panic!("unexpected replay")
    };
    expect(result, &expected);
    for script in [
        "return {nested:Float32Array.of(1)};",
        "return JSON.stringify({nested:new Uint32Array(1)});",
        "return await tools.test.echo({nested:new Uint16Array(2)});",
    ] {
        let result = execute(script, host.clone(), limits.clone(), cancel()).await;
        assert!(!result.ok && result.tool_calls.is_empty(), "{result:?}");
    }
    println!("wide arrays: reference fixture, durable mapper, invalid windows, JSON boundaries passed");
}