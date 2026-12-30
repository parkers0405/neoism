//! Exercise the same native collection operations in ordinary and durable runs.
use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, resume_durable_with_value, start_durable, DurableOutcome, Limits, ToolDescriptor,
    ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct NoTools;

impl ToolHost for NoTools {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![]
    }

    fn call(&self, _: String, _: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
        unreachable!("empty tool catalog")
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let host = Arc::new(NoTools);
    let limits = Limits::default();
    let cancel = Arc::new(AtomicBool::new(false));
    let source = r#"
        function* pairs() { yield ['a', 1]; yield ['a', 2]; yield ['b', 3]; }
        function* values() { yield 5; yield 5; yield 8; }
        const cleanups = [];
        let cleaned = 0;
        function* broken() {
            try { yield ['a', 1]; yield 9; yield ['unexpected', 2]; }
            finally { cleaned++; yield 'cleanup'; }
        }
        const rows = pairs(), bad = broken(), other = broken();
        const map = new Map(rows);
        let rejected = false;
        try { new Map(bad); } catch (error) { rejected = error.kind === 'type'; }
        try { Object.fromEntries(other); } catch (error) { cleanups.push(error.kind); }
        const entries = Object.fromEntries([{'0': 'a', '1': 4}, ['b', 5, 6], ['missing']]);
        let rejectedCopies = 0;
        function* numbers() { try { yield 2; yield 'bad'; } finally { rejectedCopies++; } }
        try { Math.sumPrecise(numbers()); } catch (error) {}
        try { Array.from(numbers(), () => { throw 'stop'; }); } catch (error) {}
        try { Uint8Array.from(numbers(), () => { throw 'stop'; }); } catch (error) {}
        try { await Array.fromAsync(numbers(), () => { throw 'stop'; }); } catch (error) {}
        return [Array.from(map), Array.from(new Set(values())), rows.next().done, rejected, bad.next().done,
            cleaned, cleanups, other.next().done, entries.a, entries.b, Object.hasOwn(entries, 'missing'), entries.missing === undefined, rejectedCopies];
    "#;
    let expected = json!([[ ["a", 2], ["b", 3] ], [5, 8], true, true, true, 2, ["type"], true, 4, 5, true, true, 4]);
    let ordinary = execute(source, host.clone(), limits.clone(), cancel.clone()).await;
    assert!(ordinary.ok, "{:?}", ordinary.error);
    assert_eq!(ordinary.value, expected);
    let DurableOutcome::Finished(durable) = start_durable(source, host.clone(), limits.clone(), cancel.clone()).await else {
        panic!("unexpected suspension while consuming synchronous generators");
    };
    assert!(durable.ok, "{:?}", durable.error);
    assert_eq!(durable.value, expected);

    let array_cursor = r#"
        const items = [10, 20, 30];
        const entries = items.entries();
        const first = entries.next().value;
        items.pop(); items.pop(); items.pop();
        suspend();
        items.push(40, 50);
        let cycle = false;
        try { items.push(entries); } catch (error) { cycle = true; }
        const remaining = Array.from(entries);
        items.push(60);
        return [first, remaining, entries.next().done, Array.from(items.keys()), Array.from(items.values()), cycle];
    "#;
    let DurableOutcome::Suspended(saved) = start_durable(array_cursor, host.clone(), limits.clone(), cancel.clone()).await else {
        panic!("expected parked array cursor");
    };
    let mut damaged: Value = serde_json::from_slice(&saved).unwrap();
    damaged["heap"]["collection_iterators"][0]["target"]["array"] = json!(99999);
    assert!(neoism_agent_composition::validate_checkpoint(&serde_json::to_vec(&damaged).unwrap(), &[], &limits).is_err());
    let DurableOutcome::Finished(result) = resume_durable_with_value(&saved, &Value::Null, host.clone(), limits.clone(), cancel.clone()).await else {
        panic!("unexpected array cursor suspension");
    };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([[0, 10], [[1, 50]], true, [0, 1, 2], [40, 50, 60], true]));

    let source = r#"
        const MakeMap = Map;
        const key = {id: 1};
        const map = new MakeMap([[key, 'object'], [0/0, 'nan'], [-0, 'zero'], ['gone', 1]]);
        const alias = map;
        const put = alias.set;
        const read = map.get;
        const before = [alias === map, put(0/0, 'updated') === map, read(0/0), map.has({id: 1}),
                        read(key), read(+0), map.size, read(900) === undefined];
        const order = [];
        outer: for (const [k, v] of map) {
            order.push(v);
            if (k === key) {
                PAUSE_BODY;
                map.delete('gone');
                map.delete(0);
                put(0, 'reinserted');
                continue outer;
            }
        }
        const copy = new Map(map);
        const set = new Set('a🌻a');
        const add = set.add;
        const same = add(0/0).add(0/0).add(-0).add(+0) === set;
        const deleted = set.delete('a') && !set.delete('a');
        const setOrder = [];
        for (const v of set) {
            setOrder.push(v === v ? v : 'NaN');
            if (v === '🌻') { set.clear(); set.add('tail'); }
        }
        const child = [];
        map.set('child', child);
        let cycles = 0;
        try { child.push(map); } catch (e) { if (e.kind === 'security') cycles++; }
        try { map.set('self', map); } catch (e) { if (e.kind === 'security') cycles++; }
        try { child.push(put); } catch (e) { if (e.kind === 'security') cycles++; }
        let rejects = 0;
        try { Map(); } catch (e) { if (e.kind === 'type') rejects++; }
        try { new Set(1); } catch (e) { if (e.kind === 'type') rejects++; }
        try { new Map([1]); } catch (e) { if (e.kind === 'type') rejects++; }
        try { map.set('callable', () => 1); } catch (e) { if (e.kind === 'type') rejects++; }
        const cached = new Map([[0/0, undefined]]);
        const inserted = cached.getOrInsert(key, child);
        let rejectedInsert = false;
        try { cached.getOrInsert('cycle', cached); }
        catch (error) { rejectedInsert = error.kind === 'security'; }
        const lhs = new Set([1, 2, 0/0, key]);
        const rhs = new Map([[key, 0], [2, 0], [3, 0]]);
        const list = set => {
            const out = [];
            for (const item of set) out.push(item === key ? 'object' : item === item ? item : 'NaN');
            return out;
        };
        return [before, order, copy.size, copy.get(key), copy.get(0/0), same, deleted, setOrder, set.size,
                cycles, child.length, map.has('self'), rejects, new Set(null).size,
                cached.getOrInsert(0/0, 9) === undefined, inserted === child, cached.getOrInsert(key, 1) === child,
                rejectedInsert, cached.size, list(lhs.union(rhs)), list(lhs.intersection(rhs)),
                list(lhs.difference(rhs)), list(lhs.symmetricDifference(rhs)),
                lhs.isSubsetOf(lhs), lhs.isSupersetOf(new Set([0/0, key])), lhs.isDisjointFrom(rhs), lhs.size];
    "#;
    let expected = json!([
        [true, true, "updated", false, "object", "zero", 4, true],
        ["object", "updated", "reinserted"], 3, "object", "updated", true, true,
        ["🌻", "tail"], 1, 3, 0, false, 4, 0, true, true, true, true, 2,
        [1, 2, "NaN", "object", 3], ["object", 2], [1, "NaN"], [1, "NaN", 3], true, true, false, 4
    ]);
    let ordinary = execute(
        &source.replace("PAUSE_BODY", "void 0"), host.clone(), limits.clone(), cancel.clone(),
    ).await;
    assert!(ordinary.ok, "{:?}", ordinary.error);
    assert_eq!(ordinary.value, expected);

    let initial = start_durable(
        &source.replace("PAUSE_BODY", "suspend()"), host.clone(), limits.clone(), cancel.clone(),
    ).await;
    let snapshot = match initial {
        DurableOutcome::Suspended(snapshot) => snapshot,
        DurableOutcome::Finished(result) => panic!("expected in-loop suspension: {:?}", result.error),
    };
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &snapshot, &Value::Null, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("unexpected second suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);

    let callbacks = r#"
        const map = new Map([['a', 1], ['skip', 2]]);
        const seen = [];
        const each = map.forEach;
        const returned = each((value, key, owner) => {
            seen.push([key, value, owner === map]);
            if (key === 'a') {
                PAUSE_BODY;
                map.delete('skip');
                map.set('last', 3);
            }
        });
        const set = new Set([4]);
        set.forEach((value, key, owner) => seen.push([value, key, owner === set]));
        const keys = map.keys();
        const first = keys.next().value;
        const rest = Array.from(keys, (key, index) => [key, index]);
        const entries = await Promise.all(map);
        const winner = await Promise.any(new Set([4, 5]).values());
        const letters = await Promise.all('a🌻');
        const invalid = await Promise.all(1).catch(error => error.kind);
        const badPairs = new Set([1, ['later', 8]]).values();
        let refused = false;
        try { Object.fromEntries(badPairs); } catch (error) { refused = error.kind === 'type'; }
        const identity = {};
        const visits = [];
        const groupCursor = new Set([10, 20, 30, 40]).values();
        const groups = Map.groupBy(groupCursor, (value, index) => {
            visits.push(index);
            if (index === 2) { PAUSE_BODY; }
            return index % 2 === 0 ? identity : Number.NaN;
        });
        return [seen, returned === undefined, Array.from(map), Array.from(set), first, rest, keys.next().done,
                entries, winner, letters, invalid, Object.fromEntries(map), Object.fromEntries(map.entries()),
                refused, badPairs.next().value, visits, groups.size, Array.from(groups.keys())[0] === identity,
                groups.get(identity), groups.get(Number.NaN), groupCursor.next().done,
                Object.groupBy('a🌻a', value => value)];
    "#;
    let expected_callbacks = json!([[ ["a", 1, true], ["last", 3, true], [4, 4, true] ], true,
        [["a", 1], ["last", 3]], [4], "a", [["last", 0]], true, [["a", 1], ["last", 3]], 4, ["a", "🌻"], "type",
        {"a": 1, "last": 3}, {"a": 1, "last": 3}, true, ["later", 8],
        [0, 1, 2, 3], 2, true, [10, 30], [20, 40], true, {"a": ["a", "a"], "🌻": ["🌻"]}]);
    let ordinary = execute(&callbacks.replace("PAUSE_BODY", "void 0"), host.clone(), limits.clone(), cancel.clone()).await;
    assert!(ordinary.ok, "{:?}", ordinary.error);
    assert_eq!(ordinary.value, expected_callbacks);
    let DurableOutcome::Suspended(saved) = start_durable(&callbacks.replace("PAUSE_BODY", "suspend()"),
        host.clone(), limits.clone(), cancel.clone()).await else { panic!("expected callback suspension"); };
    let DurableOutcome::Suspended(saved) = resume_durable_with_value(&saved, &Value::Null,
        host.clone(), limits.clone(), cancel.clone()).await else { panic!("expected groupBy callback suspension"); };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&saved, &Value::Null,
        host.clone(), limits.clone(), cancel.clone()).await else { panic!("unexpected third callback suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected_callbacks);

    let compute = r#"
        const map = new Map([[5, undefined]]);
        let calls = 0;
        const existing = map.getOrInsertComputed(5, () => { calls++; });
        const inserted = map.getOrInsertComputed(-0, key => {
            calls++;
            map.set(key, 9);
            return [Object.is(key, 0), suspend()];
        });
        return [existing === undefined, inserted, map.get(0), calls];
    "#;
    let DurableOutcome::Suspended(saved) = start_durable(compute,
        host.clone(), limits.clone(), cancel.clone()).await else { panic!("expected computed insertion suspension"); };
    let DurableOutcome::Finished(result) = resume_durable_with_value(&saved, &json!(7),
        host.clone(), limits.clone(), cancel.clone()).await else { panic!("computed insertion callback replayed"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([true, [true, 7], [true, 7], 1]));

    let mut damaged: Value = serde_json::from_slice(&snapshot).unwrap();
    damaged["heap"]["collections"][0]["slots"][0][1] = json!({"Collection": 0});
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &serde_json::to_vec(&damaged).unwrap(), &Value::Null, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("invalid collection cycle was accepted"); };
    assert_eq!(result.error.unwrap().kind, "checkpoint");

    let pending = start_durable("const m = new Map(suspend()); return m.get('x');", host.clone(), limits.clone(), cancel.clone()).await;
    let DurableOutcome::Suspended(snapshot) = pending else { panic!("expected constructor-argument suspension"); };
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &snapshot, &json!([["x", 41]]), host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("unexpected constructor suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!(41));

    let iterator_source = r#"
        const key = { id: 1 };
        const map = new Map([[key, 10], ['skip', 20], ['last', 30]]);
        const keys = map.keys();
        const alias = [keys][0];
        const next = keys.next;
        const values = map.values();
        const entries = map.entries();
        const first = [alias === keys, keys !== map.keys(), next().value === key,
                       values.next().value, entries.next().value[0] === key];
        map.delete('skip');
        map.set('last', 31);
        const set = new Set([undefined, 's']);
        const undef = set.keys().next();
        const late = new Set();
        const notDone = late.values();
        late.add('one');
        const one = notDone.next();
        late.add('two');
        const two = notDone.next();
        const setEntries = set.entries();
        const p = setEntries.next().value;
        const q = setEntries.next().value;
        const done = setEntries.next();
        const walked = [];
        outer: for (const [k, v] of entries) {
            walked.push([k, v]);
            if (k === 'last') {
                PAUSE_BODY;
                map.clear();
                map.set('tail', 40).set('after', 50);
                set.add('late');
                continue outer;
            }
            break;
        }
        const left = entries.next().value;
        const copied = new Map(map.entries());
        const collected = [];
        for (const k of alias) { collected.push(k); }
        const w = values.next().value;
        const setValues = [];
        for (const v of set.values()) { setValues.push(v === undefined ? null : v); }
        const child = [];
        map.set('child', child);
        let rejects = 0;
        try { child.push(next); } catch (e) { if (e.kind === 'security') rejects++; }
        try { set.add(keys); } catch (e) { if (e.kind === 'type') rejects++; }
        try { JSON.stringify(keys); } catch (e) { if (e.kind === 'type') rejects++; }
        return [first, !undef.done && undef.value === undefined, p.length,
                p[0] === undefined && p[1] === undefined, q, done.done && done.value === undefined,
                setEntries.next().done, walked, left, collected, w,
                copied.get('after'), setValues, next().done, rejects, [one.value, two.value]];
    "#;
    let expected = json!([
        [true, true, true, 10, true], true, 2, true, ["s", "s"], true, true,
        [["last", 31], ["tail", 40]], ["after", 50], ["tail", "after"], 40,
        50, [null, "s", "late"], true, 3, ["one", "two"]
    ]);
    let ordinary = execute(
        &iterator_source.replace("PAUSE_BODY", "void 0"), host.clone(), limits.clone(), cancel.clone(),
    ).await;
    assert!(ordinary.ok, "{:?}", ordinary.error);
    assert_eq!(ordinary.value, expected);
    let pending = start_durable(
        &iterator_source.replace("PAUSE_BODY", "suspend()"), host.clone(), limits.clone(), cancel.clone(),
    ).await;
    let DurableOutcome::Suspended(snapshot) = pending else { panic!("expected iterator loop suspension"); };
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &snapshot, &Value::Null, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("unexpected second iterator suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, expected);

    let saved: Value = serde_json::from_slice(&snapshot).unwrap();
    for (field, invalid) in [("position", json!(99_999)), ("target", json!(99_999)), ("projection", json!("Other"))] {
        let mut damaged = saved.clone();
        damaged["heap"]["collection_iterators"][0][field] = invalid;
        let DurableOutcome::Finished(result) = resume_durable_with_value(
            &serde_json::to_vec(&damaged).unwrap(), &Value::Null, host.clone(), limits.clone(), cancel.clone(),
        ).await else { panic!("invalid iterator {field} was accepted"); };
        assert_eq!(result.error.unwrap().kind, "checkpoint", "{field}");
    }
    let mut damaged = saved.clone();
    let frame = damaged["frames"].as_array_mut().unwrap().iter_mut()
        .find_map(|frame| frame.get_mut("CollectionIteratorLoop")).unwrap();
    frame["iterator"] = json!(99_999);
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &serde_json::to_vec(&damaged).unwrap(), &Value::Null, host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("invalid iterator frame was accepted"); };
    assert_eq!(result.error.unwrap().kind, "checkpoint");

    let binding = start_durable(
        "const entries = new Map([['a'], ['b', 2]]).entries(); const out = []; for (const [k, v = suspend()] of entries) { out.push([k, v]); } return out;",
        host.clone(), limits.clone(), cancel.clone(),
    ).await;
    let DurableOutcome::Suspended(binding) = binding else { panic!("expected iterator destructuring suspension"); };
    let DurableOutcome::Finished(result) = resume_durable_with_value(
        &binding, &json!(1), host.clone(), limits.clone(), cancel.clone(),
    ).await else { panic!("iterator binding replayed its suspension"); };
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!([["a", 1], ["b", 2]]));

    let limited_iterators = execute(
        "const s = new Set(); const keys = s.keys; let i = 0; while (i++ < 500) keys(); return 1;",
        host.clone(), Limits { max_data_bytes: Some(16_384), ..limits.clone() }, cancel.clone(),
    ).await;
    assert_eq!(limited_iterators.error.unwrap().kind, "limit");

    let limits = Limits { max_steps: Some(100_000), ..limits };
    let graveyard = start_durable(
        "const s = new Set(); for (let i = 0; i < 96; i++) s.add(i); s.clear(); const it = s.keys(); if (suspend()) return it.next().done; return true;",
        host.clone(), limits.clone(), cancel.clone(),
    ).await;
    let DurableOutcome::Suspended(graveyard) = graveyard else { panic!("expected tombstone scan fixture to suspend"); };
    let mut graveyard: Value = serde_json::from_slice(&graveyard).unwrap();
    graveyard["heap"]["steps"] = json!(limits.max_steps.unwrap() - 48);
    let graveyard = serde_json::to_vec(&graveyard).unwrap();
    for pull in [false, true] {
        let DurableOutcome::Finished(result) = resume_durable_with_value(
            &graveyard, &json!(pull), host.clone(), limits.clone(), cancel.clone(),
        ).await else { panic!("unexpected tombstone scan suspension"); };
        if pull {
            assert_eq!(result.error.unwrap().kind, "limit");
        } else {
            assert!(result.ok, "{:?}", result.error);
            assert_eq!(result.value, json!(true));
        }
    }
    let limited = execute(
        "const s = new Set(); for (let i = 0; i < 300; i++) { s.add(i); } return s.size;",
        host, Limits { max_steps: Some(500), ..limits }, cancel,
    ).await;
    assert_eq!(limited.error.unwrap().kind, "limit");
    println!("collection smoke passed");
}