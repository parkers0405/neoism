use futures::{future::BoxFuture, FutureExt};
use neoism_agent_composition::*;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;

#[derive(Default)]
struct Host {
    started: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    finished: Arc<AtomicUsize>,
}
impl ToolHost for Host {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        ["test.echo", "test.delay", "test.fail"]
            .into_iter()
            .map(|path| ToolDescriptor {
                path: path.into(),
                description: format!("{path} test tool"),
                signature: "(input: JSON) => JSON".into(),
            })
            .collect()
    }
    fn call(
        &self,
        path: String,
        input: Value,
        cancel: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        self.started.fetch_add(1, Ordering::SeqCst);
        let active = self.active.clone();
        let peak = self.peak.clone();
        let finished = self.finished.clone();
        async move {
            struct Active(Arc<AtomicUsize>);
            impl Drop for Active {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let n = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(n, Ordering::SeqCst);
            let _active = Active(active);
            if path == "test.fail" {
                return Err("test failure".into());
            }
            if path == "test.delay" {
                for _ in 0..20 {
                    if cancel.load(Ordering::SeqCst) {
                        return Err("cancelled by host".into());
                    }
                    tokio::time::sleep(Duration::from_millis(3)).await;
                }
            }
            finished.fetch_add(1, Ordering::SeqCst);
            Ok(input)
        }
        .boxed()
    }
}
async fn run(code: &str) -> ExecutionResult {
    execute(
        code,
        Arc::new(Host::default()),
        Limits::default(),
        Arc::new(AtomicBool::new(false)),
    )
    .await
}

#[tokio::test]
async fn switch_default_waits_for_later_tests_and_falls_through_in_one_scope() {
    let code = "const shared = 'outer';
        function select(matchLater) {
            const trace = []; const key = {};
            function test(value) { trace.push('test'); return value; }
            switch (key) {
                case {}: throw 'distinct objects must not match';
                default: const shared = 'default';
                case test({}): trace.push(shared); break;
                case test(matchLater ? key : {}): trace.push('match');
            }
            return trace;
        }
        return [select(true), select(false), shared];";
    assert_eq!(value(run(code).await), json!([
        ["test", "test", "match"], ["test", "test", "default"], "outer"
    ]));
}

fn value(result: ExecutionResult) -> Value {
    assert!(result.ok, "{:?}", result.error);
    result.value
}

