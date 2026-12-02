//! Standalone producer/validator for a real, empty-catalog suspension. Does not
//! modify the interpreter; can link an existing composition build in isolation.
use neoism_agent_composition::{start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::Value;
use std::{future::Future, pin::Pin, sync::{Arc, atomic::AtomicBool}};

struct NoTools;
impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> Pin<Box<dyn Future<Output=Result<Value,String>> + Send>> {
        panic!("empty catalog must not dispatch")
    }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, path] = &args[..] else { panic!("expected create|validate and snapshot path") };
    let limits = Limits::default();
    if mode == "create" {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let result = rt.block_on(start_durable("const value = 42; suspend(); return value;", Arc::new(NoTools), limits.clone(), Arc::new(AtomicBool::new(false))));
        let DurableOutcome::Suspended(bytes) = result else { panic!("not suspended") };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        std::fs::write(path, bytes).unwrap();
    } else {
        assert_eq!(mode, "validate");
        validate_checkpoint(&std::fs::read(path).unwrap(), &[], &limits).unwrap();
    }
}