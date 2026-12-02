use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint,
    DurableOutcome, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct Empty;
impl ToolHost for Empty {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![]
    }
    fn call(
        &self,
        _: String,
        _: Value,
        _: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected capability call")
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(Empty);
    let limits = Limits::default();
    let stop = || Arc::new(false.into());
    let src = include_str!("fixtures/reference_descriptors.js");
    let stdout = std::process::Command::new(std::env::args_os().nth(1).unwrap())
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/fixtures/reference_descriptors.js"
        ))
        .output()
        .unwrap()
        .stdout;
    let stdout = String::from_utf8(stdout).unwrap();
    let oracle: Value = serde_json::from_str(
        stdout
            .lines()
            .find_map(|s| s.strip_prefix("ok: "))
            .expect(&stdout),
    )
    .unwrap();
    let r = execute(src, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, oracle, "{:?}", r.error);
    let src = src.replace("// restart here", "suspend();");
    let DurableOutcome::Suspended(bytes) =
        start_durable(&src, host.clone(), limits.clone(), stop()).await
    else {
        panic!("expected suspend")
    };
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    for invalid in ["missing", "id", "budget"] {
        let mut snap: Value = serde_json::from_slice(&bytes).unwrap();
        match invalid {
            "missing" => {
                snap["heap"].as_object_mut().unwrap().remove("attributes");
            }
            "id" => {
                snap["heap"]["attributes"]["99999"] =
                    json!({"x":{"enumerable":false,"writable":true,"configurable":true}})
            }
            _ => snap["heap"]["allocated"] = json!(0),
        };
        assert!(
            validate_checkpoint(&serde_json::to_vec(&snap).unwrap(), &[], &limits)
                .is_err()
        );
    }
    let DurableOutcome::Finished(r) = resume_durable_with_value(
        &bytes,
        &Value::Null,
        host.clone(),
        limits.clone(),
        stop(),
    )
    .await
    else {
        panic!()
    };
    assert_eq!(r.value, oracle, "{:?}", r.error);
    for src in [
        "return Object.defineProperty({},'hidden',{value:1});",
        "return Object.getOwnPropertyDescriptor(tools,'x');",
        "return Object.getOwnPropertyDescriptor({},'constructor');",
    ] {
        assert!(!execute(src, host.clone(), limits.clone(), stop()).await.ok);
    }
    println!("Descriptor differential, checkpoint, budget and boundary checks passed");
}