#[tokio::test]
async fn labeled_jumps_unwind_switch_loops_and_finally() {
    let source = r#"
        const trace = [];
        exit: {
            outer: again: for (let i = 0; i < 3; i++) {
                for (const item of [i]) {
                    try {
                        switch (item) {
                            case 0: break;
                            case 1: continue outer;
                            case 2: break exit;
                        }
                        trace.push('switch exited');
                    } finally {
                        trace.push(item);
                        if (item === 2) continue again;
                    }
                }
                trace.push('iteration finished');
            }
            trace.push('finally replaced break');
            break exit;
            throw 'not reached';
        }
        exit: if (true) trace.push('label reused');
        return trace;
    "#;
    let DurableOutcome::Finished(durable) = start_durable(
        source, Arc::new(Host::default()), Limits::default(), Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected completion") };
    let expected = json!([
        "switch exited", 0, "iteration finished", 1, 2, "finally replaced break", "label reused"
    ]);
    assert_eq!(value(run(source).await), expected);
    assert_eq!(value(durable), expected);
}

#[tokio::test]
async fn invalid_jump_targets_are_rejected_before_tool_calls() {
    for suffix in [
        "break missing;",
        "done: {} break done;",
        "outer: outer: while (false) {}",
        "outer: { while (false) { continue outer; } }",
        "outer: while (false) { function f() { break outer; } }",
        "outer: while (false) { const f = () => { continue outer; }; }",
        "switch (0) { default: continue; }",
    ] {
        let host = Arc::new(Host::default());
        let result = execute(
            &format!("await tools.test.echo({{}}); {suffix}"), host.clone(),
            Limits::default(), Arc::new(AtomicBool::new(false)),
        ).await;
        assert_eq!(result.error.as_ref().map(|error| error.kind.as_str()), Some("syntax"), "{suffix}");
        assert_eq!(host.started.load(Ordering::SeqCst), 0, "{suffix}");
    }
}

#[tokio::test]
async fn durable_finally_restores_pending_labeled_continue_and_break() {
    let source = r#"
        const trace = [];
        outer: again: for (let i = 0; i < 3; i++) {
            while (true) {
                try {
                    trace.push(i);
                    if (i === 0) continue again;
                    break outer;
                } finally {
                    trace.push('before');
                    suspend();
                    trace.push('after');
                }
            }
            throw 'wrong jump destination';
        }
        return trace;
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension during continue") };
    let DurableOutcome::Suspended(bytes) = resume_durable(&bytes, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension during break") };
    let DurableOutcome::Finished(result) = resume_durable(&bytes, host, limits, cancel).await
    else { panic!("expected completion") };
    assert_eq!(value(result), json!([0, "before", "after", 1, "before", "after"]));
}

#[tokio::test]
async fn optional_chains_skip_only_nullish_bases_and_stop_at_parentheses() {
    let code = r#"
        const nil = () => null;
        const object = () => ({});
        const falsy = () => false;
        let effects = 0;
        let errors = 0;
        const a = nil()?.[++effects].trim(++effects);
        const b = object().missing?.(++effects).x;
        try { (nil()?.x)[++effects]; } catch (e) { errors++; }
        try { object()?.missing(++effects); } catch (e) { errors++; }
        try { falsy()?.(++effects); } catch (e) { errors++; }
        const xs = [];
        xs?.push?.(1);
        (xs?.push)(2);
        const isUndefined = (x) => x === undefined;
        return [a === undefined, b === undefined, ""?.length, (xs?.join)?.(","),
                isUndefined(null?.x), null?.x ?? 7, effects, errors];
    "#;
    let expected = json!([true, true, 0, "1,2", true, 7, 3, 3]);
    assert_eq!(value(run(code).await), expected);
    let DurableOutcome::Finished(result) = start_durable(
        code, Arc::new(Host::default()), Limits::default(), Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected completion") };
    assert_eq!(value(result), expected);
}

#[tokio::test]
async fn optional_chain_preflight_still_enforces_live_receiver_and_syntax_limits() {
    let host = Arc::new(Host::default());
    let wide = format!("return null{};", "?.x".repeat(256));
    for (suffix, kind) in [
        ("return ''?.push(1);", "unsupported"),
        ("return 0?.();", "unsupported"),
        ("return (null?.x).y;", "unsupported"),
        ("return null?.constructor;", "unsupported"),
        ("return null?.['__proto__'];", "unsupported"),
        ("return null?.(...tools.constructor);", "unsupported"),
        ("return 0?.(...[]);", "unsupported"),
        (wide.as_str(), "limit"),
    ] {
        let source = format!("await tools.test.echo(1); {suffix}");
        let result = execute(&source, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert_eq!(result.error.unwrap().kind, kind, "{suffix}");
    }
    assert_eq!(host.started.load(Ordering::SeqCst), 0);
    assert_eq!(value(run("return null?.[''.push(1)].x() ?? 9;").await), json!(9));
    assert_eq!(run("return tools.test.missing?.();").await.error.unwrap().kind, "tool");
    assert_eq!(value(run("return await tools.test?.echo?.(5);").await), json!(5));
    assert_eq!(run("const key = '__proto__'; return ({})?.[key];").await.error.unwrap().kind, "security");
    for code in ["let x = {}; x?.y = 1;", "let x = {}; x?.y++;"] {
        assert!(!run(code).await.ok, "{code}");
    }
}

#[tokio::test]
async fn untagged_templates_use_cooked_text_and_substitute_left_to_right() {
    let source = concat!(
        "let n = 0; return [``, `first\r\nsecond\rthird", "\\\r\n", "!`, ",
        r#"`\` \${literal} \x41\u{1F642}\t${({x: ++n /* } ` ${ */}).x} ${`nested:${++n}`} ${'}'} ${undefined} ${null}`];"#,
    );
    assert_eq!(
        value(run(source).await),
        json!(["", "first\nsecond\nthird!", "` ${literal} A🙂\t1 nested:2 } undefined null"]),
    );
}

#[tokio::test]
async fn template_preflight_rejects_unsupported_syntax_and_walks_substitutions_before_effects() {
    let host = Arc::new(Host::default());
    for suffix in [
        "return String`tagged ${''.push(1)}`;",
        "return (0)`tagged`;",
        r"return `\xZ`;",
        r"return `\uD800`;",
        "return `before ${'s'.push(1)} after`;",
        "return `a`.push(1);",
        "return `${(1})`;",
        "return `${4 / 2}`;",
        "while (true) { break\n/}`/.test('a'); }",
    ] {
        let source = format!("await tools.test.echo(1); {suffix}");
        let result = execute(&source, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert!(!result.ok, "unexpected success: {source}");
        assert!(result.tool_calls.is_empty(), "effect before preflight failure: {source}");
    }
    assert_eq!(host.started.load(Ordering::SeqCst), 0);
    assert_eq!(value(run("return 8 / 2;").await), json!(4));
}

#[tokio::test]
async fn sillyscript_resumes_mid_template_without_replaying_effects_or_coercions() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = "try { throw {message:'original'}; } catch (e) {
        return `a=${await tools.test.echo(6)}, b=${e.message}, resumed=${suspend()}, changed=${e.message = 'updated'}, c=${await tools.test.echo(9)}`;
    }";
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the template") };
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
    let resumed = Arc::new(Host::default());
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(7), resumed.clone(), limits, cancel).await
    else { panic!("expected the template to finish") };
    assert_eq!(result.tool_calls.len(), 2);
    assert_eq!(value(result), json!("a=6, b=original, resumed=7, changed=updated, c=9"));
    assert_eq!(resumed.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn destructuring_binds_nested_data_by_identity_and_preserves_const_checks() {
    let source = r#"
        const data = {rows: [{n: 1}, 2, {'selected-id': 3}], tools: true, 7: 'seven'};
        const {rows: [first, , {'selected-id': id}, beyond], missing, tools: flag, 7: seven} = data;
        let {n} = first, next = n + id;
        n++;
        first.n = 4;
        let error;
        try { id = 9; } catch (e) { error = e.kind; }
        return [data.rows[0].n, n, next, id, flag, seven, beyond === undefined, missing === undefined, error];
    "#;
    assert_eq!(value(run(source).await), json!([4, 2, 4, 3, true, "seven", true, true, "binding"]));

    for (source, kind) in [
        ("const {missing: [leaf]} = {};", "type"),
        ("const [leaf] = 'not an array';", "type"),
        ("const {} = [];", "type"),
        ("const {} = tools;", "type"),
        ("let leaf = 1; let [leaf] = [2];", "binding"),
    ] {
        assert_eq!(run(source).await.error.unwrap().kind, kind, "{source}");
    }

    let result = execute_with_input(
        "const {x: input} = {x: 1};",
        Some(&json!({"original": true})),
        Arc::new(Host::default()),
        Limits::default(),
        Arc::new(AtomicBool::new(false)),
    ).await;
    assert_eq!(result.error.unwrap().kind, "binding");
}

#[tokio::test]
async fn destructuring_rejects_unsupported_or_unsafe_patterns_before_effects() {
    let host = Arc::new(Host::default());
    for suffix in [
        "const {x: [tools]} = {};",
        r"const {x: [t\u006fols]} = {};",
        r"const {'\u005f_proto__': x} = {};",
        "const {x: {constructor: y}} = {};",
        "const {prototype: x} = {};",
        "const {x: alias}, base = {};",
        "let {x: alias, y: [alias]} = {};",
        "const [alias] = [], alias = 1;",
        "const {...tools} = {};",
        "const [...constructor] = [];",
        "const {x = 1, ...x} = {};",
        "const [x = ''.push(1)] = [];",
        "const {['constructor']: alias} = {};",
        "const {[''.push(1)]: alias} = {};",
        "[tools.test] = [1];",
        "let x = {}; [x.constructor] = [1];",
        "let x = {}; for ([x.prototype] of []) {}",
        "let x = {}; for ([x[''.push(1)]] of []) {}",
        "[tools] = [1];",
        "let x; ({['constructor']: x} = {});",
        "const f = ([tools]) => tools;",
        "for (let [x, x] of []) {}",
        "for (const {prototype: x} of []) {}",
        "for (const {...tools} of []) {}",
        "for (let {[''.push(1)]: alias} of []) {}",
        "for (let [x = ''.push(1)] of []) {}",
        "for (var [tools] of []) {}",
        "for await (const [x, x] of []) {}",
        "let x; for ([x = ''.push(1)] of []) {}",
        "const [x] = ''.push(1);",
    ] {
        let source = format!("await tools.test.echo(1); {suffix}");
        let result = execute(&source, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert!(!result.ok, "unexpected success: {source}");
        assert!(result.tool_calls.is_empty(), "effect before rejection: {source}");
    }
    let source = format!("await tools.test.echo(1); const [{}x] = [];", ",".repeat(100));
    let limits = Limits { max_steps: Some(32), ..Limits::default() };
    let result = execute(&source, host.clone(), limits, Arc::new(AtomicBool::new(false))).await;
    assert_eq!(result.error.unwrap().kind, "limit");
    assert_eq!(host.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn destructuring_resumes_nested_initializer_without_replaying_earlier_declarators() {
    let source = r#"
        let reads = 0;
        const read = () => ++reads;
        const {n: prior} = await tools.test.echo({n: read()}),
              {row: [head, {tail}]} = {row: [await tools.test.echo(prior + read()), suspend()]},
              after = await tools.test.echo(tail + prior);
        return [prior, head, tail, after, reads];
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the second declarator's initializer") };
    assert_eq!(host.started.load(Ordering::SeqCst), 2);

    let resumed = Arc::new(Host::default());
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!({"tail": 7}), resumed.clone(), limits, cancel).await
    else { panic!("expected the destructuring declaration to finish") };
    assert_eq!(result.tool_calls.len(), 3);
    assert_eq!(value(result), json!([1, 3, 7, 8, 2]));
    assert_eq!(resumed.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn destructuring_for_initializer_resumes_and_keeps_fresh_iteration_bindings() {
    let source = r#"
        const readers = [];
        for (let [i, ...[step = suspend(), ...tail]] = suspend(); i < 5; i += step) readers.push(() => i + tail.length);
        return readers.map(read => read());
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the for initializer") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!([1]), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the step default") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(2), host, limits, cancel).await
    else { panic!("expected the loop to finish") };
    assert_eq!(value(result), json!([1, 3]));
}

#[tokio::test]
async fn destructuring_defaults_resume_in_order_and_rest_copies_when_reached() {
    let source = r#"
        const nested = [undefined, null, undefined, 5];
        const row = {keep: 1, nested, extra: {tag: 9}};
        let reads = 0;
        const init = () => { reads++; return row; };
        const early = () => { row.keep = 99; nested[3] = 6; return keep + 1; };
        const later = (v) => { nested[3] = 99; row.extra.tag = v; row.added = 12; return v; };
        const {keep, nested: [head = early(), untouched = suspend(),
               mid = (await tools.test.echo(head)) + suspend(), ...tail],
               missing = later(suspend()), ...rest} = init(), after = mid + missing;
        return [reads, keep, head, untouched, mid, tail, rest, after, rest.extra === row.extra];
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the array default") };
    assert_eq!(host.started.load(Ordering::SeqCst), 1);

    let resumed = Arc::new(Host::default());
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!(4), resumed.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the object default") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(7), resumed.clone(), limits, cancel).await
    else { panic!("expected destructuring to finish") };
    assert_eq!(resumed.started.load(Ordering::SeqCst), 0);
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(value(result), json!([1, 1, 2, null, 6, [6], {"added": 12, "extra": {"tag": 7}}, 13, true]));
}

#[tokio::test]
async fn computed_binding_keys_and_defaults_resume_without_replay_and_exclude_resolved_keys() {
    let source = r#"
        const row = {start: 'a', a: 7, mid: undefined, 7: 'numeric', keep: 8};
        let initializers = 0;
        const reads = [];
        const init = () => { initializers++; return row; };
        const key = (v) => { reads.push(v); return v; };
        const fill = (v) => { row.mid = 99; row.added = 12; return v; };
        const {start, [key(start)]: first, [key('m') + suspend()]: second = fill(suspend()),
               [key(first)]: third, ...rest} = init();
        return [initializers, reads, start, first, second, third, rest];
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the computed key") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!("id"), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the computed property's default") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(4), host, limits, cancel).await
    else { panic!("expected the computed binding to finish") };
    assert_eq!(value(result), json!([1, ["a", "m", 7], "a", 7, 4, "numeric", {"added": 12, "keep": 8}]));
}

#[tokio::test]
async fn destructuring_assignment_resumes_without_replaying_writes_or_losing_rhs_identity() {
    let source = r#"
        const row = {pair: [5, undefined], extra: 7};
        let first = 0, second = 0, rest;
        let rhsReads = 0, keyReads = 0;
        const init = () => { rhsReads++; return row; };
        const key = () => { keyReads++; return 'pa'; };
        const change = () => {
            first++;
            row.pair[0] = 99;
            row.added = 12;
            return first;
        };
        const outcome = ({[key() + suspend()]: [first, second = change() + suspend()], ...rest} = init());
        return [rhsReads, keyReads, first, second, rest, outcome === row];
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the computed assignment key") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!("ir"), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension after the first assignment") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(4), host, limits, cancel).await
    else { panic!("expected destructuring assignment to finish") };
    assert_eq!(value(result), json!([1, 1, 6, 10, {"extra": 7, "added": 12}, true]));
}

#[tokio::test]
async fn destructuring_member_targets_keep_the_source_slot_and_reference_across_resumes() {
    let source = r#"
        const trail = [], original = {}, other = {}, restBox = {};
        const holders = [original];
        const row = {first: 5, item: 10, keep: 7};
        const init = () => { trail.push('rhs'); return row; };
        const sourceKey = () => { trail.push('source key'); return 'item'; };
        const base = () => { trail.push('base'); return 0; };
        let slot = 'sl';
        const targetKey = () => {
            trail.push('target key');
            holders[0] = other;
            row.item = undefined;
            return slot;
        };
        const fallback = () => {
            trail.push('default');
            original.first = 88;
            slot = 'changed';
            row.extra = 12;
            return 1;
        };
        const outcome = ({first: original.first,
            [sourceKey()]: holders[base() + suspend()][targetKey() + suspend()] = fallback() + suspend(),
            ...restBox.value} = init());
        return [trail, original, other, restBox.value, outcome === row];
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the member base") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!(0), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the target key") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!("ot"), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the default after reading the updated source") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(6), host, limits, cancel).await
    else { panic!("expected the assignment to finish") };
    assert_eq!(value(result), json!([
        ["rhs", "source key", "base", "target key", "default"],
        {"first": 88, "slot": 7}, {}, {"keep": 7, "extra": 12}, true
    ]));
}

#[tokio::test]
async fn destructuring_member_targets_read_array_elements_and_rest_after_resolution() {
    let source = r#"
        const row = [1, 2], out = [0, null];
        const edit = () => { row[0] = 9; return 0; };
        const extend = () => { row.push(3); return 1; };
        const outcome = ([out[edit()], ...out[extend()]] = row);
        const first = out[0];
        let defaults = 0, kind;
        try { [out[0], out['con' + 'structor'] = ++defaults] = [10]; }
        catch (error) { kind = error.kind; }
        return [first, out, defaults, kind, outcome === row];
    "#;
    assert_eq!(value(run(source).await), json!([9, [10, [2, 3]], 0, "security", true]));
}

#[tokio::test]
async fn computed_bindings_use_the_common_walker_and_reject_converted_prototype_keys() {
    let source = r#"
        const values = [];
        const read = (k, {[k]: value}) => value;
        for (let {['i']: i} = {i: 0}; i < 2; i++) values.push(() => i);
        const result = values.map(f => f());
        for (const {['n']: n} of [{n: 2}]) result.push(read('n', {n}));
        try { throw {message:'oops', kind:'custom'}; } catch ({['message']: message, ...rest}) {
            result.push(message, rest.kind);
        }
        let defaults = 0;
        try { const {['con' + 'structor']: x = ++defaults} = {}; }
        catch ({kind}) { result.push(kind, defaults); }
        return result;
    "#;
    assert_eq!(value(run(source).await), json!([0, 1, 2, "oops", "custom", "security", 0]));
}

#[tokio::test]
async fn destructuring_defaults_and_rest_work_without_durable_execution() {
    let source = r#"
        const fail = () => { throw 'not undefined'; };
        const {row: [first = 1, , ...[next = first + 1, ...tail]] = [undefined, 99, undefined, 3],
               zero = fail(), flag = fail(), text = fail(), ...rest} = {zero: 0, flag: false, text: ''};
        return [first, next, tail, zero, flag, text, rest];
    "#;
    assert_eq!(value(run(source).await), json!([1, 2, [3], 0, false, "", {}]));
}

#[tokio::test]
async fn parameter_patterns_bind_in_order_in_ordinary_functions_and_callbacks() {
    let source = r#"
        const later = 13;
        function plain(a, b) { return [a, b === undefined]; }
        function patterned({row: [a = 2, , ...tail]} = {row: [undefined, 9, 4]},
                           b = a + later, later = 1, ...rest) {
            a++;
            return [a, tail, b, later, rest];
        }
        const expr = function ([a], b = a) { return b; };
        const values = await Promise.all([[3], [5]].map(async ([a], i, ...rest) => [a + i, rest.length]));
        return [plain(1), plain(1, 2, 3), patterned(), expr([2], null), values];
    "#;
    assert_eq!(value(run(source).await), json!([[1, true], [1, false], [3, [4], 15, 1, []], null, [[3, 1], [6, 1]]]));
}

#[tokio::test]
async fn parameter_default_resumes_inside_a_sync_callback_without_replaying_effects() {
    let source = r#"
        const row = {first: 2, later: 3};
        const tail = {n: 7};
        const before = (n) => { console.log('before'); row.first = 90; row.later = 9; return n; };
        const after = (n) => { console.log('after'); row.later = n; return n + 1; };
        const pack = ({first, missing = before(first) + after(suspend()), later, ...fields},
                      bias = missing, ...rest) => [first, missing, later, bias, rest[0] === tail, fields];
        const invoke = ([src, t]) => pack(src, undefined, t);
        return [[row, tail]].map(invoke);
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the parameter default") };
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(snapshot["heap"]["logs"], json!(["before"]));
    let plain = &snapshot["heap"]["envs"][0]["vars"]["before"][0]["Function"][0];
    assert_eq!(plain["params"], json!(["n"]));
    assert!(plain.get("parameter_patterns").is_none());

    fn parameter_frame(value: &mut Value) -> Option<&mut Value> {
        match value {
            Value::Object(map) => {
                if map.contains_key("Parameters") {
                    map.get_mut("Parameters")
                } else {
                    map.values_mut().find_map(parameter_frame)
                }
            }
            Value::Array(items) => items.iter_mut().find_map(parameter_frame),
            _ => None,
        }
    }
    let mut corrupt = snapshot;
    parameter_frame(&mut corrupt).expect("saved parameter frame")["index"] = json!(usize::MAX);
    let corrupt = serde_json::to_vec(&corrupt).unwrap();
    let DurableOutcome::Finished(rejected) = resume_durable_with_value(
        &corrupt, &json!(5), host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("invalid parameter frame must be rejected") };
    assert_eq!(rejected.error.unwrap().kind, "checkpoint");

    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(5), host, limits, cancel).await
    else { panic!("expected the callback to finish") };
    assert_eq!(result.logs, ["before", "after"]);
    assert_eq!(value(result), json!([[2, 8, 5, 8, true, {}]]));
}

