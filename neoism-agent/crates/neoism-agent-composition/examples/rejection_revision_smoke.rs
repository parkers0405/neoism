//! Exercise identical pending faults and future throws across two checkpoint generations.
use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable, start_durable, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct Deny;
impl ToolHost for Deny {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor { path: "test.denied".into(), signature: "()".into(), description: String::new() }]
    }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async { Err("permission denied".into()) })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(Deny);
    let cancel = || Arc::new(AtomicBool::new(false));
    let limits = Limits::default();
    let source = "const x = {tag:9}; const p = Promise.reject(x); suspend();
        const record = (await Promise.allSettled([p]))[0]; suspend();
        const caught = await p.catch(e => e === x);
        let injected; function* g(){try {yield 1;}catch(e){yield e === x;}}
        const it=g(); it.next(); injected=it.throw(x).value;
        async function* ag(){try {yield 1;}catch(e){yield e === x;}}
        const ai=ag(); await ai.next(); const asyncInjected=(await ai.throw(x)).value;
        let awaited; try { await p; } catch(e) { awaited=e === x; }
        const u=(await Promise.allSettled([Promise.reject()]))[0];
        const denied = tools.test.denied({}); const d = await denied.catch(e => [e.kind,e.message]);
        return [caught,injected,asyncInjected,awaited,record.reason === x,record.value === x,
            Object.hasOwn(u,'reason') && u.reason === undefined,Object.hasOwn(u,'value'),d,(await Promise.allSettled([denied]))[0].reason];";
    let DurableOutcome::Suspended(bytes) = start_durable(source,host.clone(),limits.clone(),cancel()).await else { panic!("missing first pause") };
    for raw in [false,true] {
        let mut saved: Value = serde_json::from_slice(&bytes).unwrap();
        let format = saved["format"].as_str().unwrap();
        assert!(format.contains("+raw-reasons"));
        if !raw { saved["format"] = format.replace("+raw-reasons", "").into(); }
        let next = resume_durable(&serde_json::to_vec(&saved).unwrap(),host.clone(),limits.clone(),cancel()).await;
        let DurableOutcome::Suspended(second) = next else { panic!("missing second pause") };
        let saved: Value = serde_json::from_slice(&second).unwrap();
        assert_eq!(saved["format"].as_str().unwrap().contains("+raw-reasons"),raw);
        let DurableOutcome::Finished(r) = resume_durable(&second,host.clone(),limits.clone(),cancel()).await else { panic!() };
        assert!(r.ok,"{r:?}");
        assert_eq!(r.value,json!([raw,raw,raw,raw,raw,!raw,raw,!raw,["tool","permission denied"],"permission denied"]));
    }
    let r = execute("try { await Promise.reject(1).catch(() => {while(true){}}); } catch(e){return 1;}",host,Limits {max_steps: Some(2000),..limits},cancel()).await;
    assert_eq!(r.error.unwrap().kind,"limit");
}