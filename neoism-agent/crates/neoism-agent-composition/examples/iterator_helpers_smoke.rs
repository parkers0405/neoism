use neoism_agent_composition::*;
use futures::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool,Arc};
struct Host;
impl ToolHost for Host {
    fn catalog(&self)->Vec<ToolDescriptor>{vec![]}
    fn call(&self,_:String,_:Value,_:Arc<AtomicBool>)->BoxFuture<'static,Result<Value,String>>{panic!("unexpected call")}
}
#[tokio::main(flavor="current_thread")]
async fn main(){
    let js=include_str!("fixtures/iterator_helpers.js");
    let output=std::process::Command::new(std::env::args_os().nth(1).expect("reference runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"),"/examples/fixtures/iterator_helpers.js")).output().unwrap();
    let text=String::from_utf8(output.stdout).unwrap();
    let expected=json!([true,true,"",1,[3],"p1m0p2m1cr",2,16,"0a1🌻",false,true,true,true,true,true]);
    assert_eq!(serde_json::from_str::<Value>(text.trim().strip_prefix("ok: ").expect(&text)).unwrap(),expected);
    let stop=||Arc::new(AtomicBool::new(false));
    let r=execute(js,Arc::new(Host),Limits::default(),stop()).await;
    assert_eq!(r.value,expected,"{:?}",r.error);
    let mut run=start_durable(&js.replace("/*pause*/","suspend();"),Arc::new(Host),Limits::default(),stop()).await;
    for _ in 0..2 {
        let bytes = match run { DurableOutcome::Suspended(bytes) => bytes, DurableOutcome::Finished(r) => panic!("missing mapper pause: {r:?}") };
        validate_checkpoint(&bytes,&[],&Limits::default()).unwrap();
        run=resume_durable_with_value(&bytes,&Value::Null,Arc::new(Host),Limits::default(),stop()).await;
    }
    let DurableOutcome::Finished(r)=run else {panic!("replayed callback")};
    assert_eq!(r.value,expected,"{:?}",r.error);
    println!("iterator helpers: differential and two validated mapper resumes passed");
}