#[tokio::test]
async fn async_callback_parameter_defaults_park_and_resume_in_their_own_turns() {
    let source = r#"
        const mark = (n) => { console.log('default ' + n); return n; };
        const rows = [{n: 1}, {n: 2}];
        return await Promise.all(rows.map(async ({n, v = mark(n) + suspend()}, i) => [n, v, i]));
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(first) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected the first callback's default to suspend") };
    let snapshot: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(snapshot["heap"]["logs"], json!(["default 1"]));
    let DurableOutcome::Suspended(second) = resume_durable_with_value(&first, &json!(10), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected the second callback's default to suspend") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&second, &json!(20), host, limits, cancel).await
    else { panic!("expected both callbacks to finish") };
    assert_eq!(result.logs, ["default 1", "default 2"]);
    assert_eq!(value(result), json!([[1, 11, 0], [2, 22, 1]]));
}

#[tokio::test]
async fn parameter_pattern_validation_precedes_execution() {
    for params in ["{x}, [x]", "{x: tools}", "{constructor: x}", "{[\"\".push(1)]: x}", "...[x]", "x = [].sort(''.push(1))", "x = [].toFixed()"] {
        let code = format!("await tools.test.echo(1); const f = ({params}) => 0; return f;");
        let host = Arc::new(Host::default());
        let result = execute(&code, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert!(result.error.is_some(), "accepted {params}");
        assert_eq!(host.started.load(Ordering::SeqCst), 0, "ran tools before rejecting {params}");
    }
}

#[tokio::test]
async fn literal_spread_materializes_before_mutation_and_preserves_nested_identity() {
    let source = r#"
        const xs = [1];
        const row = {x: 1, nested: {n: 1}};
        const a = [0, ...xs, xs[0] = 2, ...xs, ...[]];
        const b = {x: 0, ...row, changed: row.x = 3, ...{y: 4}, y: 5, ...{}};
        row.nested.n = 6;
        return [a, b, xs, row];
    "#;
    assert_eq!(value(run(source).await), json!([
        [0, 1, 2, 2], {"x": 1, "nested": {"n": 6}, "changed": 3, "y": 5},
        [2], {"x": 3, "nested": {"n": 6}}
    ]));
}

#[tokio::test]
async fn literal_spread_resumes_from_materialized_entries_without_replaying_operands() {
    let source = r#"
        const xs = [1];
        const row = {x: 1};
        let reads = 0;
        const read = () => { reads++; return xs; };
        const change = () => { xs[0] = 9; row.x = 9; return 7; };
        return { ...row, a: [...read(), ...suspend(), change(), ...xs], reads };
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the array spread operand") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!([2, 3]), host, limits, cancel).await
    else { panic!("expected the nested spread literals to finish") };
    assert_eq!(value(result), json!({"x": 1, "a": [1, 2, 3, 7, 9], "reads": 1}));
}

#[tokio::test]
async fn computed_object_key_and_partial_literal_survive_value_suspension() {
    let source = r#"
        const defaults = {copied: 1, later: 0};
        let reads = 0;
        const key = (error) => { reads++; return error.message; };
        try { throw {message:'before'}; } catch (error) {
            const change = () => {
                error.message = 'after';
                defaults.copied = 9;
                return true;
            };
            return { ...defaults, [key(error)]: change() && suspend(), ...{[true]: 4, later: 5}, reads };
        }
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the computed property's value") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(7), host, limits, cancel).await
    else { panic!("expected the object literal to finish") };
    assert_eq!(value(result), json!({"copied": 1, "before": 7, "true": 4, "later": 5, "reads": 1}));
}

#[tokio::test]
async fn supported_patterns_and_spreads_execute_after_preflight() {
    let result = run(r#"
        await tools.test.echo(1);
        class X {}
        const a = {x: 1}; const {x} = a;
        const target = {};
        for ([target.field] of [[2]]) {}
        for (var [v] of [[3]]) {}
        let item; for ([item] of [[4]]) {}
        const [...rest] = [x, target.field, v, item];
        const f = (...rest) => rest;
        const defaulted = (x = [].sort()) => x;
        const obj = {...{}, ['method']() { return 5; }};
        const sparse = [...[], , 1];
        function tag(parts) { return parts[0]; }
        return [new X() instanceof X, f(...rest), defaulted(), obj.method(),
                sparse.length, 0 in sparse, sparse[1], [...'s'], tag`tagged`];
    "#).await;
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(value(result), json!([true, [1, 2, 3, 4], [], 5, 2, false, 1, ["s"], "tagged"]));
}

#[tokio::test]
async fn literal_spread_preflight_and_type_errors_precede_later_effects() {
    let host = Arc::new(Host::default());
    for suffix in [
        "return [...''.push(1)];",
        "return {...''.push(1)};",
        "return {...{}, [''.push(1)]: 1};",
        "return {...{}, ['method']() { return ''.push(1); }};",
        "return {...{}, '__proto__': 1};",
        "return [...[], , ''.push(1)];",
        "const [...tools] = [];",
        "const f = (...tools) => tools;",
    ] {
        let source = format!("await tools.test.echo(1); {suffix}");
        let result = execute(&source, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert_eq!(result.error.unwrap().kind, "unsupported", "{suffix}");
    }
    for source in [
        "return {...[], later: await tools.test.echo(1)};",
        "return {...null, later: await tools.test.echo(1)};",
        "return {...tools, later: await tools.test.echo(1)};",
        "return {[[]]: await tools.test.echo(1)};",
    ] {
        let result = execute(source, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert_eq!(result.error.unwrap().kind, "type", "{source}");
    }
    for source in [
        "return {...{}, ['__' + 'proto__']: await tools.test.echo(1)};",
        "return {['constructor']: await tools.test.echo(1)};",
        "return {['prototype']: await tools.test.echo(1)};",
    ] {
        let result = execute(source, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert_eq!(result.error.unwrap().kind, "security", "{source}");
    }
    assert_eq!(host.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn call_spread_requires_iterables_and_short_circuits_before_expansion() {
    let source = "const fn = null; fn?.(...'not an array', await tools.test.echo(1));
        return [String(...[]), Math.max(...[1, 4], 3), String(...'not an array'), null?.(...[]) === undefined];";
    let result = run(source).await;
    assert!(result.tool_calls.is_empty());
    assert_eq!(value(result), json!(["", 4, "n", true]));

    for expression in ["String(...42, await tools.test.echo(1))", "[...42, await tools.test.echo(1)]"] {
        let result = run(&format!("return {expression};")).await;
        assert!(result.tool_calls.is_empty());
        assert_eq!(result.error.unwrap().kind, "throw");
        let caught = run(&format!("try {{ return {expression}; }} catch (e) {{ return e.name; }}")).await;
        assert!(caught.tool_calls.is_empty());
        assert_eq!(value(caught), json!("TypeError"));
    }
}

#[tokio::test]
async fn call_spread_resumes_with_copied_arguments_and_the_original_receiver() {
    let source = r#"
        const trace = [];
        const xs = [1];
        const original = [];
        const replacement = [];
        let target = original;
        const missing = null;
        missing?.push(...suspend(), ...'not an array');
        function receiver() { trace.push('receiver'); return target; }
        function read() { trace.push('spread'); target = replacement; return xs; }
        function pauseAfterMutation() { xs[0] = 8; return suspend(); }
        function change() { trace.push('later'); xs[0] = 9; return 7; }
        receiver().push?.(0, ...read(), ...pauseAfterMutation(), change(), ...xs, ...[]);
        return [original, replacement, trace];
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the second spread operand") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!([2, 3]), host, limits, cancel).await
    else { panic!("expected the optional call to finish") };
    assert_eq!(value(result), json!([[0, 1, 2, 3, 7, 9], [], ["receiver", "spread", "later"]]));
}

#[tokio::test]
async fn durable_roundtrip_preserves_bindings_aliases_and_settled_promises_without_replay() {
    let first = Arc::new(Host::default());
    let limits = Limits { max_calls: 2, ..Limits::default() };
    let code = "const p = tools.test.echo({id: 41}); const row = await p;
        const alias = row; const next = () => { alias.id += 1; return alias.id; };
        const bad = tools.test.fail({}); try { await bad; } catch (e) { console.log(e.kind); }
        suspend();
        const n = next(); suspend();
        let rejected = false; try { await bad; } catch (e) { rejected = e.kind === 'tool'; }
        const same = await p; return [same === row, row.id, n, rejected];";
    let bytes = match start_durable(
        code, first.clone(), limits.clone(), Arc::new(AtomicBool::new(false)),
    ).await {
        DurableOutcome::Suspended(bytes) => bytes,
        DurableOutcome::Finished(result) => panic!("expected a checkpoint: {:?}", result.error),
    };
    assert_eq!(first.started.load(Ordering::SeqCst), 2);
    drop(first);
    let second = Arc::new(Host::default());
    let DurableOutcome::Suspended(bytes) = resume_durable(
        &bytes, second.clone(), limits.clone(), Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected another checkpoint") };
    let DurableOutcome::Finished(result) = resume_durable(
        &bytes, second.clone(), limits, Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected completion") };
    assert_eq!(result.logs, ["tool"]);
    assert_eq!(result.tool_calls.len(), 2);
    assert_eq!(value(result), json!([true, 42, 42, true]));
    assert_eq!(second.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn durable_checkpoint_keeps_the_call_budget_after_settlement() {
    let host = Arc::new(Host::default());
    let limits = Limits { max_calls: 1, ..Limits::default() };
    let DurableOutcome::Suspended(bytes) = start_durable(
        "await tools.test.echo({}); suspend(); return await tools.test.echo({});",
        host.clone(), limits.clone(), Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected a checkpoint") };
    let DurableOutcome::Finished(failed) = resume_durable(
        &bytes, host.clone(), limits, Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected budget exhaustion") };
    assert_eq!(failed.error.unwrap().kind, "limit");
    assert_eq!(failed.tool_calls.len(), 1);
}

#[tokio::test]
async fn sillyscript_resumes_loop_and_catch_without_repeating_completed_calls() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let code = "let total = 0; const closures = [];
        try {
            for (let i = 0; i < 3; i++) {
                const item = await tools.test.echo({i});
                closures.push(() => i);
                const answer = suspend();
                if (!answer.keep) continue;
                total += item.i;
                if (i === 2) throw 'finished';
            }
        } catch (error) {
            suspend();
            return [total, error, closures.map(f => f())];
        }";
    let DurableOutcome::Suspended(mut bytes) = start_durable(code, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected initial suspension") };
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
    let resumed_host = Arc::new(Host::default());
    for (keep, expected_calls) in [(false, 1), (true, 2), (true, 2)] {
        let DurableOutcome::Suspended(next) = resume_durable_with_value(
            &bytes, &json!({"keep": keep}), resumed_host.clone(), limits.clone(), cancel.clone(),
        ).await else { panic!("expected another suspension") };
        bytes = next;
        assert_eq!(resumed_host.started.load(Ordering::SeqCst), expected_calls);
    }
    let DurableOutcome::Finished(result) = resume_durable(&bytes, resumed_host.clone(), limits, cancel).await
    else { panic!("expected completion") };
    assert_eq!(value(result), json!([3, "finished", [0, 1, 2]]));
    assert_eq!(resumed_host.started.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn destructured_catch_rejects_unsafe_patterns_and_invalid_defaults_before_effects() {
    let host = Arc::new(Host::default());
    for suffix in [
        "try {} catch ({message: x, kind: [x]}) {}",
        "try {} catch ({constructor: x}) {}",
        "try {} catch ({[''.push(1)]: x}) {}",
        "try {} catch ({missing = ''.push(1)}) {}",
    ] {
        let source = format!("await tools.test.echo(1); {suffix}");
        let result = execute(&source, host.clone(), Limits::default(), Arc::new(AtomicBool::new(false))).await;
        assert!(!result.ok, "unexpected success: {source}");
        assert!(result.tool_calls.is_empty(), "effect before rejection: {source}");
    }
    assert_eq!(host.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn destructured_catch_uses_the_payload_and_const_catch_scope() {
    let source = "let text = 'outer'; let captured;
try { throw {message:'oops', line:2, column:7, extra:true}; } catch ({message: text, line, column, ...rest}) {
    let assigned;
    try { text = 'changed'; } catch ({kind}) { assigned = kind; }
    captured = () => [text, line, column, rest, String(rest), assigned];
}
return [text, captured()];";
    let ordinary = run(source).await;
    let DurableOutcome::Finished(durable) = start_durable(
        source, Arc::new(Host::default()), Limits::default(), Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected completion") };
    for result in [ordinary, durable] {
        assert_eq!(value(result), json!(["outer", ["oops", 2, 7, {"extra": true}, "[object Object]", "binding"]]));
    }
}

#[tokio::test]
async fn destructured_catch_resumes_nested_defaults_without_replay() {
    let source = r#"
        const mark = (text) => { console.log(text); return 1; };
        try { console.log('try'); throw {message:'oops', extra:7}; }
        catch ({message, line, column, rows: [first = mark(message) + suspend(), , ...tail] = [undefined, 1, 2, 3],
                next = first + suspend(), ...rest}) {
            console.log('body');
            return [message, first, tail, next, rest];
        }
    "#;
    for (cleanup, logs) in [
        ("", vec!["try", "oops", "body"]),
        ("finally { console.log('finally'); }", vec!["try", "oops", "body", "finally"]),
    ] {
        let source = format!("{source}{cleanup}");
        let host = Arc::new(Host::default());
        let limits = Limits::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let DurableOutcome::Suspended(bytes) = start_durable(&source, host.clone(), limits.clone(), cancel.clone()).await
        else { panic!("expected suspension in the array default") };
        let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!(10), host.clone(), limits.clone(), cancel.clone()).await
        else { panic!("expected suspension in the object default") };
        let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(20), host, limits, cancel).await
        else { panic!("expected completion") };
        assert_eq!(result.logs, logs);
        assert_eq!(value(result), json!(["oops", 11, [2, 3], 31, {"extra": 7}]));
    }
}

#[tokio::test]
async fn destructured_catch_faults_leave_the_handler_and_unwind_finally() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = r#"
        try {
            try { throw 'original'; }
            catch ([x]) { console.log('body'); }
            finally { console.log('cleanup'); }
        } catch ({kind}) { return kind; }
    "#;
    let DurableOutcome::Finished(durable) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected completion after the array pattern mismatch") };
    for result in [run(source).await, durable] {
        assert_eq!(result.logs, ["cleanup"]);
        assert_eq!(value(result), json!("type"));
    }

    let source = r#"
        const fail = () => { throw {message:'replacement', kind:'custom'}; };
        try {
            try { throw {}; }
            catch ({missing = suspend() + fail()}) { console.log('body'); }
            finally { console.log('cleanup'); suspend(); }
        } catch ({message, kind}) { return [message, kind]; }
    "#;
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the catch default") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!(1), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in finally after the replacement fault") };
    let DurableOutcome::Finished(result) = resume_durable(&bytes, host, limits, cancel).await
    else { panic!("expected outer catch to finish") };
    assert_eq!(result.logs, ["cleanup"]);
    assert_eq!(value(result), json!(["replacement", "custom"]));
}

#[tokio::test]
async fn destructured_catch_skips_handler_and_cleanup_after_fatal_default_fault() {
    let source = r#"
        const burn = () => { while (true) {} };
        try {
            try { throw {}; }
            catch ({missing = suspend() + burn()}) { console.log('body'); }
            finally { console.log('cleanup'); }
        } catch { console.log('outer catch'); }
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits { max_steps: Some(500), ..Limits::default() };
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension before hitting the execution limit") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(1), host, limits, cancel).await
    else { panic!("expected a fatal execution limit") };
    assert!(!result.ok);
    assert_eq!(result.error.unwrap().kind, "limit");
    assert!(result.logs.is_empty());
}

#[tokio::test]
async fn finally_uses_its_own_scope_and_abrupt_cleanup_overrides_prior_completion() {
    let result = run(r#"
        const events = [];
        function preserve() {
            try { throw 'try'; }
            catch (error) { events.push(error); return 7; }
            finally { const error = 'cleanup'; events.push(error); }
        }
        function replaceThrow() {
            try { throw 'old'; } finally { return 8; }
        }
        function replaceReturn() {
            try { return 9; } finally { throw 'new'; }
        }
        for (const i of [1, 2]) {
            try { break; } finally { events.push(i); continue; }
        }
        try { replaceReturn(); } catch (error) { events.push(error); }
        try {} finally { events.push('normal'); }
        return [preserve(), replaceThrow(), events];
    "#).await;
    assert_eq!(value(result), json!([7, 8, [1, 2, "new", "normal", "try", "cleanup"]]));
}

#[tokio::test]
async fn finally_resumes_once_with_the_original_return_reference() {
    let source = r#"
        const result = {};
        function f() {
            try {
                suspend();
                return result;
            } finally {
                console.log('enter finally');
                result.answer = suspend();
                console.log('leave finally');
            }
        }
        return f();
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(in_try) = start_durable(
        source, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("expected suspension in try") };
    let snapshot: Value = serde_json::from_slice(&in_try).unwrap();
    assert_eq!(snapshot["heap"]["logs"], json!([]));

    let DurableOutcome::Suspended(in_finally) = resume_durable(
        &in_try, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("expected suspension in finally") };
    let snapshot: Value = serde_json::from_slice(&in_finally).unwrap();
    assert_eq!(snapshot["heap"]["logs"], json!(["enter finally"]));

    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &in_finally, &json!(42), host, limits, cancel,
    ).await else { panic!("expected saved return") };
    assert_eq!(result.logs, ["enter finally", "leave finally"]);
    assert_eq!(value(result), json!({"answer": 42}));
}

#[tokio::test]
async fn finally_checkpoints_preserve_throw_break_and_continue_and_can_override() {
    let cases = [
        ("try { try { throw 'original'; } finally { suspend(); } } catch (e) { return e; }", false, json!("original")),
        ("let n = 0; for (const i of [1, 2]) { try { break; } finally { n += i; suspend(); } n += 10; } return n;", false, json!(1)),
        ("let n = 0; for (const i of [1]) { try { continue; } finally { n += i; suspend(); } n += 10; } return n;", false, json!(1)),
        ("try { throw 'caught'; } catch { suspend(); return 1; } finally { suspend(); return 2; }", true, json!(2)),
    ];
    for (source, suspends_in_catch, expected) in cases {
        let host = Arc::new(Host::default());
        let limits = Limits::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let DurableOutcome::Suspended(mut bytes) = start_durable(
            source, host.clone(), limits.clone(), cancel.clone(),
        ).await else { panic!("expected suspension: {source}") };
        if suspends_in_catch {
            let DurableOutcome::Suspended(in_finally) = resume_durable(
                &bytes, host.clone(), limits.clone(), cancel.clone(),
            ).await else { panic!("expected suspended finally: {source}") };
            bytes = in_finally;
        }
        let DurableOutcome::Finished(result) = resume_durable(&bytes, host, limits, cancel).await
        else { panic!("expected completion after finally: {source}") };
        assert_eq!(value(result), expected, "{source}");
    }
}

#[tokio::test]
async fn finally_does_not_run_after_fatal_runtime_limits() {
    let source = r#"
        try {
            console.log('entered');
            while (true) {}
        } catch { console.log('caught'); }
        finally { console.log('cleanup'); await tools.test.echo({}); }
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits { max_steps: Some(100), ..Limits::default() };
    let cancel = Arc::new(AtomicBool::new(false));
    let ordinary = execute(source, host.clone(), limits.clone(), cancel.clone()).await;
    let DurableOutcome::Finished(durable) = start_durable(source, host.clone(), limits, cancel).await
    else { panic!("expected fatal execution limit") };
    for result in [ordinary, durable] {
        assert!(!result.ok);
        assert_eq!(result.error.unwrap().kind, "limit");
        assert_eq!(result.logs, ["entered"]);
        assert!(result.tool_calls.is_empty());
    }
    assert_eq!(host.started.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sillyscript_preserves_for_of_iteration_snapshot_after_resume() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = "const items = [1, 2, 3]; let total = 0;
        for (const item of items) {
            if (item === 1) { items[1] = 90; suspend(); }
            if (item === 3) break;
            total += item;
        }
        while (total < 4) { total++; if (total === 4) suspend(); }
        return total;";
    let DurableOutcome::Suspended(initial) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected for-of suspension") };
    let DurableOutcome::Suspended(next) = resume_durable(&initial, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected while suspension") };
    let DurableOutcome::Finished(result) = resume_durable(&next, host, limits, cancel).await
    else { panic!("expected completion") };
    assert_eq!(value(result), json!(4));
}

#[tokio::test]
async fn for_await_of_awaits_items_before_binding_in_both_modes() {
    let source = r#"
        async function item(value) { return value; }
        async function reject() { throw 'rejected item'; }
        const rows = [item([1]), item([2]), [3], [4]];
        const saved = [];
        let reads = 0;
        const read = () => { reads++; return rows; };
        for await (let [n] of read()) {
            if (n === 1) rows[1] = [99];
            if (n === 3) continue;
            if (n === 4) break;
            saved.push(() => n);
        }
        let assigned = 0;
        for await (assigned of [item(7)]) {}
        const out = {};
        for await ({x: out.value} of [item({x: assigned})]) {}
        let caught;
        const trace = [];
        try { for await (assigned of [reject(), 50]) trace.push('body'); }
        catch (error) { caught = error; }
        finally { trace.push('finally'); }
        let nonArray;
        try { for await (const n of item([1])) trace.push(n); }
        catch (error) { nonArray = error.kind; }
        return [saved.map(get => get()), reads, out, assigned, caught, trace, nonArray];
    "#;
    let expected = json!([[1, 2], 1, {"value": 7}, 7, "rejected item", ["finally"], "type"]);
    assert_eq!(value(run(source).await), expected);
    let DurableOutcome::Finished(result) = start_durable(
        source, Arc::new(Host::default()), Limits::default(), Arc::new(AtomicBool::new(false)),
    ).await else { panic!("expected the loops to finish") };
    assert_eq!(value(result), expected);
}

#[tokio::test]
async fn for_of_assignment_heads_resume_without_replaying_source_targets_or_writes() {
    let source = r#"
        const seen = [];
        let item = 0;
        for (item of [1, 2, 3, 4]) {
            if (item === 1) continue;
            if (item === 3) break;
            seen.push(item);
        }

        const first = {}, second = {};
        let dest = first, keys = 0;
        const swap = () => { keys++; dest = second; return ''; };
        for (dest[swap() + suspend()] of [7]) {}

        const rows = [{id: 1, data: []}, {id: 2, data: [22]}, {id: 3, data: [33]}, {id: 4, data: [44]}];
        const out = {};
        let reads = 0, id = 0;
        const source = () => { reads++; return rows; };
        const change = () => { id = 10; rows[1] = {id: 99, data: [99]}; return 1; };
        for ({id, data: [out[id] = change() + suspend()]} of source()) {
            if (id === 10) continue;
            seen.push(id);
            if (id === 3) break;
        }

        const fixed = 0;
        let error;
        try { for ([id, fixed] of [[8, 9], [10, 11]]) seen.push('unreachable'); }
        catch (caught) { error = caught.kind; }
        return [item, keys, first, second, reads, seen, out, id, error];
    "#;
    let ordinary = source.replace("swap() + suspend()", "swap() + 'value'")
        .replace("change() + suspend()", "change() + 6");
    let expected = json!([3, 1, {"value": 7}, {}, 1, [2, 2, 3], {"1": 7, "2": 22, "3": 33}, 8, "binding"]);
    assert_eq!(value(run(&ordinary).await), expected);

    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the bare member's key") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!("value"), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in the nested member's default") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(6), host, limits, cancel).await
    else { panic!("expected the assignment loops to finish") };
    assert_eq!(value(result), expected);
}

#[tokio::test]
async fn for_of_array_patterns_keep_fresh_scope_and_snapshot_membership() {
    let source = r#"
        const rows = [[1, 0], [2, 0, 20, 21], [3, 0, 30], [4, 0, 40], [5], [6]];
        const keep = [];
        for (let [id, , n = id + 9, ...tail] of rows) {
            if (id === 1) rows[1] = [99];
            if (id === 3) continue;
            if (id === 5) break;
            id += 10;
            keep.push(() => [id, n, tail]);
        }
        return keep.map(read => read());
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let ordinary = run(source).await;
    let DurableOutcome::Finished(durable) = start_durable(source, host, limits, cancel).await
    else { panic!("expected the loop to finish") };
    for result in [ordinary, durable] {
        assert_eq!(value(result), json!([[11, 10, []], [12, 20, [21]], [14, 40, []]]));
    }
}

#[tokio::test]
async fn for_of_object_pattern_resumes_defaults_without_replaying_extraction_or_effects() {
    let source = r#"
        const row = {id: 1, cells: [undefined, 2], extra: 3};
        const rows = [row, {id: 2, cells: [4, 5], fallback: 6}];
        let reads = 0;
        const source = () => { reads++; return rows; };
        const mutate = () => {
            row.id = 99;
            row.cells[0] = 99;
            row.cells[1] = 7;
            row.extra = 8;
            rows[1] = {id: 99};
            return 1;
        };
        const keep = [];
        for (const {id, cells: [n = id + mutate() + (await tools.test.echo(3)) + suspend(), ...tail],
                    fallback = suspend(), ...rest} of source()) {
            keep.push(() => [id, n, tail, fallback, rest]);
        }
        return [reads, keep.map(read => read())];
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the array default") };
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
    let resumed = Arc::new(Host::default());
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!(10), resumed.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the object default") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(20), resumed.clone(), limits, cancel).await
    else { panic!("expected the loop to finish") };
    assert_eq!(resumed.started.load(Ordering::SeqCst), 0);
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(value(result), json!([1, [[1, 15, [7], 20, {"extra": 8}], [2, 4, [5], 6, {}]]]));
}

#[tokio::test]
async fn fatal_error_in_resumed_for_of_default_skips_body_catch_and_finally() {
    let source = r#"
        const burn = () => { while (true) {} };
        try {
            for (const [n = suspend() + burn()] of [[]]) console.log('body');
        } catch { console.log('caught'); }
        finally { console.log('cleanup'); }
    "#;
    let host = Arc::new(Host::default());
    let limits = Limits { max_steps: Some(500), ..Limits::default() };
    let cancel = Arc::new(AtomicBool::new(false));
    let DurableOutcome::Suspended(bytes) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension before burning fuel") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(1), host, limits, cancel).await
    else { panic!("expected fatal execution limit") };
    assert!(!result.ok);
    assert_eq!(result.error.unwrap().kind, "limit");
    assert!(result.logs.is_empty());
}

#[tokio::test]
async fn sillyscript_resumes_expression_without_repeating_left_operand() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let code = "return (await tools.test.echo({n: 6})).n * (suspend().factor + ((false && suspend()) ? 1 : 0));";
    let DurableOutcome::Suspended(bytes) = start_durable(code, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected initial suspension") };
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!({"factor": 7}), host.clone(), limits, cancel).await
    else { panic!("a short-circuited operand must not suspend") };
    assert_eq!(value(result), json!(42));
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn optional_chain_resumes_keys_arguments_and_active_calls_without_replay() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let code = r#"
        const trace = [];
        function read(text) { trace.push('call'); return {out: text.slice(suspend())}; }
        function base() { trace.push('base'); return {read}; }
        function key() { trace.push('key'); return suspend(); }
        function arg() { trace.push('arg'); return suspend(); }
        const out = base()?.[key()]?.(arg()).out;
        return [out, trace.join(',')];
    "#;
    let DurableOutcome::Suspended(bytes) = start_durable(code, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in key") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!("read"), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension in argument") };
    let DurableOutcome::Suspended(bytes) = resume_durable_with_value(&bytes, &json!("hello"), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected suspension inside the optional call") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(1), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected completion") };
    assert_eq!(value(result), json!(["ello", "base,key,arg,call"]));

    let DurableOutcome::Suspended(bytes) = start_durable(
        "const xs = []; xs?.push?.(suspend()); return xs;", host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("expected suspension with a saved bound method") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(3), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected completion") };
    assert_eq!(value(result), json!([3]));

    let DurableOutcome::Suspended(bytes) = start_durable(
        "return suspend()?.[suspend()].f(suspend()) ?? 42;", host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("expected suspension in base") };
    let DurableOutcome::Finished(result) = resume_durable(&bytes, host, limits, cancel).await
    else { panic!("resumed nullish base must skip remaining suspension points") };
    assert_eq!(value(result), json!(42));
}

#[tokio::test]
async fn sillyscript_host_pause_stops_before_the_next_statement() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let pause = PauseHandle::default();
    pause.request();
    let DurableOutcome::Suspended(bytes) = start_durable_with_pause(
        "return await tools.test.echo({n: 6});", host.clone(), limits.clone(), cancel.clone(), &pause,
    ).await else { panic!("expected host-requested suspension") };
    assert_eq!(host.started.load(Ordering::SeqCst), 0);
    let DurableOutcome::Finished(result) = resume_durable(&bytes, host.clone(), limits, cancel).await
    else { panic!("expected completion") };
    assert_eq!(value(result), json!({"n": 6}));
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn sillyscript_group_by_resumes_without_revisiting_rows() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let code = "const rows = [{n: 1}, {n: 2}, {n: 3}];
        const groups = Object.groupBy(rows, (row, index) => {
            console.log(row.n);
            return index === 1 ? suspend() : 'odd';
        });
        return [groups.odd.map(row => row.n), groups.even[0] === rows[1]];";
    let DurableOutcome::Suspended(bytes) = start_durable(code, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected a suspended grouping callback") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!("even"), host, limits, cancel).await
    else { panic!("expected completion") };
    assert_eq!(result.logs, ["1", "2", "3"]);
    assert_eq!(value(result), json!([[1, 3], true]));
}

#[tokio::test]
async fn sillyscript_restores_nested_function_activations() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let code = "function offset(n) { return n + suspend(); }
        async function run() {
            const item = await tools.test.echo({n: 6});
            return offset(item.n) * 2;
        }
        return 1 + await run();";
    let DurableOutcome::Suspended(bytes) = start_durable(code, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected a saved function activation") };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&bytes, &json!(4), host.clone(), limits, cancel).await
    else { panic!("expected completion") };
    assert_eq!(value(result), json!(21));
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn sillyscript_preserves_loop_header_phase_across_checkpoints() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = "let count = 0;
        for (let i = suspend(); i < suspend(); i += suspend()) {
            count += (await tools.test.echo({i})).i;
        }
        for (const n of suspend()) count += n;
        return count;";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await;
    for input in [json!(2), json!(4), json!(3), json!(4), json!([7, 11])] {
        let DurableOutcome::Suspended(bytes) = outcome else { panic!("expected a loop-header checkpoint") };
        outcome = resume_durable_with_value(&bytes, &input, host.clone(), limits.clone(), cancel.clone()).await;
    }
    let DurableOutcome::Finished(result) = outcome else { panic!("expected completion") };
    assert_eq!(value(result), json!(20));
    assert_eq!(host.started.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn sillyscript_resumes_computed_assignment_target_without_replaying_the_base() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = "const row = {n: 3};
        const rows = [row];
        function base() { console.log('base'); return 0; }
        const old = rows[base()][suspend()]++;
        function rhs() { rows[0] = {n: 100}; row.n = 50; return suspend(); }
        const key = 'n';
        rows[0][key] += rhs();
        return [old, row[suspend()]++, row.n, rows[0].n];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await;
    for input in [json!("n"), json!(4), json!("n")] {
        let DurableOutcome::Suspended(bytes) = outcome else { panic!("expected an expression checkpoint") };
        outcome = resume_durable_with_value(&bytes, &input, host.clone(), limits.clone(), cancel.clone()).await;
    }
    let DurableOutcome::Finished(result) = outcome else { panic!("expected completion") };
    assert_eq!(result.logs, ["base"]);
    assert_eq!(value(result), json!([3, 8, 9, 100]));
}

#[tokio::test]
async fn delete_removes_only_own_properties_and_preserves_guards() {
    let code = r#"
        const root = {child: {drop: undefined, keep: 3}, items: [4]};
        const alias = root.child;
        const trace = [];
        function mark(label, key) { trace.push(label); return key; }
        function remove(target, key) {
            try { return delete target[key]; } catch (err) { return err.kind; }
        }
        const present = Object.hasOwn(alias, 'drop');
        const removed = delete root[mark('base', 'child')][mark('key', 'drop')];
        const absent = delete alias.drop;
        const blocked = remove(alias, 'proto' + 'type');
        const array = remove(root.items, '0');
        const capability = remove(Math, 'abs');
        try { throw {message:'original'}; } catch (err) {
            return [present, removed, absent, 'drop' in alias, alias, trace,
                    blocked, array, root.items.length, 0 in root.items, Object.hasOwn(root.items, '0'),
                    remove(root.items, 'length'), capability, remove(err, 'message'), String(err)];
        }
    "#;
    assert_eq!(value(run(code).await), json!([
        true, true, true, false, {"keep": 3}, ["base", "key"],
        "security", true, 1, false, false, "unsupported", "security", true, "[object Object]"
    ]));
}

#[tokio::test]
async fn delete_rejects_invalid_targets_before_effects() {
    for code in [
        "const obj = {}; delete obj;",
        "const obj = {}; delete obj?.x;",
        "const obj = {}; delete (obj?.x).y;",
        "function get() { return {}; } delete get().x;",
        "const obj = {}; delete obj['__proto__'];",
        "delete tools.test.echo;",
        "const items = [4]; delete items.length;",
        "const items = [4]; delete items['00'];",
    ] {
        let result = run(&format!("await tools.test.echo({{}}); {code}")).await;
        assert!(!result.ok, "accepted {code}");
        assert!(result.tool_calls.is_empty(), "ran a tool before rejecting {code}");
    }
    let code = format!("const obj = {{}}; {}", "delete obj.x; ".repeat(257));
    let result = run(&code).await;
    assert_eq!(result.error.unwrap().kind, "limit");
}

#[tokio::test]
async fn delete_resumes_a_computed_key_without_replaying_or_rereading_the_base() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let code = r#"
        const root = {child: {drop: 1}};
        const original = root.child;
        const trace = [];
        function baseKey() { trace.push('base'); return 'child'; }
        function key() { trace.push('key'); root.child = {drop: 2}; return suspend(); }
        const removed = delete root[baseKey()][key()];
        return [removed, original, root.child, trace];
    "#;
    let outcome = start_durable(code, host.clone(), limits.clone(), cancel.clone()).await;
    let DurableOutcome::Suspended(bytes) = outcome else { panic!("expected a delete key checkpoint") };
    let outcome = resume_durable_with_value(&bytes, &json!("drop"), host, limits, cancel).await;
    let DurableOutcome::Finished(result) = outcome else { panic!("expected completion") };
    assert_eq!(value(result), json!([true, {}, {"drop": 2}, ["base", "key"]]));
}

#[tokio::test]
async fn sillyscript_resumes_array_iterations_without_replaying_callbacks() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = "const a = [1, 2, 3];
        const trace = [];
        function receiver() { trace.push('receiver'); return a; }
        const mapped = receiver().map((x, i, original) => {
            trace.push(x);
            if (i === 1) { original[2] = 30; return x + suspend(); }
            return x;
        });
        function check(x) { trace.push(x); return x === 2 ? suspend() : false; }
        const filtered = a.filter(check), found = a.find(check), index = a.findIndex(check);
        const some = a.some(check), every = a.every(x => {
            trace.push(x); return x === 2 ? suspend() : true;
        });
        const flat = a.flatMap(x => x === 2 ? suspend() : [x]);
        const sum = a.reduce((acc, x, i) => i === 2 ? acc + x + suspend() : acc + x);
        return [mapped, filtered, found, index, some, every, flat, sum, trace];";
    let mut outcome = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await;
    for input in [json!(10), json!(true), json!(true), json!(true), json!(true), json!(false), json!([20, 21]), json!(7)] {
        let DurableOutcome::Suspended(bytes) = outcome else { panic!("expected an array callback checkpoint") };
        outcome = resume_durable_with_value(&bytes, &input, host.clone(), limits.clone(), cancel.clone()).await;
    }
    let DurableOutcome::Finished(result) = outcome else { panic!("expected completion") };
    assert_eq!(value(result), json!([
        // map captures length, not values: the next read sees original[2] = 30.
        [1, 12, 30], [2], 2, 1, true, false, [1, 20, 21, 30], 40,
        ["receiver", 1, 2, 30, 1, 2, 30, 1, 2, 1, 2, 1, 2, 1, 2]
    ]));
}

#[tokio::test]
async fn sillyscript_to_sorted_resumes_comparisons_without_replay() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = r#"
        const source = [{id: 'b', rank: 2}, {id: 'a', rank: 1},
                        {id: 'd', rank: 2}, {id: 'c', rank: 1}, undefined];
        const trace = [];
        const sort = source.toSorted;
        const sorted = sort((left, right) => {
            const pair = left.id + right.id;
            trace.push(pair);
            if (pair === 'dc') {
                source[0].changed = true;
                source[0] = {id: 'replacement', rank: 0};
                source.push({id: 'extra', rank: 0});
                return suspend();
            }
            if (pair === 'bd') return suspend();
            return left.rank - right.rank;
        });
        return [sorted !== source, sorted.map(x => x?.id ?? null), sorted[2].changed,
                source.map(x => x?.id ?? null), trace,
                Object.hasOwn(sorted, 4) && sorted[4] === undefined,
                Object.hasOwn(source, 4) && source[4] === undefined];
    "#;
    let mut outcome = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await;
    for comparison in [json!(1), json!(0)] {
        let DurableOutcome::Suspended(bytes) = outcome else { panic!("expected a comparator checkpoint") };
        outcome = resume_durable_with_value(&bytes, &comparison, host.clone(), limits.clone(), cancel.clone()).await;
    }
    let DurableOutcome::Finished(result) = outcome else { panic!("expected sorted result") };
    assert_eq!(value(result), json!([
        true, ["a", "c", "b", "d", null], true,
        ["replacement", "a", "d", "c", null, "extra"], ["ba", "dc", "ac", "bc", "bd"], true, true
    ]));
}

#[tokio::test]
async fn sillyscript_resumes_nested_bound_array_callback_and_propagates_its_throw() {
    let host = Arc::new(Host::default());
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = "const trace = [];
        const inner = [1, 2].map;
        function first(x) { trace.push(x); return x; }
        function second(x) { trace.push(x + 10); throw suspend(); }
        function unreachable(x) { trace.push(x + 100); return x; }
        try { return [first, second, unreachable].map(inner); }
        catch (error) { return [error, trace]; }";
    let outcome = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await;
    let DurableOutcome::Suspended(bytes) = outcome else { panic!("expected a nested callback checkpoint") };
    let outcome = resume_durable_with_value(&bytes, &json!("stop"), host, limits, cancel).await;
    let DurableOutcome::Finished(result) = outcome else { panic!("expected completion") };
    assert_eq!(value(result), json!(["stop", [1, 2, 11]]));
}

#[tokio::test]
async fn functional_core() {
    assert_eq!(value(run("const a = [1,2,3,4]; const b = a.filter(x => x % 2 === 0).map(x => x * 3); return {b, sum: b.reduce((a,b) => a+b,0), text:b.join('-')};").await),json!({"b":[6,12],"sum":18,"text":"6-12"}));
    assert_eq!(value(run("let total=0; for(let i=0;i<5;i++){if(i===2)continue;total+=i;} for(const x of [3,4]){total+=x;} let n=0;while(n<3){n++;if(n===2)break;} return total+n;").await),json!(17));
    assert_eq!(value(run("function add(x){return y=>x+y;} const f=add(4); return [f(3), !false, 2**3, null ?? 5, true?1:2];").await),json!([7,true,8,5,1]));
}
#[tokio::test]
async fn data_builtins() {
    assert_eq!(value(run("const x=JSON.parse('{\"a\":2}'); return [Object.keys(x),Object.values(x),Object.fromEntries(Object.entries(x)),JSON.stringify(x),Math.floor(2.9),' AbC '.trim().toLowerCase(), 'ab'.repeat(2)];").await),json!([["a"],[2],{"a":2},"{\"a\":2}",2,"abc","abab"]));
    assert_eq!(value(run("return [[1,2].flatMap(x=>[x,x+1]),[1,2,3].slice(-2),[1,2].find(x=>x===2),[1,2].includes(3),[1,2].every(x=>x>0),'a,b'.split(',')];").await),json!([[1,2,2,3],[2,3],2,false,true,["a","b"]]));
    assert_eq!(
        value(run("let x={a:[1,2]}; x.a[0]=7; return x;").await),
        json!({"a":[7,2]})
    );
}
#[tokio::test]
async fn dependent_and_reusable_promises() {
    let r=run("const p=tools.test.echo({x:3});const a=await p;const b=await p; return await tools.test.echo({sum:a.x+b.x});").await;
    assert_eq!(r.tool_calls.len(), 2);
    assert!(r.tool_calls.iter().all(|r| r.status == "completed"));
    assert_eq!(value(r), json!({"sum":6}));
}
#[tokio::test]
async fn parallel_tools_and_async_callbacks() {
    let host = Arc::new(Host::default());
    let limits = Limits {
        concurrency: 2,
        ..Limits::default()
    };
    let r=execute("return await Promise.all([1,2,3,4].map(async x => { const a=await tools.test.delay({x});return a.x*2; }));",host.clone(),limits,Arc::new(AtomicBool::new(false))).await;
    assert_eq!(value(r), json!([2, 4, 6, 8]));
    assert_eq!(host.peak.load(Ordering::SeqCst), 2);
    assert_eq!(host.active.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn discovery_and_errors() {
    let r = value(
        run("return search({query:'test',namespace:'test',limit:2,offset:1});").await,
    );
    assert_eq!(r["total"], 3);
    assert_eq!(r["tools"][0]["path"], "tools.test.delay");
    assert_eq!(r["nextOffset"], Value::Null);
    assert_eq!(
        value(run("try {await tools.test.fail({});}catch(e){return e.message;}").await),
        json!("test failure")
    );
    let r=value(run("return await Promise.allSettled([tools.test.echo({x:1}),tools.test.fail({})]);").await);
    assert_eq!(r[0]["status"], "fulfilled");
    assert_eq!(r[1]["status"], "rejected");
    assert_eq!(
        value(run("try {throw 'ouch';}catch(e){return e;}").await),
        json!("ouch")
    );
    assert!(!run("return tools.test.unavailable({});").await.ok);
}
#[tokio::test]
async fn unsupported_program_has_no_effects() {
    for suffix in [
        "class X { method() { return tools.constructor; } }",
        "import x from 'x';",
        "return /abc/z;",
        "const {x}=''.push(1);",
        "function base() { return {}; } base()[suspend()] += suspend();",
        "return new Date();",
        "return tools.constructor;",
    ] {
        let host = Arc::new(Host::default());
        let code = format!("await tools.test.echo({{}});{suffix}");
        let r = execute(
            &code,
            host.clone(),
            Limits::default(),
            Arc::new(AtomicBool::new(false)),
        )
        .await;
        assert!(!r.ok, "{suffix}");
        assert_eq!(host.started.load(Ordering::SeqCst), 0, "{suffix}");
    }
    assert_eq!(run("return (;").await.error.unwrap().kind, "syntax");
}
#[tokio::test]
async fn limits_are_not_catchable() {
    let host = Arc::new(Host::default());
    let limits = Limits {
        max_steps: Some(250),
        ..Limits::default()
    };
    let r = execute(
        "try{while(true){}}catch(e){return 1;}",
        host,
        limits,
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "limit");
    assert!(!run("return 'x'.repeat(1000000000);").await.ok);
    let r = execute(
        "return 'x'.repeat(1000);",
        Arc::new(Host::default()),
        Limits {
            max_data_bytes: Some(512),
            ..Limits::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    assert!(!r.ok);
    assert!(!run("return 1/0;").await.ok);
    assert!(!run("function f(){return f();} return f();").await.ok);
}
#[tokio::test]
async fn cancellation_timeout_and_pending_cleanup() {
    let host = Arc::new(Host::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        c.store(true, Ordering::SeqCst);
    });
    let r = execute(
        "try{return await tools.test.delay({});}catch(e){return 1;}",
        host.clone(),
        Limits::default(),
        cancel,
    )
    .await;
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "cancelled");
    assert_eq!(host.active.load(Ordering::SeqCst), 0);
    let r = execute(
        "return await tools.test.delay({});",
        host.clone(),
        Limits {
            wall_clock: Some(Duration::from_millis(10)),
            ..Limits::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    assert!(!r.ok);
    assert_eq!(r.error.unwrap().kind, "timeout");
    assert_eq!(host.active.load(Ordering::SeqCst), 0);
    let r = execute(
        "tools.test.delay({});return 7;",
        host.clone(),
        Limits::default(),
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    assert_eq!(value(r.clone()), json!(7));
    assert_eq!(r.tool_calls[0].status, "interrupted");
    let finished = host.finished.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(host.finished.load(Ordering::SeqCst), finished);
}
#[tokio::test]
async fn security_and_isolation() {
    for code in [
        "tools = {};return 1;",
        "const tools={};return 1;",
        "const t=tools; t.test.echo=1;return 1;",
        "const t=JSON; t.parse=1;return 1;",
        "return {}['con'+'structor'];",
        "return JSON.parse('{\"__proto__\":1}');",
        "return globalThis;",
        "return process;",
        "return eval('1');",
    ] {
        assert!(!run(code).await.ok, "{code}");
    }
    assert_eq!(value(run("let x=1; x+=3; return x;").await), json!(4));
    assert!(!run("return x;").await.ok);
}
#[tokio::test]
async fn retained_output_and_log_bounds() {
    let limits = Limits {
        max_log_bytes: 16,
        max_output_bytes: 32,
        ..Limits::default()
    };
    let r = execute(
        "console.log('a'.repeat(100));return 'b'.repeat(100);",
        Arc::new(Host::default()),
        limits,
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    assert!(!r.ok);
    assert!(r.truncated);
    assert!(r.logs.iter().map(String::len).sum::<usize>() <= 16);
    assert_eq!(r.value, Value::Null);
    let limits = Limits {
        max_calls: 1,
        ..Limits::default()
    };
    let r = execute(
        "try{await tools.test.echo({});await tools.test.echo({});}catch(e){return 1;}",
        Arc::new(Host::default()),
        limits,
        Arc::new(AtomicBool::new(false)),
    )
    .await;
    assert!(!r.ok);
}
