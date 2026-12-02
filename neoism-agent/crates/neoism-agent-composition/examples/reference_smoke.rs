//! Compare a shared JavaScript fixture with the optional PsychoScript 0.1.3 `run` example.
use futures::future::BoxFuture;
use neoism_agent_composition::{execute, start_durable, DurableOutcome, Limits, ToolDescriptor, ToolHost};
use serde_json::{json, Value};
use std::{process::Command, sync::{atomic::AtomicBool, Arc}};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> { Vec::new() }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        unreachable!("empty tool catalog")
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let reference = std::env::args_os().nth(1);
    if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("headers-only")) {
        compare("reference_headers.js", include_str!("fixtures/reference_headers.js"), json!(["function","object","[object Headers]","z","z",[["a","7",true],["z","À, two",true],["set-cookie","a=1",true],["set-cookie","b=2",true]],7,"a=1, b=2",["a=1","b=2"],["c=3"],"À, two",null,false,["7","À, two"],[["b","true"]]]), reference.as_deref()).await;
        let host = Arc::new(NoTools);
        let cancel = Arc::new(AtomicBool::new(false));
        let DurableOutcome::Suspended(bytes) = start_durable(include_str!("fixtures/headers_durable.js"), host.clone(), Limits::default(), cancel.clone()).await else { panic!("expected Headers checkpoint"); };
        for invalid in [json!([]), json!([[["Bad","x"]]]), json!([[["a","x\ny"]]])] {
            let mut snap: Value = serde_json::from_slice(&bytes).unwrap();
            snap["heap"]["headers"] = invalid;
            assert!(neoism_agent_composition::validate_checkpoint(&serde_json::to_vec(&snap).unwrap(), &[], &Limits::default()).is_err());
        }
        let DurableOutcome::Finished(result) = neoism_agent_composition::resume_durable_with_value(&bytes, &Value::Null, host, Limits::default(), cancel).await else { panic!("unexpected second pause"); };
        assert_eq!(result.value, json!([true,["z","one"],["one","a","b"],"one, ",["set-cookie","new"],true]), "{:?}", result.error);
        return;
    }
    if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("named-only")) {
        compare("reference_named_function.js", include_str!("fixtures/reference_named_function.js"), json!([24,"outside","undefined"]), reference.as_deref()).await;
        return;
    }
    if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("rng-only")) {
        let host = Arc::new(NoTools);
        let cancel = Arc::new(AtomicBool::new(false));
        let script = "const first = Math.random(); suspend(); return [first >= 0 && first < 1, Math.random()];";
        let DurableOutcome::Suspended(bytes) = start_durable(script, host.clone(), Limits::default(), cancel.clone()).await else { panic!("expected random checkpoint"); };
        let mut snap: Value = serde_json::from_slice(&bytes).unwrap();
        let mut rng = snap["heap"]["rng"].as_u64().unwrap();
        rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17;
        snap["heap"].as_object_mut().unwrap().remove("rng");
        assert!(neoism_agent_composition::validate_checkpoint(&serde_json::to_vec(&snap).unwrap(), &[], &Limits::default()).is_err());
        let DurableOutcome::Finished(result) = neoism_agent_composition::resume_durable_with_value(&bytes, &Value::Null, host, Limits::default(), cancel).await else { panic!("unexpected second pause"); };
        assert_eq!(result.value, json!([true, (rng >> 11) as f64 / (1u64 << 53) as f64]), "{:?}", result.error);
        return;
    }
    if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("number-only")) { compare_numbers(reference.as_deref()).await; return; }
    if std::env::args_os().nth(2).as_deref() != Some(std::ffi::OsStr::new("imports-only")) {
        compare("reference_utf16_search.js", include_str!("fixtures/reference_utf16_search.js"), json!([3,4,1,6,2,true,false,true,false,true,true,"b🌻","🌻","b","","🌻🌻","b","b",[6,"b",["0","1"],["0","1","length"],true,["🌻"],true,["0","1"]]]), reference.as_deref()).await;
        compare("reference_regex_units.js", include_str!("fixtures/reference_regex_units.js"), json!([57147,1,2,"string",1,true,true,true,"🌻","x"]), reference.as_deref()).await;
        let host = Arc::new(NoTools);
        let cancel = Arc::new(AtomicBool::new(false));
        let DurableOutcome::Suspended(bytes) = start_durable("const s = '🌻'[1]; const t = '🌻'; suspend(); return [s.charCodeAt(0), t.at(0) + s];", host.clone(), Limits::default(), cancel.clone()).await else { panic!("expected string checkpoint"); };
        let DurableOutcome::Finished(result) = neoism_agent_composition::resume_durable_with_value(&bytes, &Value::Null, host.clone(), Limits::default(), cancel.clone()).await else { panic!("unexpected second pause"); };
        assert_eq!(result.value, json!([57147,"🌻"]), "{:?}", result.error);
        for script in [include_str!("fixtures/reference_regex_offset.js"), "return JSON.stringify({x:'🌻'[1]});"] {
            let result = execute(script, host.clone(), Limits::default(), cancel.clone()).await;
            assert!(!result.ok && format!("{:?}",result.error).contains("surrogate"), "{:?}",result.error);
        }
        if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("numeric-and-utf16")) { compare_numbers(reference.as_deref()).await; return; }
        if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("utf16-search-only")) { return; }
    }
    compare("reference_native_imports.js", include_str!("fixtures/reference_native_imports.js"), json!([2,"ok","/a","b2s=",true,true,true,42,true,true,true]), reference.as_deref()).await;
    let module_checkpoint = "import util from 'util'; const p = import('node:util'); suspend(); return (await p).default === require('util') && require('util') === util;";
    let host = Arc::new(NoTools);
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(module_checkpoint, host.clone(), Limits::default(), cancel.clone()).await else { panic!("expected module checkpoint"); };
    let DurableOutcome::Finished(result) = neoism_agent_composition::resume_durable_with_value(&bytes, &Value::Null, host, Limits::default(), cancel).await else { panic!("unexpected second pause"); };
    assert_eq!(result.value, json!(true), "{:?}", result.error);
    if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("imports-only")) { return; }
    let expected = json!({
        "edited": [4, 8, 1], "removed": [3, 2], "words": ["x", "Y"],
        "groups": [[1, [1, 3]], [0, [2, 4]]], "union": [2, 1, 3],
        "delegated": ["a", "b", 5], "values": [10, 21], "integer": "9007199254740994",
        "widths": ["-1", "255"], "regex": ["42", 1, 1, null, "1:a:a2:a1:$b2", "<>bc", "123", "x", true, "1:a:b", "/a\\/b/iu", "/(?:)/", "\\x61\\x2db\\/c\\.\\x20\\n\\u2028", true],
        "modifiers": [true, false, true, false, true, true],
        "half": [1, 1.0009765625, true, 0.00000011920928955078125, 65504, true],
        "unicode": ["A\u{1f600}", "\u{1}\u{1f600}"],
        "normalized": ["\u{e9}", "e\u{301}", "ffi", "A\u{30a}"],
        "precise": [1, 7, true, true, 1, 1.0000000000000002, true, true],
        "generatorClose": ["a", 23, true, true, true, true, true], "wellFormed": [true, true, true],
        "split": [["a", ",", "b", ";", ""], ["a", ","], ["a", "b", "c"], [], [""], [], true],
        "fixed": ["3", "1.00", "-0.00", "0.00", "1e+21", "-Infinity", 102, 4],
        "scientific": ["9.88e+0", "1.00e+1", "3.3", "0.0000010", "1.0e-7", "0.00e+0", "4.94e-324", "1.23e+3", "1234", "1e-6", "-Infinity"],
        "radices": ["ff", "-z", "10000000000", "0", "1e-7", "2000000000000000000000", "Infinity"],
        "generatorSum": [4, true, true, 0],
        "objectAssign": [true, true, "a", "b", "new", true], "booleans": [false, false, true, true, true, false],
        "filteredJson": r#"{"rows":[{"label":"ok","id":3}],"id":1}"#,
        "uri": ["a%2Bb%20%2FA%F0%9F%98%80", "a+b /\u{1f600}", "!~*'()", "https://example.test/a%20b?x=+%25#A%F0%9F%98%80", "/a%2fb?x=%2B%%23 \u{1f600}"],
        "prettyJson": ["{\n  \"nested\": [\n    1\n  ]\n}", "[\n01234567891\n]"],
        "parsedJson": [true, true, 42],
        "reviver": [{"a": [2, 4]}, ["0", "1", "a", "b", ""]],
        "base64": ["/wBB", "\u{ff}\0A", "f", "", 5],
        "rawString": ["x\\n2yz", "atrueundefinednullc", "", "x\\n2y", "\\u{wrong}"]
    });
    compare("reference_smoke.js", include_str!("fixtures/reference_smoke.js"), expected, reference.as_deref()).await;
    let generators = json!({
        "asyncFor": [[1, 2], [0, 1, 2]],
        "aggregate": [[3, 2], true],
        "generatedEntries": [{"key": 2, "other": 3}, true, true, 0],
        "generatorArray": [[[5, 0, 1], [6, 1, 2]], [5, 6]],
        "arraySort": [true, [1, 2, 10], true, [3, 1, 2]]
    });
    compare("reference_generators.js", include_str!("fixtures/reference_generators.js"), generators, reference.as_deref()).await;
    compare("reference_string_aliases.js", include_str!("fixtures/reference_string_aliases.js"),
        json!(["de", "cdef", "", "", "abcdef", "abcdef", "mixed", "MIXED", 258, true, 0, -1, 1, 1, 1, 0, -1, 0,
            3, [1, 2, 3], ["2"], [], true, true, false, false, {}, {}, true, true, true,
            ["0", "1"], ["a", "b"], [["0", "a"], ["1", "b"]], [], "1,,,end", "", 255, -1.5, 3,
            "1,,2,3||4,5", "1,2,3", 127803, 57147, 120, true, "abab", ""]), reference.as_deref()).await;
    compare_numbers(reference.as_deref()).await;
}

