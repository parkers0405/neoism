//! Exercise ordinary execution and snapshot restoration without a model or external tools.
#![recursion_limit = "256"]

use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, DurableOutcome, Limits, ToolDescriptor,
    ToolHost,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        Vec::new()
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        unreachable!("empty tool catalog")
    }
}

#[derive(Default)]
struct RecordedHost {
    writes: AtomicUsize,
    reads: AtomicUsize,
}

impl ToolHost for RecordedHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        ["native.record", "provider.lookup"]
            .into_iter()
            .map(|path| ToolDescriptor {
                path: path.into(),
                description: "Local smoke fixture".into(),
                signature: format!("tools.{path}(input)"),
            })
            .collect()
    }

    fn call(&self, path: String, input: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        match (path.as_str(), input) {
            ("native.record", input) if input == json!({"name": "fixture"}) => {
                self.writes.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(json!({"recordId": 31})) })
            }
            ("provider.lookup", input) if input == json!({"id": 31, "flag": true}) => {
                self.reads.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(json!({"found": true})) })
            }
            _ => Box::pin(async { Err("unexpected fixture call".into()) }),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = r#"
        const a = [1, 2, 1];
        const trace = [];
        const each = a.forEach;
        const output = each((x, i, rows) => trace.push([x, i, rows === a]));
        let outOfRange = false;
        try { a.with(-4, 0); } catch ({kind}) { outOfRange = kind === 'range'; }
        const keys = [];
        const data = {value: 7};
        const alias = data;
        const previous = data[(keys.push('key'), 'value')]++;
        const next = --alias.value;
        for (const ch of 'a🌻') keys.push(ch);
        function* values() { yield 4; yield 5; yield 6; }
        const cursor = values();
        const yielded = [];
        for (const n of cursor) {
            if (n === 4) continue;
            yielded.push(n);
            break;
        }
        const work = Promise.resolve(8);
        const adopted = Promise.try(() => work);
        const rejected = Promise.try(() => { throw 'fixture'; });
        const wrapped = Promise.try((x, y) => x + y, 2, 5);
        const expression = RegExp('^abc$', 'i');
        const copy = new RegExp(expression);
        const helpers = { twice(n) { return n * 2; }, async plus(n) { return n + 1; } };
        const stack = [1, 2];
        const stackAlias = stack;
        const pop = stack.pop;
        const popped = [pop(), stackAlias.pop(), pop() === undefined, stack.length];
        const queue = [3, 4];
        const queueAlias = queue;
        const newLength = queue.unshift(1, 2);
        const firstOut = queue.shift();
        const sameArray = queue.reverse() === queueAlias;
        const ranges = [1, 2, 3, 4];
        const overlapped = ranges.copyWithin(1, 0, 3) === ranges;
        let cycleRejected = false;
        try { ranges.fill(ranges, 0, 2); }
        catch (error) { cycleRejected = error.kind === 'security'; }
        const unchanged = ranges.join(',') === '1,1,2,3';
        const filled = ranges.fill(9, -2, -1) === ranges;
        const spliced = [1, 2, 3, 4];
        const removed = spliced.splice(-3, 2, 8, 9, 10);
        const noop = spliced.splice();
        let spliceRejected = false;
        try { spliced.splice(0, 2, spliced); }
        catch (error) { spliceRejected = error.kind === 'security'; }
        let atomicInsert = false;
        try { queue.unshift(0, queueAlias); }
        catch (error) { atomicInsert = error.kind === 'security'; }
        return [a.at(-2), a.at(3) === undefined, a.with(-1, 7), [1, 2, 3].toReversed(), a,
                a.includes(2, 2), a.indexOf(1, -1), a.lastIndexOf(1),
                a.lastIndexOf(1, undefined), a.lastIndexOf(1, -4),
                a.findLast(x => x < 2), a.findLastIndex(x => x < 2),
                a.reduceRight((n, x) => 10 * n + x, 3), output === undefined, trace, outOfRange,
                previous, next, keys, ' a '.trimStart(), ' a '.trimEnd(), yielded, cursor.next().done,
                Array.isArray(yielded), Array.isArray({length: 0}), Array.of(3),
                adopted !== work, await adopted, await rejected.catch(e => e.value), await wrapped,
                [1, [2, [3]]].flat(2), [[4]].flat(0), a.toSpliced(-2, 1, 8, 9),
                a.toSpliced(1), a.toSpliced(1, undefined, 4), a.toSpliced(),
                'x'.padStart(4, 'ab'), 'x'.padEnd(3), '\uFEFFx '.trimLeft(), ' x '.trimRight(),
                'a-a'.replaceAll('a', '[$&]$$'), 'ab'.replaceAll('', '.'), "abc".replaceAll("b", "$`-$'-$1"),
                expression === RegExp(expression), copy !== expression, copy.test('ABC'), await helpers.plus(helpers.twice(4)), popped,
                'abc'.substring(3, 1), 'abc'.includes('a', 1), 'abc'.startsWith('b', 1), 'abc'.endsWith('b', 2),
                'abc'.at(-2), 'abc'.at(3) === undefined, 'abc'.charAt(9), 'abc'.codePointAt(1),
                RegExp().source, RegExp('/[/]', 'ui').source, RegExp('x', 'ui').flags,
                expression.ignoreCase, expression.global, Number.isNaN(Number('NaN')),
                Number.isNaN('no'), Number.isSafeInteger(9007199254740991),
                Number.isSafeInteger(9007199254740991 + 1), Number.isSafeInteger('3'),
                Math.sin(0), Math.log2(32), Math.cbrt(-8), Math.sign(-5),
                Math.atan2(Math.round(-0.5), -1) < 0, Math.atan2(Math.min(0, -0), -1) < 0, Math.atan2(Math.max(-0, 0), -1) > 0,
                Number.isNaN(Math.max(Number('NaN'), 2)), Math.min() > 100, Math.max() < -100,
                'aaaa'.lastIndexOf('aa'), 'aaaa'.lastIndexOf('aa', 1), '🌻a🌻'.lastIndexOf('🌻'),
                'abc'.lastIndexOf('', undefined), 'abc'.lastIndexOf('b', -1),
                Number.parseInt(' -0x2f!'), Number.parseInt('101px', 2), Number.parseInt('10', '0x100000002'),
                Number.parseFloat(' +.25e2units'), Number.parseFloat('1e+'), Number.isNaN(Number.parseFloat('.')),
                Number.MAX_SAFE_INTEGER, Number.MIN_VALUE > 0, Number.isNaN(Number.NaN),
                Math['PI'] > 3 && Math.PI < 4, Math.log(1) < Math.LN2,
                Math.hypot(3, 4, 12) === 13, Math.hypot() === 0,
                Math.hypot(Number.NaN, Number.POSITIVE_INFINITY) === Number.POSITIVE_INFINITY,
                Math.clz32(1) === 31, Math.clz32() === 32, Math.imul(4294967295, 5) === -5,
                newLength, firstOut, sameArray, atomicInsert, queueAlias,
                Array.from(a) !== a, Array.from('a🌻', (ch, i) => [i, ch]),
                '🌻x'.charCodeAt(0), '🌻x'.charCodeAt(1), '🌻x'.charCodeAt(2), Number.isNaN('🌻x'.charCodeAt(3)),
                Object.is(Number.NaN, Math.sqrt(-1)), Object.is(0, -0), Object.is(queue, queueAlias), Object.is([], []),
                Object.is(Object.is, Object.is), 'left'.concat('-', 2, null, undefined),
                overlapped, cycleRejected, unchanged, filled, ranges, removed, noop, spliceRejected, spliced,
                'a-a'.replace('a', '[$&]$$'), 'ab'.replace('', '.'), 'abc'.replace('z', '$&'),
                Array.from({0: 'first', 2: 'third', length: 3.9}, (item, i) => [item ?? null, i]),
                Array.from({length: -1}).length,
                Object.keys(Array.from({length: 12})), Object.values([3, 4]), Object.entries([3, 4])];
    "#;
    let expected = json!([
        2, true, [1, 2, 7], [3, 2, 1], [1, 2, 1], false, 2, 2, 0, -1,
        1, 2, 3121, true, [[1, 0, true], [2, 1, true], [1, 2, true]], true,
        7, 7, ["key", "a", "🌻"], "a ", " a", [5], true, true, false, [3], true, 8, "fixture", 7,
        [1, 2, 3], [[4]], [1, 8, 9, 1], [1], [1, 4, 2, 1], [1, 2, 1], "abax", "x  ", "x ", " x",
        "[a]$-[a]$", ".a.b.", "aa-c-$1c", true, true, true, 9, [2, 1, true, 0],
        "bc", false, true, true, "b", true, "", 98, "(?:)", "\\/[/]", "iu", true, false,
        true, false, true, false, false, 0, 5, -2, -1, true, true, true, true, true, true,
        2, 1, 2, 3, -1, -47, 5, 2, 25, 1, true, 9007199254740991_i64, true, true, true, true,
        true, true, true, true, true, true, 4, 1, true, true, [4, 3, 2], true, [[0, "a"], [1, "🌻"]],
        55356, 57147, 120, true, true, false, true, false, true, "left-2nullundefined",
        true, true, true, true, [1, 1, 9, 3], [2, 3], [], true, [1, 8, 9, 10, 4], "[a]$-a", ".ab", "abc",
        [["first", 0], [null, 1], ["third", 2]], 0,
        ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11"], [3, 4], [["0", 3], ["1", 4]]
    ]);
    let plain = execute(source, host.clone(), limits.clone(), cancel.clone()).await;
    assert!(plain.ok, "{:?}", plain.error);
    assert_eq!(plain.value, expected);
    let DurableOutcome::Finished(durable) =
        start_durable(source, host.clone(), limits.clone(), cancel.clone()).await
    else {
        panic!("unexpected pause");
    };
    assert!(durable.ok, "{:?}", durable.error);
    assert_eq!(durable.value, expected);

    let assign_cycle = r#"
        const target = {};
        const alias = target;
        let rejected = false;
        try { Object.assign(target, {first: 1}, {loop: alias}); }
        catch (error) { rejected = error.kind === 'security'; }
        let rejectedReplacer = false;
        try { JSON.stringify({secret: 'hidden'}, async () => undefined); }
        catch (error) { rejectedReplacer = error.kind === 'unsupported'; }
        let rejectedReviver = false;
        try { JSON.parse('{"secret":1}', String); }
        catch (error) { rejectedReviver = error.kind === 'unsupported'; }
        const filtered = JSON.stringify({id: 1, internal: 2n}, ['id']);
        return [rejected, target.first, Object.hasOwn(target, 'loop'), rejectedReplacer, rejectedReviver, filtered];
    "#;
    let plain = execute(assign_cycle, host.clone(), limits.clone(), cancel.clone()).await;
    assert!(plain.ok, "{:?}", plain.error);
    assert_eq!(plain.value, json!([true, 1, false, true, true, "{\"id\":1}"]));
    let DurableOutcome::Finished(durable) =
        start_durable(assign_cycle, host.clone(), limits.clone(), cancel.clone()).await
    else {
        panic!("unexpected pause during Object.assign");
    };
    assert!(durable.ok, "{:?}", durable.error);
    assert_eq!(durable.value, plain.value);

    let capped = Limits { max_output_bytes: 32, ..limits.clone() };
    let too_pretty = "return JSON.stringify([[[1]]], null, 10);";
    let plain = execute(too_pretty, host.clone(), capped.clone(), cancel.clone()).await;
    assert!(!plain.ok);
    assert_eq!(plain.error.as_ref().map(|error| error.kind.as_str()), Some("limit"));
    let DurableOutcome::Finished(durable) =
        start_durable(too_pretty, host.clone(), capped, cancel.clone()).await
    else {
        panic!("unexpected pause for oversized JSON formatting");
    };
    assert!(!durable.ok);
    assert_eq!(durable.error.as_ref().map(|error| error.kind.as_str()), Some("limit"));

    let source = r#"
        const a = [1, 2, 3];
        const trace = [];
        const reduced = a.reduceRight((acc, value, index) => {
            trace.push(index);
            if (index === 1) return acc + value + suspend();
            return acc + value;
        }, 0);
        const found = a.findLastIndex((value, index) => {
            trace.push(index);
            return index === 1 ? suspend() : false;
        });
        const visits = [];
        const data = {word: 10};
        let old = 0;
        for await (const ch of 'ab') {
            visits.push(ch);
            if (ch === 'a') old = data[(visits.push('key'), suspend())]++;
        }
        let pulls = 0;
        function* values(p) { pulls++; yield p; pulls++; yield 2; pulls++; yield 3; }
        const g = values(Promise.resolve(1));
        const generated = [];
        outer: for await (const n of g) {
            generated.push(n);
            if (n === 1) { generated.push(suspend()); continue outer; }
            break;
        }
        const wrapped = await Promise.try(() => {
            visits.push('wrapped');
            return Promise.try(() => suspend());
        });
        const Pattern = RegExp;
        const matched = new Pattern('^a$', suspend()).test('A');
        const stack = [5];
        let stale = false;
        try { stack[0] = (stack.pop(), suspend()); }
        catch (error) { stale = error.kind === 'unsupported'; }
        return [reduced, found, trace, visits, old, data.word, generated, pulls, g.next().done, wrapped, matched, stale, stack.length];
    "#;
    let mut outcome = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await;
    for input in [json!(7), json!(true), json!("word"), json!("resumed"), json!(21), json!("i"), json!(6)] {
        let DurableOutcome::Suspended(snapshot) = outcome else {
            panic!("expected a callback checkpoint");
        };
        outcome = resume_durable_with_value(&snapshot, &input, host.clone(), limits.clone(), cancel.clone()).await;
    }
    let DurableOutcome::Finished(result) = outcome else {
        panic!("unexpected pause");
    };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([13, 1, [2, 1, 0, 2, 1], ["a", "key", "b", "wrapped"], 10, 11, [1, "resumed", 2], 2, true, 21, true, true, 0]));

    let sorting = r#"
        const values = [2, 1];
        const alias = values;
        let visits = 0;
        const result = values.sort((a, b) => { visits++; return a - b + suspend(); });
        return [result === alias, alias, visits];
    "#;
    let DurableOutcome::Suspended(snapshot) =
        start_durable(sorting, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected checkpoint inside sort comparator"); };
    let DurableOutcome::Finished(result) =
        resume_durable_with_value(&snapshot, &json!(0), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("sort comparator was repeated"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([true, [1, 2], 1]));

    let from_generator = r#"
        let pulls = 0;
        function* values() { pulls++; yield 1; pulls++; yield 2; return 99; }
        const seen = [];
        const mapped = Array.from(values(), (item, index) => {
            seen.push(pulls);
            return item + (index === 0 ? suspend() : 0);
        });
        const rejected = values();
        let caught = false;
        try { Array.from(rejected, () => { throw 'stop'; }); } catch (error) { caught = true; }
        return [mapped, seen, caught, rejected.next().done, pulls, Array.from(values())];
    "#;
    let DurableOutcome::Suspended(snapshot) =
        start_durable(from_generator, host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("expected checkpoint inside Array.from mapper"); };
    let DurableOutcome::Finished(result) =
        resume_durable_with_value(&snapshot, &json!(10), host.clone(), limits.clone(), cancel.clone()).await
    else { panic!("unexpected pause in Array.from mapper"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([[11, 2], [1, 2], true, true, 3, [1, 2]]));

    let aggregate = r#"
        let pulls = 0;
        function* values(p) { pulls++; yield p; pulls++; yield 2; return 99; }
        const pending = Promise.withResolvers();
        const result = Promise.all(values(pending.promise));
        const before = pulls;
        pending.resolve(suspend());
        return [before, pulls, await result];
    "#;
    let DurableOutcome::Suspended(snapshot) =
        start_durable(aggregate, host.clone(), limits.clone(), cancel.clone()).await
    else {
        panic!("expected a checkpoint with a pending generator aggregate");
    };
    let DurableOutcome::Finished(result) =
        resume_durable_with_value(&snapshot, &json!(3), host.clone(), limits.clone(), cancel.clone()).await
    else {
        panic!("unexpected pause after resolving the aggregate");
    };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([2, 2, [3, 2]]));

    let resolvers = r#"
        const {promise, resolve, reject} = Promise.withResolvers();
        let visits = 0;
        const mapped = Array.from([2, 3], (item, index) => {
            visits++;
            return index === 1 ? item + suspend() : item;
        });
        resolve([visits, mapped]);
        reject('too late');
        return await promise;
    "#;
    let DurableOutcome::Suspended(snapshot) =
        start_durable(resolvers, host.clone(), limits.clone(), cancel.clone()).await
    else {
        panic!("expected a checkpoint with an open resolver");
    };
    let DurableOutcome::Finished(result) =
        resume_durable_with_value(&snapshot, &json!(17), host, limits.clone(), cancel.clone()).await
    else {
        panic!("unexpected pause after resolver settlement");
    };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([2, [2, 20]]));

    let host = Arc::new(RecordedHost::default());
    let DurableOutcome::Suspended(snapshot) = start_durable(
        r#"
            const encode = encodeURIComponent;
            const record = await tools.native.record({name: 'fixture'});
            const encoded = String.raw`escape\n${encode(suspend())}`;
            suspend();
            let bad = 0;
            for (const text of ['%', '%GG', '%C0%AF', '%ED%A0%80']) {
                try { decodeURIComponent(text); } catch (error) { if (error.kind === 'uri') bad++; }
            }
            const flag = encoded === 'escape\\na%2Bb%20%2F' && decodeURIComponent(encoded.slice(8)) === 'a+b /' && bad === 4;
            return await tools.provider.lookup({id: record.recordId, flag});
        "#,
        host.clone(), limits.clone(), cancel.clone(),
    ).await else {
        panic!("expected a checkpoint after the write");
    };
    assert_eq!(host.writes.load(Ordering::SeqCst), 1);
    assert_eq!(host.reads.load(Ordering::SeqCst), 0);
    let DurableOutcome::Suspended(snapshot) =
        resume_durable_with_value(&snapshot, &json!("a+b /"), host.clone(), limits.clone(), cancel.clone()).await
    else {
        panic!("expected a checkpoint after URI encoding");
    };
    assert_eq!(host.writes.load(Ordering::SeqCst), 1);
    assert_eq!(host.reads.load(Ordering::SeqCst), 0);
    let DurableOutcome::Finished(result) =
        resume_durable_with_value(&snapshot, &Value::Null, host.clone(), limits, cancel).await
    else {
        panic!("unexpected pause");
    };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!({"found": true}));
    assert_eq!(host.writes.load(Ordering::SeqCst), 1);
    assert_eq!(host.reads.load(Ordering::SeqCst), 1);
    println!("SillyScript parity smoke passed: plain, durable, seven checkpoint restores, and a cross-namespace tool flow without replay");
}