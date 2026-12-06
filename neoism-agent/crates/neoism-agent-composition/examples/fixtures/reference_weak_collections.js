const key = {}, other = {}, value = [], fn = () => 1;
const map = new WeakMap([[key, undefined]]), alias = map;
const set = new WeakSet([key, fn, key]);
// After this block the second key is reachable only through map.get(key2).
const key2 = {};
{ const child = []; map.set(key2, child); set.add(child); }
let calls = 0, rejected = 0;
const hit = map.getOrInsertComputed(key, () => { calls++; });
const inserted = alias.getOrInsertComputed(other, k => {
    calls++;
    map.set(k, 1);
    /* pause */
    return value;
});
for (const bad of [undefined, null, true, 1, 1n, 'x', tools, tools.echo, Symbol.iterator]) {
    try { map.getOrInsertComputed(bad, () => { calls++; }); } catch (e) { rejected++; }
    try { set.add(bad); } catch (e) { rejected++; }
    if (map.has(bad) || set.delete(bad) || map.get(bad) !== undefined) rejected--;
}
return [calls, rejected, hit === undefined, inserted === value, map.get(other) === value,
    map.getOrInsert(fn, key) === key, alias.getOrInsert(fn, other) === key, map.getOrInsert(key, 2) === undefined,
    set.has(fn), set.add(other) === set, set.delete(key), !set.has(key), !set.delete(key),
    map.set(key, set) === map, map.delete(fn), !map.delete(fn), !map.has({}),
    map.size === undefined, set.values === undefined, JSON.stringify([map, set]),
    set.has(map.get(key2)), map instanceof WeakMap, !(map instanceof Map), set instanceof WeakSet,
    map.set(Array, value).get(Array) === value];