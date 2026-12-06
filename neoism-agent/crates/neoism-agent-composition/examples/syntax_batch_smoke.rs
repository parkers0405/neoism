use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::Value;
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { vec![] }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value,String>> { panic!("unexpected host call") }
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    let src = include_str!("fixtures/reference_syntax.js");
    let oracle = std::process::Command::new(std::env::args_os().nth(1).expect("reference runner"))
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_syntax.js")).output().unwrap();
    let text = String::from_utf8(oracle.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.trim().strip_prefix("ok: ").expect(&text)).unwrap();
    let host = Arc::new(NoHost); let limits = Limits::default(); let stop = || Arc::new(false.into());
    let r = execute(src,host.clone(),limits.clone(),stop()).await;
    assert_eq!(r.value,expected,"{:?}",r.error);
    let mut outcome = start_durable(&src.replace("/*pause*/","suspend();"),host.clone(),limits.clone(),stop()).await;
    for _ in 0..6 {
        let bytes = match outcome { DurableOutcome::Suspended(b)=>b, DurableOutcome::Finished(r)=>panic!("expected pause: {r:?}") };
        validate_checkpoint(&bytes,&[],&limits).unwrap();
        let mut saved: Value = serde_json::from_slice(&bytes).unwrap();
        if let Some(sites) = saved["heap"]["template_sites"].as_object_mut() {
            *sites.values_mut().next().unwrap() = Value::from(u64::MAX);
            assert!(validate_checkpoint(&serde_json::to_vec(&saved).unwrap(),&[],&limits).is_err());
        }
        outcome = resume_durable_with_value(&bytes,&Value::Null,host.clone(),limits.clone(),stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else {panic!("repeated marker")};
    assert_eq!(r.value,expected,"{:?}",r.error);
    for (src, expected) in [
        ("function tag(p){let d=Object.getOwnPropertyDescriptor(p,'raw');return [p[0]===undefined,d.value[0],d.enumerable,d.writable,d.configurable,Object.isFrozen(p)]}return tag`\\xZZ`", serde_json::json!([true,"\\xZZ",false,false,false,false])),
        ("async function f(){await using p=Promise.resolve(3);return [p===3,await p]}return await f()",serde_json::json!([false,3])),
        ("let fs=[];for(var x of [1,2])fs.push(()=>x);return [fs[0](),x]",serde_json::json!([2,2])),
    ] {
        let r = execute(src,host.clone(),limits.clone(),stop()).await;
        assert_eq!(r.value,expected,"{src}: {:?}",r.error);
    }
    for src in ["using a=null;return a", "var tools=1;return tools", "const k='__proto__';return {get [k](){return 1}}"] {
        assert!(execute(src,host.clone(),limits.clone(),stop()).await.error.is_some(),"{src}");
    }
    println!("Syntax differential, six resumes, forged site and boundary checks passed");
}