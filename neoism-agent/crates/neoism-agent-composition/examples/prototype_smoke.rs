use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json,Value};
use std::sync::{Arc,atomic::AtomicBool};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self,_:String,_:Value,_:Arc<AtomicBool>) -> BoxFuture<'static,Result<Value,String>> { panic!("unexpected host call") }
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    let source = include_str!("fixtures/reference_prototype.js");
    let oracle = std::process::Command::new(std::env::args_os().nth(1).unwrap()).arg(concat!(env!("CARGO_MANIFEST_DIR"),"/examples/fixtures/reference_prototype.js")).output().unwrap();
    let stdout = String::from_utf8(oracle.stdout).unwrap();
    let expected:Value = serde_json::from_str(stdout.lines().find_map(|s|s.strip_prefix("ok: ")).expect(&stdout)).unwrap();
    let host=Arc::new(NoHost); let limits=Limits::default(); let stop=|| Arc::new(false.into());
    let r=execute(source,host.clone(),limits.clone(),stop()).await;
    assert_eq!(r.value,expected,"{:?}",r.error);
    let paused=source.replace("this.n = v;","suspend(); this.n = v;");
    let DurableOutcome::Suspended(bytes)=start_durable(&paused,host.clone(),limits.clone(),stop()).await else {panic!("expected inherited setter pause")};
    validate_checkpoint(&bytes,&[],&limits).unwrap();
    for tamper in 0..4 {
        let mut cp:Value=serde_json::from_slice(&bytes).unwrap();
        let links=cp["heap"]["prototypes"].as_object_mut().unwrap();
        let (k,parent)=links.iter_mut().next().unwrap(); let p=parent.as_u64().unwrap() as usize;
        match tamper {
            0=>*parent=json!(k.parse::<usize>().unwrap()),
            1=>cp["heap"]["objects"][p]["read"]=json!({"Builtin":"Object"}),
            2=>cp["heap"]["objects"][p]["read"]["Function"][0]["params"]=json!(["unexpected"]),
            _=>cp["heap"]["prototypes"]=json!({}),
        }
        assert!(validate_checkpoint(&serde_json::to_vec(&cp).unwrap(),&[],&limits).is_err());
    }
    let DurableOutcome::Finished(r)=resume_durable_with_value(&bytes,&Value::Null,host,limits,stop()).await else {panic!()};
    assert_eq!(r.value,expected,"{:?}",r.error);
    println!("Prototype ordinary/durable differential passed: {expected}");
}