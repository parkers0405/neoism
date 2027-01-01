//! `nice -n 15 cargo run --offline --locked --jobs 1 -p neoism-agent-composition --example url_smoke -- /tmp/neoism-psychoscript-reference-013/debug/examples/run`
use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, validate_checkpoint, DurableOutcome,
    ExecutionResult, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::{process::Command, sync::{atomic::AtomicBool, Arc}};

struct Host;

impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            path: "demo.echo".into(),
            description: "Local JSON fixture".into(),
            signature: "tools.demo.echo(value)".into(),
        }]
    }

    fn call(&self, path: String, value: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        assert_eq!(path, "demo.echo");
        assert_eq!(value, json!({"url": "https://example.org/"}));
        Box::pin(async move { Ok(value) })
    }
}

fn cancel() -> Arc<AtomicBool> { Arc::new(AtomicBool::new(false)) }

fn finished(outcome: DurableOutcome) -> ExecutionResult {
    let DurableOutcome::Finished(result) = outcome else { panic!("unexpected pause") };
    result
}

fn expect(result: ExecutionResult, expected: &Value) {
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(&result.value, expected);
}

async fn both(script: &str, limits: &Limits) -> [ExecutionResult; 2] {
    [execute(script, Arc::new(Host), limits.clone(), cancel()).await,
        finished(start_durable(script, Arc::new(Host), limits.clone(), cancel()).await)]
}

fn corrupt_value(value: &mut Value, tag: &str, replacement: &Value) -> bool {
    match value {
        Value::Object(object) if object.len() == 1 && object.contains_key(tag) => {
            object.insert(tag.into(), replacement.clone());
            true
        }
        Value::Object(object) => object.values_mut().any(|v| corrupt_value(v, tag, replacement)),
        Value::Array(array) => array.iter_mut().any(|v| corrupt_value(v, tag, replacement)),
        _ => false,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let limits = Limits::default();
    let script = include_str!("fixtures/url_smoke.js");
    let href = "https://user:p%40ss@xn--bcher-kva.example/caf%C3%A9?q=a%20b#new";
    let expected = json!({
        "components": [href, "https://xn--bcher-kva.example", "https:", "user", "p%40ss",
            "xn--bcher-kva.example", "xn--bcher-kva.example", "", "/caf%C3%A9", "?q=a%20b", "#new"],
        "other": ["http://[2001:db8::1]:8080/p?#", "[2001:db8::1]:8080", "[2001:db8::1]", "8080",
            "http://[2001:db8::1]:8080", "", "", "mailto:", "user@example.org", "", "null", "null", "https://example.org"],
        "statics": [true, false, false, null, "/a/42", "/a/undefined", "http://127.0.0.1/", null],
        "values": [href, href, "object", true, true, 5],
        "changed": ["https://a%20b:p%40ss@new.example:444/a%20b?x=2&y=3#c%20d", ["one", "1"], ["y", "3"],
            true, true, "z=4", "https://example.org/replaced?z=4"],
        "json": r#"["http://[2001:db8::1]:8080/p?#",{"url":"mailto:user@example.org"}]"#
    });
    for result in both(script, &limits).await { expect(result, &expected); }

    if let Some(reference) = std::env::args_os().nth(1) {
        let output = Command::new(reference)
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fixtures/url_smoke.js"))
            .output().expect("launch PsychoScript 0.1.3");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let data = stdout.lines().find_map(|line| line.strip_prefix("ok: "))
            .unwrap_or_else(|| panic!("PsychoScript did not return a value: {stdout}"));
        assert_eq!(serde_json::from_str::<Value>(data).unwrap(), expected);
        println!("Shared URL fixture: ordinary and durable SillyScript agree with PsychoScript 0.1.3");
    } else {
        println!("Shared URL fixture: both SillyScript modes passed (no reference runner supplied)");
    }

    let host = Arc::new(Host);
    let checkpoint = r#"
        const base = new URL('https://example.org/a/'), alias = base, toJSON = base.toJSON;
        const map = new Map([[base, new URL('../old', base)]]), promise = Promise.resolve(base);
        const params = base.searchParams;
        const [retained, newUrl] = [base, (base.search = 'k=' + suspend(), URL.parse('../new?x#y', base))];
        return [toJSON(), map.get(alias).href, base === alias, base === await promise,
            base === retained, base === new URL(base), newUrl.href, params.get('k')];
    "#;
    let DurableOutcome::Suspended(bytes) = start_durable(checkpoint, host.clone(), limits.clone(), cancel()).await else {
        panic!("checkpoint fixture did not suspend");
    };
    validate_checkpoint(&bytes, &host.catalog(), &limits).unwrap();
    for wrong in [json!("invalid"), json!("HTTPS://example.org"), json!("x".repeat(16385))] {
        let mut bad: Value = serde_json::from_slice(&bytes).unwrap();
        bad["heap"]["urls"][0] = wrong;
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    }
    let mut bad: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(corrupt_value(&mut bad["heap"], "Url", &json!(99999)));
    assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    for wrong in [json!([99999, "search"]), json!([0, "origin"])] {
        let mut bad: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(corrupt_value(&mut bad["frames"], "UrlProperty", &wrong));
        assert!(validate_checkpoint(&serde_json::to_vec(&bad).unwrap(), &host.catalog(), &limits).is_err());
    }
    expect(finished(resume_durable_with_value(&bytes, &json!("a b"), host, limits.clone(), cancel()).await),
        &json!(["https://example.org/a/?k=a%20b", "https://example.org/old", true, true, true, false, "https://example.org/new?x#y", "a b"]));

    for result in both("return await tools.demo.echo({url: new URL('https://example.org').toJSON()});", &limits).await {
        expect(result, &json!({"url": "https://example.org/"}));
    }
    for (script, kind) in [
        ("return new URL('https://example.org');", "type"),
        ("return {value: [URL.parse('https://example.org')]};", "type"),
        ("return await tools.demo.echo({url: new URL('https://example.org')});", "type"),
        ("const url = new URL('https://example.org'); url.origin = 'https://other.org';", "type"),
        ("const url = new URL('https://example.org'); delete url.search;", "unsupported"),
        ("return new URL('https://example.org').unknownMember;", "unsupported"),
        ("const key = 'unknownMember'; return new URL('https://example.org')[key];", "unsupported"),
        ("return URL.canParse({ toString: () => 'https://example.org' });", "type"),
    ] {
        for result in both(script, &limits).await {
            assert!(!result.ok, "{script}");
            assert_eq!(result.error.unwrap().kind, kind, "{script}");
            assert!(result.tool_calls.is_empty(), "{script}");
        }
    }
    let wide = "return [URL.canParse('https://example.org/' + 'x'.repeat(16400)), URL.parse('https://example.org/' + 'é'.repeat(3000)).pathname.length, new URL('blob:'.repeat(9) + 'https://example.org').origin];";
    for result in both(wide, &limits).await { expect(result, &json!([true, 18001, "https://example.org"])); }
    let budget_script = "return URL.canParse('https://example.org/' + 'xxxxxxxx'.repeat(300));";
    for result in both(budget_script, &limits).await { expect(result, &json!(true)); }
    for restricted in [
        Limits { max_steps: Some(500), ..limits.clone() },
        Limits { max_data_bytes: Some(24 * 1024), ..limits.clone() },
    ] {
        for result in both(budget_script, &restricted).await {
            assert!(!result.ok);
            assert_eq!(result.error.unwrap().kind, "limit");
        }
    }
    println!("URL checkpoint validation/resume, bounded setters, and host JSON boundary passed");
}