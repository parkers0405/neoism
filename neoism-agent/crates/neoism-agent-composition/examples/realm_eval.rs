//! Data-only differential adapter: evaluate one fixture from stdin in a fresh VM.
use futures::future::BoxFuture;
use neoism_agent_composition::{execute, start_durable, validate_checkpoint, resume_durable_with_value, DurableOutcome, ExecutionResult, Limits, ToolDescriptor, ToolHost};
use serde_json::Value;
use std::{io::{self, Read}, sync::{Arc, atomic::AtomicBool}};

struct Empty;
impl ToolHost for Empty {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("data fixture attempted a host call")
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut source = String::new();
    io::stdin().read_to_string(&mut source).unwrap();
    if std::env::args().nth(1).as_deref() == Some("--bench-loop") {
        let limits = Limits::default();
        let program = neoism_agent_composition::compile(&source, &limits).unwrap();
        let host = Arc::new(Empty);
        let mut samples = Vec::new();
        for i in 0..111 {
            let start = std::time::Instant::now();
            let result = program.execute(None, host.clone(), limits.clone(), Arc::new(AtomicBool::new(false))).await;
            let elapsed = start.elapsed();
            assert!(result.ok, "{:?}", result.error);
            assert_eq!(result.value, serde_json::json!(124750));
            if i >= 10 { samples.push(elapsed); }
        }
        samples.sort_unstable();
        println!("compiled loop median {:?} (p10 {:?}, p90 {:?})", samples[50], samples[10], samples[90]);
        return;
    }
    let result = if std::env::args().nth(1).as_deref() == Some("--byte-receivers") {
        checkpoint_receivers(&source).await
    } else { execute(&source, Arc::new(Empty), Limits::default(), Arc::new(AtomicBool::new(false))).await };
    if !result.ok { eprintln!("{:?}", result.error); std::process::exit(1); }
    println!("{}", result.value);
}

async fn checkpoint_receivers(source: &str) -> ExecutionResult {
    let source = format!("const encoderSentinel=new TextEncoder();\n{}", source.replace("/* checkpoint */", "suspend()"));
    let limits = Limits::default();
    let host = Arc::new(Empty);
    let cancel = || Arc::new(AtomicBool::new(false));
    let mut outcome = start_durable(&source, host.clone(), limits.clone(), cancel()).await;
    let mut pauses = 0;
    while let DurableOutcome::Suspended(saved) = outcome {
        validate_checkpoint(&saved, &[], &limits).unwrap();
        let mut bad: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(bad["heap"]["byte_codecs"][0], "Encoder");
        assert!(replace_pending_receiver(&mut bad), "no saved direct values method");
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &[], &limits).is_err());
        pauses += 1;
        outcome = resume_durable_with_value(&saved, &Value::Null, host.clone(), limits.clone(), cancel()).await;
    }
    let DurableOutcome::Finished(result) = outcome else { unreachable!() };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(pauses, 12);
    result
}

fn replace_pending_receiver(v: &mut Value) -> bool {
    if let Some(m) = v.get_mut("Method").and_then(Value::as_array_mut) {
        if m.len() == 2 && m[1] == "values" && m[0].get("ByteCodec").is_some() {
            m[0]["ByteCodec"] = 0.into();
            return true;
        }
    }
    match v {
        Value::Object(o) => o.values_mut().any(replace_pending_receiver),
        Value::Array(a) => a.iter_mut().any(replace_pending_receiver),
        _ => false,
    }
}