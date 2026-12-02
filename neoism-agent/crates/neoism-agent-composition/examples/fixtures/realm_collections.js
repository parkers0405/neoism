const key = {}, m = new Map([[key, 7], ['x', 2]]);
let calls = 0;
const hit = m.getOrInsertComputed(key, () => ++calls);
const miss = m.getOrInsertComputed('y', k => { calls++; m.set(k, -1); return 5; });
const trace = [];
m.forEach((v, k, self) => trace.push([k === key, v, self === m]));
const before = [hit, miss, calls, m.get('y'), m.has(key), m.getOrInsert(key, 9), m.getOrInsert('z', 4),
    Array.from(m.keys()), Array.from(m.values()), Array.from(m.entries()), Array.from(m), m.size];
const deleted = m.delete(key); m.clear();
const a = new Set([2, 1, 2]), b = new Set([2, 3]);
const alg = [Array.from(a.union(b)), Array.from(a.intersection(b)), Array.from(a.difference(b)),
    Array.from(a.symmetricDifference(b)), a.isSubsetOf(b), a.isSupersetOf(a), a.isDisjointFrom(b)];
const added = a.add(4) === a;
const visits = []; a.forEach((v, k, owner) => visits.push([v, k, owner === a]));
const cursors = [Array.from(a.keys()), Array.from(a.entries()), Array.from(a.values()), Array.from(a)];
const removed = a.delete(1); a.clear();
return [before, trace, deleted, m.size, alg, added, visits, cursors, removed, a.size, a.has(4)];