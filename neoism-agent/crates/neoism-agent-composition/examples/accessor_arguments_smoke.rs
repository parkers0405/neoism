use futures::future::BoxFuture;
use neoism_agent_composition::{execute, start_durable, resume_durable_with_value, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::Value;
use std::sync::{Arc,atomic::AtomicBool};

struct Empty;
impl ToolHost for Empty {
    fn catalog(&self)->Vec<ToolDescriptor>{vec![]}
    fn call(&self,_:String,_:Value,_:Arc<AtomicBool>)->BoxFuture<'static,Result<Value,String>>{panic!("unexpected host call")}
}

#[tokio::main(flavor="current_thread")]
async fn main(){
    let host=Arc::new(Empty);let limits=Limits::default();let stop=||Arc::new(false.into());
    let source=include_str!("fixtures/accessor_arguments.js");
    let reference=std::process::Command::new(std::env::args_os().nth(1).expect("PsychoScript runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"),"/examples/fixtures/accessor_arguments.js")).output().unwrap();
    let text=String::from_utf8(reference.stdout).unwrap();
    let oracle:Value=serde_json::from_str(text.trim().strip_prefix("ok: ").expect(&text)).unwrap();
    let result=execute(source,host.clone(),limits.clone(),stop()).await;
    assert!(result.ok,"{:?}",result.error);assert_eq!(result.value,oracle);
    let source=["getter","setter","spread","arguments"].into_iter().fold(source.to_string(),|s,k|s.replace(&format!("/* {k} pause */"),"suspend();"));
    let mut out=start_durable(&source,host.clone(),limits.clone(),stop()).await;let mut n=0;
    loop {match out {
        DurableOutcome::Finished(r)=>{assert!(r.ok,"{:?}",r.error);assert_eq!(r.value,oracle);assert_eq!(n,5);break;},
        DurableOutcome::Suspended(bytes)=>{assert!(n<5);n+=1;validate_checkpoint(&bytes,&[],&limits).expect("invalid saved callback");
            let mut bad:Value=serde_json::from_slice(&bytes).unwrap();bad["heap"]["symbol_records"]=serde_json::json!({"0":9999999});assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(),&[],&limits).is_err());
            out=resume_durable_with_value(&bytes,&Value::Null,host.clone(),limits.clone(),stop()).await;}
    }}
    for src in ["return tools[Symbol.iterator];","return {get x(){return 1},...tools};","return Object.getOwnPropertyDescriptor(tools,Symbol.iterator);","return { get x(){return 1}, [Symbol.iterator]: tools };" ] {assert!(!execute(src,host.clone(),limits.clone(),stop()).await.ok,"{src}");}
    println!("Matched {oracle}; {n} validated resumes and capability denials passed");
}