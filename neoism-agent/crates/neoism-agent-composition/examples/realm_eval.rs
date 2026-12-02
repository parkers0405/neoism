//! Data-only differential adapter: evaluate one fixture from stdin in a fresh VM.
use futures::future::BoxFuture;
use neoism_agent_composition::{execute, Limits, ToolDescriptor, ToolHost};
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
    let result = execute(&source, Arc::new(Empty), Limits::default(), Arc::new(AtomicBool::new(false))).await;
    if !result.ok { eprintln!("{:?}", result.error); std::process::exit(1); }
    println!("{}", result.value);
}