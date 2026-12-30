use futures::future::BoxFuture;
use neoism_agent_composition::*;
use serde_json::{json, Value};
use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst}, Arc};

struct Host { visible: bool, permitted: bool, calls: AtomicUsize }
impl Host {
    fn new(visible: bool, permitted: bool) -> Arc<Self> {
        Arc::new(Self { visible, permitted, calls: AtomicUsize::new(0) })
    }
}
impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        self.visible.then(|| ToolDescriptor { path: "demo.read".into(), description: String::new(), signature: String::new() }).into_iter().collect()
    }
    fn call(&self, path: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!(path, "demo.read");
        self.calls.fetch_add(1, SeqCst);
        let permitted = self.permitted;
        Box::pin(async move { if permitted { Ok(json!(42)) } else { Err("not permitted".into()) } })
    }
}

#[tokio::main(flavor="current_thread")]
async fn main() {
    let limits = Limits::default();
    let code = "if (input) { suspend(); } return await tools.demo.read({});";
    let p = compile(code, &limits).unwrap();
    let yes = Host::new(true, true);
    let hidden = Host::new(false, false);
    let denied = Host::new(true, false);
    let stop = || Arc::new(AtomicBool::new(false));
    let pause = PauseHandle::default();
    let input = Value::Bool(false);
    let result = p.execute(Some(&input), yes.clone(), limits.clone(), stop()).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!(42));
    assert!(!p.clone().execute(Some(&input), hidden.clone(), limits.clone(), stop()).await.ok);
    assert_eq!(hidden.calls.load(SeqCst), 0);
    let invalid = compile("await tools.demo.read({}); return ''?.push(1);", &limits).unwrap();
    let rejected = invalid.execute(None, yes.clone(), limits.clone(), stop()).await;
    assert_eq!(rejected.error.unwrap().kind, "unsupported");
    assert!(rejected.tool_calls.is_empty());
    for tight in [Limits { max_calls: 0, ..limits.clone() }, Limits { max_source_bytes: 1, ..limits.clone() }, Limits { max_steps: Some(1), ..limits.clone() }, Limits { max_depth: 2, ..limits.clone() }] {
        assert_eq!(p.execute(Some(&input), yes.clone(), tight, stop()).await.error.unwrap().kind, "limit");
    }
    assert_eq!(yes.calls.load(SeqCst), 1);
    let DurableOutcome::Suspended(cp) = p.start_durable(Some(&Value::Bool(true)), yes.clone(), limits.clone(), stop(), &pause).await else { panic!("expected suspension") };
    let other = compile(&format!("{code} "), &limits).unwrap();
    let mut wrong_revision: Value = serde_json::from_slice(&cp).unwrap();
    wrong_revision["program_revision"] = json!(0);
    let wrong_revision = serde_json::to_vec(&wrong_revision).unwrap();
    for (program, bytes, host, budget) in [(&other, &cp, yes.clone(), limits.clone()), (&p, &wrong_revision, yes.clone(), limits.clone()), (&p, &cp, hidden.clone(), limits.clone()), (&p, &cp, yes.clone(), Limits { max_calls: 0, ..limits.clone() })] {
        let DurableOutcome::Finished(r) = program.resume_durable(bytes, &Value::Null, host, budget, stop(), &pause).await else { panic!() };
        assert_eq!(r.error.unwrap().kind, "checkpoint");
    }
    assert_eq!(yes.calls.load(SeqCst), 1);
    assert_eq!(hidden.calls.load(SeqCst), 0);
    // Identical catalog, different live permission: only the restoring host is consulted.
    let DurableOutcome::Finished(r) = p.resume_durable(&cp, &Value::Null, denied.clone(), limits.clone(), stop(), &pause).await else { panic!() };
    assert!(!r.ok);
    assert_eq!(denied.calls.load(SeqCst), 1);
    assert_eq!(yes.calls.load(SeqCst), 1);

    // A separately compiled handle for the same source can restore a source-API run.
    let DurableOutcome::Suspended(cp) = start_durable_with_input(code, Some(&Value::Bool(true)), yes.clone(), limits.clone(), stop(), &pause).await else { panic!() };
    let fresh = compile(code, &limits).unwrap();
    let DurableOutcome::Finished(r) = fresh.resume_durable(&cp, &Value::Null, yes.clone(), limits, stop(), &pause).await else { panic!() };
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.value, json!(42));
    assert_eq!(yes.calls.load(SeqCst), 2);
}