async fn compare_numbers(reference: Option<&std::ffi::OsStr>) {
    compare("reference_number.js", include_str!("fixtures/reference_number.js"),
        json!([0, 0, 32, 5, 9, true, 125, true, true, true, true, true, false, true, false, false, true,
            "ff", "-1", "ff", "1.25", "1.3e+2", "1.3e+2", 255, 3, 123,
            "\u{1f33b}", "\u{1f33b}", "abax", "x", 32, 0, true, true, true, -64, 7, 5, 2, 3, true, "-1100.101", "0.11111111111111111111111111111111112", 1076]), reference).await;
}

async fn compare(fixture: &str, script: &str, expected: Value, reference: Option<&std::ffi::OsStr>) {
    let host = Arc::new(NoTools);
    let cancel = Arc::new(AtomicBool::new(false));
    let ordinary = execute(script, host.clone(), Limits::default(), cancel.clone()).await;
    assert!(ordinary.ok, "{fixture}: {:?}", ordinary.error);
    assert_eq!(ordinary.value, expected, "{fixture}");
    let DurableOutcome::Finished(durable) = start_durable(script, host, Limits::default(), cancel).await else {
        panic!("shared reference fixture suspended unexpectedly");
    };
    assert!(durable.ok, "{:?}", durable.error);
    assert_eq!(durable.value, ordinary.value);

    if let Some(reference) = reference {
        let output = Command::new(reference)
            .arg(format!("{}/examples/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR")))
            .output().expect("launch the PsychoScript run example");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8(output.stdout).expect("reference output is UTF-8");
        let data = stdout.lines().find_map(|line| line.strip_prefix("ok: "))
            .unwrap_or_else(|| panic!("PsychoScript did not return a value: {stdout}"));
        let reference: Value = serde_json::from_str(data).expect("reference result is JSON");
        assert_eq!(reference, ordinary.value);
        println!("PsychoScript and both SillyScript modes agree on {fixture}");
    } else {
        println!("Shared fixture passed in both SillyScript modes (no PsychoScript runner supplied)");
    }
}