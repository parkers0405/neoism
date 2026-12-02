use futures::future::BoxFuture;
use neoism_agent_composition::{execute, start_durable, resume_durable_with_value, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json,Value};
use std::sync::{Arc,atomic::AtomicBool};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self,_:String,_:Value,_:Arc<AtomicBool>) -> BoxFuture<'static,Result<Value,String>> { panic!("unexpected host call") }
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    let host=Arc::new(NoHost); let limits=Limits::default(); let stop=|| Arc::new(false.into());
    let r=execute(include_str!("fixtures/reference_console.js"),host.clone(),limits.clone(),stop()).await;
    assert!(r.ok,"{:?}",r.error);
    assert_eq!(r.logs,["outer","  default: 1","[debug]     a\n    b","  default: 1","[warn]   Count for 'missing' does not exist","[error]   Assertion failed: check 2","  first","  (index)\tn\tname\n  0\t1\tAda\n  1\t2\t","[error]   Trace: done","[warn] w","[error] e","i","l"]);
    let code="console.group(); console.count(); console.time(); suspend(); console.count(); console.time(); console.timeLog(undefined,'ok'); console.timeEnd(); console.timeEnd();";
    let DurableOutcome::Suspended(bytes)=start_durable(code,host.clone(),limits.clone(),stop()).await else {panic!("expected pause")};
    validate_checkpoint(&bytes,&[],&limits).unwrap();
    for (key,value) in [("groups",json!(33)),("timers",json!({"default":u64::MAX})),("counts",json!({"a".repeat(129):1}))] {
        let mut cp:Value=serde_json::from_slice(&bytes).unwrap(); cp["heap"]["console"][key]=value;
        assert!(validate_checkpoint(&serde_json::to_vec(&cp).unwrap(),&[],&limits).is_err());
    }
    let DurableOutcome::Finished(r)=resume_durable_with_value(&bytes,&Value::Null,host.clone(),limits.clone(),stop()).await else {panic!()};
    assert!(r.ok,"{:?}",r.error); assert_eq!(r.logs.len(),6);
    assert_eq!(&r.logs[..3],["  default: 1","  default: 2","[warn]   Label 'default' already exists for console.time()"]);
    assert!(r.logs[3].ends_with(" steps ok")); assert!(r.logs[4].ends_with(" steps"));
    assert_eq!(r.logs[5],"[warn]   No such label 'default' for console.timeEnd()");
    for code in ["for(let i=0;i<65;i++)console.time(i);", "for(let i=0;i<65;i++)console.count(i);", "for(let i=0;i<33;i++)console.group();", "console.time('🎉'.repeat(33));", "console.table(Array(129).fill(0));", "console.table([],Array(33).fill('x'));", "console.table([],['x'.repeat(129)]);"] {
        let r=execute(code,host.clone(),limits.clone(),stop()).await;
        assert_eq!(r.error.unwrap().message,"Console state or table limit exceeded","{code}");
    }
    let r=execute("console.group(); console.log('🎉🎉');",host,Limits{max_log_bytes:7,..limits},stop()).await;
    assert!(r.ok && r.truncated); assert_eq!(r.logs,["  🎉"]);
}