use futures::future::BoxFuture;
use neoism_agent_composition::{execute, resume_durable_with_value, start_durable, validate_checkpoint,
    DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }
    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("unexpected host dispatch")
    }
}
fn cancel() -> Arc<AtomicBool> { Arc::new(false.into()) }

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoHost);
    let limits = Limits::default();
    let source = include_str!("fixtures/getter_smoke.js");
    let expected = json!([8,12,2,true,5,6,1,"undefined",true,5,5,5,5,3,3,"grsgsgsggrs"]);
    if let Some(reference) = std::env::args_os().nth(1) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/fixtures/getter_smoke.js");
        let output = std::process::Command::new(reference).arg(path).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "{text}");
        let data = text.lines().find_map(|line| line.strip_prefix("ok: ")).expect(&text);
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
    }
    let result = execute(source, host.clone(), limits.clone(), cancel()).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);
    let source = "let count=0; const o={ n:10, get x(){ count++; const y=suspend(); return this.n+y; } }; return [o.x,count];";
    let outcome = start_durable(source, host.clone(), limits.clone(), cancel()).await;
    let bytes = match outcome { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("{r:?}") };
    validate_checkpoint(&bytes, &[], &limits).unwrap();
    let mut forged: Value = serde_json::from_slice(&bytes).unwrap();
    let id = forged["heap"]["getters"].as_object().unwrap().keys().next().unwrap().parse::<usize>().unwrap();
    let mut altered = forged.clone();
    altered["heap"]["objects"][id]["x"]["Function"][0]["body"] = json!([]);
    assert!(validate_checkpoint(&serde_json::to_vec(&altered).unwrap(), &[], &limits).is_err());
    forged["heap"]["objects"][id]["x"] = json!({"Tool":"not.allowed"});
    assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
    let result = resume_durable_with_value(&bytes, &json!(7), host.clone(), limits.clone(), cancel()).await;
    let DurableOutcome::Finished(r) = result else { panic!("getter replayed") };
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.value, json!([17,1]));
    let source = "let calls=0; const o={ get x(){ calls++; suspend(); throw 'after'; } }; try { o.x; } catch(e){ return [calls,e.value]; }";
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel()).await else { panic!("expected pause before throw") };
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await else { panic!("replayed throwing getter") };
    assert_eq!(r.value, json!([1,"after"]), "{:?}", r.error);
    // The LHS is captured before the RHS changes both the receiver variable and
    // the key. Pause once in the RHS and twice inside the same setter call.
    let source = r#"
        let calls=0, rhsCalls=0;
        const old={ stored:null, get x(){return this.stored;}, set x(v){calls++; suspend(); this.stored=v; suspend(); return 42;} };
        const rhs={n:8}, other={}; let base=old, key='x';
        function rhsValue(){rhsCalls++; base=other; key='bad'; suspend(); return rhs;}
        const answer=base[key]=rhsValue();
        return [answer===rhs,old.x===rhs,calls,rhsCalls,typeof other.bad];
    "#;
    let mut outcome = start_durable(source, host.clone(), limits.clone(), cancel()).await;
    for turn in 0..3 {
        let bytes = match outcome { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("missing pause {turn}: {r:?}") };
        validate_checkpoint(&bytes, &[], &limits).unwrap();
        if turn == 1 {
            let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
            let id = snapshot["heap"]["getters"].as_object().unwrap().keys().next().unwrap().parse::<usize>().unwrap();
            for replacement in [json!([]),json!({"Tool":"forged"})] {
                let mut forged = snapshot.clone();
                forged["heap"]["objects"][id]["x"]["SetterSlot"]["set"][0]["body"] = replacement;
                assert!(validate_checkpoint(&serde_json::to_vec(&forged).unwrap(), &[], &limits).is_err());
            }
        }
        outcome = resume_durable_with_value(&bytes, &Value::Null, host.clone(), limits.clone(), cancel()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("setter replayed") };
    assert_eq!(r.value,json!([true,true,1,1,"undefined"]),"{:?}",r.error);
    let source = "let n=0; const o={set x(v){n++; suspend(); throw v;}}; try{o.x=9;}catch(e){return [n,e.value];}";
    let DurableOutcome::Suspended(bytes) = start_durable(source,host.clone(),limits.clone(),cancel()).await else { panic!("missing setter pause") };
    let DurableOutcome::Finished(r) = resume_durable_with_value(&bytes,&Value::Null,host.clone(),limits.clone(),cancel()).await else { panic!("setter replayed") };
    assert_eq!(r.value,json!([1,9]),"{:?}",r.error);
    // Capture a nested receiver and its key before the getter changes both.
    // Postfix returns the old numeric value, not the value sent to the setter.
    let source = r#"
        let trace='', key='v';
        const old={n:2, get v(){trace+='g'; key='bad'; suspend(); return this.n;},
            set v(x){trace+='s'; suspend(); this.n=x; return 100;}};
        const other={}; let sel=old;
        const holder={get obj(){trace+='b'; return sel;}};
        function rhs(){trace+='r'; sel=other; suspend(); return 3;}
        const sum=holder.obj[key]+=rhs();
        sel=old;
        function nextKey(){trace+='k'; suspend(); return 'v';}
        const post=holder.obj[nextKey()]++;
        const pre=--old.v;
        return [sum,post,pre,old.n,typeof other.bad,trace];
    "#;
    let mut outcome = start_durable(source,host.clone(),limits.clone(),cancel()).await;
    for turn in 0..8 {
        let bytes = match outcome { DurableOutcome::Suspended(b) => b, DurableOutcome::Finished(r) => panic!("missing compound/update pause {turn}: {r:?}") };
        validate_checkpoint(&bytes,&[],&limits).unwrap();
        outcome = resume_durable_with_value(&bytes,&Value::Null,host.clone(),limits.clone(),cancel()).await;
    }
    let DurableOutcome::Finished(r) = outcome else { panic!("repeated compound/update phase") };
    assert_eq!(r.value,json!([5,5,5,5,"undefined","bgrsbkgsgs"]),"{:?}",r.error);
    let source = r#"
        let trace='';
        const o={get x(){trace+='g';throw 1;},set x(v){trace+='s';}};
        const p={get x(){trace+='p';return 2;},set x(v){trace+='s';throw 3;}};
        function rhs(){trace+='r';throw 2;}
        try{o.x+=rhs();}catch(e){trace+=e.value;}
        try{p.x*=rhs();}catch(e){trace+=e.value;}
        try{p.x++;}catch(e){trace+=e.value;}
        return trace;
    "#;
    let r = execute(source,host.clone(),limits.clone(),cancel()).await;
    assert_eq!(r.value,json!("g1pr2ps3"),"{:?}",r.error);
    let fatal = "const o={get x(){while(true){}},set x(v){}}; try{o.x++;}catch(e){return 'caught';}";
    let tight = Limits { max_steps: 1000, ..limits.clone() };
    let DurableOutcome::Finished(r) = start_durable(fatal,host.clone(),tight,cancel()).await else {panic!("unexpected pause")};
    assert_eq!(r.error.unwrap().kind,"limit");
    for source in ["const o={set x(v){}}; return [o];", "const o={set then(v){}}; Promise.resolve(o); return 1;", "const o={set x(v){}}; return {...o};"] {
        assert!(!execute(source, host.clone(), limits.clone(), cancel()).await.ok, "{source}");
    }
    for expr in ["[o]", "({...o})", "Object.values(o)", "o['constructor']", "(Promise.resolve(o), 1)"] {
        let source = format!("const o={{ get then() {{return 1;}} }}; return {expr};");
        assert!(!execute(&source, host.clone(), limits.clone(), cancel()).await.ok, "{expr}");
    }
    println!("getter smoke passed");
}