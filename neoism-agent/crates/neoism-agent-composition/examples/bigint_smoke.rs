//! Run with `nice -n 15 cargo run -p neoism-agent-composition --example bigint_smoke --locked --jobs 1`.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    DurableOutcome, Limits, ToolDescriptor, ToolHost, execute, resume_durable_with_value,
    start_durable,
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};

struct NoDispatch;
impl ToolHost for NoDispatch {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor { path: "example".into(), description: "Not dispatched".into(), signature: "(input)".into() }]
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        panic!("BigInt must not be implicitly passed to the host");
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoDispatch);
    let cancel = Arc::new(AtomicBool::new(false));
    let limits = Limits::default();
    let run = |source| execute(source, host.clone(), limits.clone(), cancel.clone());

    let result = run(r#"
        let n = 9_007_199_254_740_993n;
        const before = n++;
        n += 0x10n + 0o10n + 0b10n;
        const map = new Map([[n, true], [1, false]]);
        return [typeof n, String(n), String(before), n.toString(16), map.get(BigInt(n)),
            map.has(1n), Object.is(2n, BigInt('2')), !0n && !!1n, Number(20n),
            BigInt(' \uFEFF-10 ').valueOf() === -10n, BigInt(true) === 1n,
            BigInt('') === 0n, BigInt('0b11') === 3n, Number.isInteger(n),
            9007199254740993n > Number('9007199254740992'), 1.5 < 2n,
            2n > 1.5, -2n < -1.5, 1n < Number.POSITIVE_INFINITY, 1n <= Number.NaN,
            n == '9007199254741020', n !== '9007199254741020', !(n == '1.5'),
            1n == true, !(0n == null), String(BigInt(Number('9007199254740993'))),
            'item-' + n, String(7n * 5n - 1n), String(-7n / 3n), String(-7n % 3n),
            String(~4n), String(6n & 3n), String(6n | 3n), String(6n ^ 3n),
            String(-5n >> 1n), String(3n >> -2n), String(3n << -2n),
            String(2n ** 100n), String((-1n) ** (2n ** 100n)),
             String(-1n >> (2n ** 100n)), (2n ** 4095n).toString(2).length,
             String(BigInt.asIntN(8, 255n)), String(BigInt.asUintN(8, -1n)),
             String(BigInt.asIntN(0, true)), String(BigInt.asIntN(9007199254740991, -5n)),
             String(BigInt.asUintN(4096, -1n)).length, String(BigInt.asUintN(8.9, '258'))];
    "#).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([
        "bigint", "9007199254741020", "9007199254740993", "2000000000001c", true,
        false, true, true, 20, true, true, true, true, false, true, true, true, true,
        true, false, true, true, true, true, true, "9007199254740992",
        "item-9007199254741020", "34", "-2", "-1", "-5", "2", "7", "5", "-3",
         "12", "0", "1267650600228229401496703205376", "1", "-1", 4096,
         "-1", "255", "0", "-5", 1234, "2"
    ]));

    for (expr, kind) in [
        ("1n + 1", "type"), ("+1n", "type"), ("1n >>> 1n", "type"),
        ("new BigInt(1)", "unsupported"), ("BigInt({})", "type"), ("BigInt(1.5)", "range"),
        ("BigInt('-0xff')", "syntax"), ("BigInt('1_000')", "syntax"),
        ("(1n).toString(37)", "range"), ("1n / 0n", "range"), ("1n % 0n", "range"),
        ("2n ** -1n", "range"), ("2n ** (2n ** 100n)", "range"),
        ("2n ** 1048576n", "range"), ("1n << (2n ** 100n)", "range"),
        ("JSON.stringify({ n: [1n] })", "type"),
         ("tools.example({ n: 1n })", "type"), ("BigInt.asIntN(8, 1)", "type"),
         ("BigInt.asUintN(1048576, -1n)", "range"), ("BigInt.asIntN(-1, 1n)", "range"),
    ] {
        let source = format!("return {expr};");
        let error = execute(&source, host.clone(), limits.clone(), cancel.clone()).await.error.unwrap();
        assert_eq!(error.kind, kind, "{source}: {error:?}");
    }
    let large = format!("return [(0x{}n).toString(16).length, (1n << 4095n) * 2n === 2n ** 4096n, String(BigInt('9'.repeat(1234))).length, BigInt(' '.repeat(4099)) === 0n, BigInt.asUintN(4097, -1n).toString(2).length];", "f".repeat(1025));
    let result = execute(&large, host.clone(), limits.clone(), cancel.clone()).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([1025, true, 1234, true, 4097]));
    assert_eq!(run("return { n: [1n] };").await.error.unwrap().kind, "type");

    let payloads = r#"
        const rejected = Promise.reject(9007199254740993n);
        let caught;
        try {
            try { throw -42n; }
            finally { suspend(); }
        } catch (error) { caught = error; }
        const reason = (await Promise.allSettled([rejected]))[0].reason;
        return [caught === -42n, reason === 9007199254740993n];
    "#;
    let DurableOutcome::Suspended(payload_checkpoint) = start_durable(payloads, host.clone(), limits.clone(), cancel.clone()).await else {
        panic!("expected suspension with pending BigInt payloads");
    };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&payload_checkpoint, &Value::Null, host.clone(), limits.clone(), cancel.clone()).await else {
        panic!("unexpected repeated BigInt suspension");
    };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([true, true]));

    let initial = start_durable(r#"
        const n = -123456789012345678901234567890n;
        const saved = new Set([n]);
        const format = n.toString;
        let sum = n + BigInt(suspend());
        const later = () => 0x1_0000_0000n;
        sum++;
        return [format(16), String(sum), saved.has(n), String(later()), `${n}`];
    "#, host.clone(), limits.clone(), cancel.clone()).await;
    let DurableOutcome::Suspended(snapshot) = initial else { panic!("expected suspension"); };
    // Corrupt the encoded primitive in the snapshot, not the original source.
    let wire = String::from_utf8(snapshot.clone()).unwrap();
    let canonical = "\"BigInt\":\"-18ee90ff6c373e0ee4e3f0ad2\"";
    assert!(wire.contains(canonical));
    // Four bits per hex digit. Exceed PsychoScript's positive BigInt range by one digit.
    let too_wide = "f".repeat(((1 << 20) - 64) / 4 + 1);
    for encoding in ["-0".to_owned(), "01".into(), "FF".into(), too_wide] {
        let malformed = wire.replacen(canonical, &format!("\"BigInt\":\"{encoding}\""), 1);
        let DurableOutcome::Finished(result) = resume_durable_with_value(
            malformed.as_bytes(), &Value::Null, host.clone(), limits.clone(), cancel.clone(),
        ).await else { panic!("accepted malformed snapshot"); };
        assert_eq!(result.error.unwrap().kind, "checkpoint");
    }
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &snapshot, &json!("90"), host, limits, cancel,
    ).await else { panic!("unexpected second suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([
        "-18ee90ff6c373e0ee4e3f0ad2", "-123456789012345678901234567799", true,
        "4294967296", "-123456789012345678901234567890"
    ]));
}