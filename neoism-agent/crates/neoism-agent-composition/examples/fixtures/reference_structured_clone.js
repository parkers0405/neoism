const leaf = {n: 7};
const date = new Date(0); date.setTime(1234);
const re = /ab/gi; re.lastIndex = 2;
const bytes = Uint8Array.of(1, 2, 3).subarray(1);
const backing = new ArrayBuffer(2); const view = new Uint8Array(backing); view[1] = 6;
const nodeBytes = Buffer.from([4, 5]);
const ring = {error: new TypeError('detail', {cause: leaf})};
const root = {leaf, list: [leaf, date, re, bytes, backing], date, re, bytes, backing, nodeBytes, ring,
    map: new Map([[leaf, date]]), set: new Set([leaf]), undef: undefined};
const c = structuredClone(root);
// CHECKPOINT
c.bytes[0] = 9; c.leaf.n = 8;
const clonedView = new Uint8Array(c.backing); clonedView[0] = 8;
function rejected(v) { try { structuredClone(v); return false; } catch (e) { return true; } }
// Both hosts guard ordinary cyclic insertion. If a host admits this graph,
// require the copy's back-edge to point to the copy, never to the source.
const cycle = {}; let cycleResult = 'guarded';
try { cycle.self = cycle; } catch (e) {}
if (cycle.self === cycle) { const copy = structuredClone(cycle); cycleResult = copy !== cycle && copy.self === copy; }
return [c !== root, c.leaf === c.list[0], leaf.n, c.leaf.n, c.map.get(c.leaf) === c.date,
    c.set.has(c.leaf), c.date === c.list[1], c.date !== date, c.date.getTime(),
    c.re === c.list[2], c.re !== re, c.re.source, c.re.flags, c.re.lastIndex,
    c.bytes === c.list[3], c.bytes.length, bytes[0], c.bytes[0],
    c.ring !== ring, c.ring.error.cause === c.leaf, c.undef === undefined,
    c.backing === c.list[4], c.backing !== backing, clonedView[1], view[0], Buffer.isBuffer(c.nodeBytes), c.nodeBytes[1],
    rejected({fn: () => 1}), rejected(Promise.resolve(1)), cycleResult];