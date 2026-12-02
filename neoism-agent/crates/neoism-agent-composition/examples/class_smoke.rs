use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![]
    }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected host call")
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let source = include_str!("fixtures/reference_classes.js");
    let expected = json!([2, 7, 10, true, 25, true, true, true, 42, true, false, 2, true, true, true]);
    let runner = std::env::args_os().nth(1).expect("PsychoScript 0.1.3 runner");
    let out = std::process::Command::new(&runner)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_classes.js"))
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let data = text.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&text);
    assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let stop = || Arc::new(false.into());
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let DurableOutcome::Finished(r) = start_durable(source, host.clone(), limits.clone(), stop()).await else {
        panic!("unexpected pause")
    };
    assert_eq!(r.value, expected, "{:?}", r.error);
    let source="let hits=0; class C {constructor(n){hits++; const k=suspend(); this.n=n+k;} add(){hits++; const v=suspend(); this.n+=v; return this.n;}} const c=new C(10); return [c.add(),hits,c.n];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), stop()).await;
    for v in [2, 4] {
        let bytes = match outcome {
            DurableOutcome::Suspended(b) => b,
            DurableOutcome::Finished(r) => panic!("missing pause: {r:?}"),
        };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        // Exercise the base-only snapshot layout predating seeded initializer closures.
        let mut legacy = saved.clone();
        for scope in legacy["heap"]["envs"].as_array_mut().unwrap() {
            scope["vars"].as_object_mut().unwrap().retain(|k, _| !k.starts_with("#init:") && !k.starts_with("#fields:"));
        }
        let legacy = serde_json::to_vec(&legacy).unwrap();
        validate_checkpoint(&legacy, &[], &limits).unwrap();
        let mut forged = saved.clone();
        forged["heap"]["instances"] = json!({});
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
        let mut forged = saved;
        let scope =
            forged["heap"]["envs"].as_array_mut().unwrap().iter_mut().find(|e| e["vars"].get("#new:C").is_some()).unwrap();
        let method = scope["vars"].as_object_mut().unwrap().iter_mut().find(|(k, _)| k.starts_with("#method:")).unwrap().1;
        method[0] = json!({"Tool":"forged"});
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
        outcome = resume_durable_with_value(&legacy, &json!(v), host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("replayed") };
    assert_eq!(r.value, json!([16, 2, 16]), "{:?}", r.error);
    let source = include_str!("fixtures/reference_extends.js");
    let out = std::process::Command::new(&runner)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_extends.js"))
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&text)).unwrap();
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let DurableOutcome::Finished(r) = start_durable(source, host.clone(), limits.clone(), stop()).await else {
        panic!("unexpected pause")
    };
    assert_eq!(r.value, expected, "{:?}", r.error);
    let source="let hits=0; class A {constructor(n){hits++; const k=suspend(); this.x=k+n;} read(){hits++; const k=suspend();return this.x+k;}} class B extends A {field=this.x+suspend();constructor(x){super(x+1);hits++;} read(){return super.read()+this.field;}} let b=new B(2);return [b.read(),hits,b instanceof A,b instanceof B];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), stop()).await;
    for v in [4, 1, 6] {
        let bytes = match outcome {
            DurableOutcome::Suspended(b) => b,
            DurableOutcome::Finished(r) => panic!("missing derived pause: {r:?}"),
        };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
        let mut shadow = forged.clone();
        let fake =
            shadow["heap"]["envs"][0]["vars"].as_object().unwrap().keys().find(|k| k.starts_with("#init:")).unwrap().clone();
        shadow["heap"]["envs"][1]["vars"][fake] = json!([{"Tool":"forged"},true]);
        assert!(validate_checkpoint(&serde_json::to_vec(&shadow).unwrap(), &[], &limits).is_err());
        let slot = forged["heap"]["envs"][0]["vars"]
            .as_object_mut()
            .unwrap()
            .iter_mut()
            .find(|(k, _)| k.starts_with("#parent:"))
            .unwrap()
            .1;
        slot[0] = json!({"Tool":"forged"});
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
        outcome = resume_durable_with_value(&bytes, &json!(v), host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("derived replay") };
    assert_eq!(r.value, json!([21, 3, true, true]), "{:?}", r.error);
    for source in [
        "class X extends Object {}",
        "class A{} class B extends A {f(){return super.constructor();}}",
        "class A{} class B extends A {constructor(){this.x=1;super();}}",
        "class A{} {let A=Object;class B extends A {}}",
        "return {} instanceof Object;",
    ] {
        assert!(!execute(source, host.clone(), limits.clone(), stop()).await.ok, "{source}");
    }
    for source in [
        "class C {} return C.prototype;",
        "class C {} const c=new C(); return c['__'+'proto__'];",
        "class C {} const c=new C(); return c['con'+'structor'];",
    ] {
        assert!(!execute(source, host.clone(), limits.clone(), stop()).await.ok, "{source}");
    }
    let source = include_str!("fixtures/reference_class_forms.js");
    let out = std::process::Command::new(runner)
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/reference_class_forms.js"))
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let expected: Value = serde_json::from_str(text.lines().find_map(|s| s.strip_prefix("ok: ")).expect(&text)).unwrap();
    let r = execute(source, host.clone(), limits.clone(), stop()).await;
    assert_eq!(r.value, expected, "{:?}", r.error);
    let DurableOutcome::Finished(r) = start_durable(source, host.clone(), limits.clone(), stop()).await else {
        panic!("unexpected pause")
    };
    assert_eq!(r.value, expected, "{:?}", r.error);
    let source="let hits=0;class A{constructor(n){hits++;this.n=n+suspend();}get v(){hits++;const x=suspend();return this.n+x;}set v(k){hits++;this.n=k+suspend();}}const B=class extends A{constructor(n){if(n)super(n);else return {};}};let alias=B;const b=new alias(3);b.v=4;return [b.v,hits,b instanceof A];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), stop()).await;
    for v in [1, 2, 3] {
        let bytes = match outcome {
            DurableOutcome::Suspended(b) => b,
            DurableOutcome::Finished(r) => panic!("missing form pause: {r:?}"),
        };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        let saved: Value = serde_json::from_slice(&bytes).unwrap();
        let mut forged = saved.clone();
        let scope = forged["heap"]["envs"].as_array_mut().unwrap().iter_mut().find(|e| e["vars"].get("#super").is_some()).unwrap();
        scope["vars"]["#super"][0] = json!({"Tool":"forged"});
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
        let mut forged = saved;
        forged["heap"]["prototypes"] = json!({});
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
        outcome = resume_durable_with_value(&bytes, &json!(v), host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("replayed class form") };
    assert_eq!(r.value, json!([9, 3, true]), "{:?}", r.error);
    let source="let calls=0;const key='s';class A{static n=3;static get [key](){calls++;const x=suspend();return this.n+x;}static set [key](v){calls++;this.n=v+suspend();}}class B extends A{} B.s+=1; return [A.n,B.n,calls];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), stop()).await;
    for v in [2, 4] {
        let bytes = match outcome {
            DurableOutcome::Suspended(b) => b,
            DurableOutcome::Finished(r) => panic!("missing static accessor pause: {r:?}"),
        };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
        let vars = forged["heap"]["envs"][0]["vars"].as_object_mut().unwrap();
        let slot = vars.iter_mut().find(|(k, _)| k.starts_with("#key:")).unwrap().1;
        slot[0] = json!({"Str":"__proto__"});
        assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
        outcome = resume_durable_with_value(&bytes, &json!(v), host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("replayed static accessor") };
    assert_eq!(r.value, json!([3, 10, 2]), "{:?}", r.error);
    let source="let hits=0;function key(){hits++;return suspend();}class C{[key()](){return this.n;}static value=suspend();n=2;}return [new C().read(),C.value,hits];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), stop()).await;
    for v in [json!("read"), json!(8)] {
        let bytes = match outcome {
            DurableOutcome::Suspended(b) => b,
            DurableOutcome::Finished(r) => panic!("missing definition pause: {r:?}"),
        };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        outcome = resume_durable_with_value(&bytes, &v, host.clone(), limits.clone(), stop()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("replayed definition") };
    assert_eq!(r.value, json!([2, 8, 1]), "{:?}", r.error);
    for source in
        ["let k='__proto__';class A{[k](){}}", "const box={C:()=>9};new box.C();", "class A{#x=2}", "class A{static {this.x=2}}"]
    {
        assert!(!execute(source, host.clone(), limits.clone(), stop()).await.ok, "{source}");
    }
    println!("Class differentials, checkpoint resumes and negative checks passed");
}