function* child() { yield 1; yield 2; }
function* relay(source) { const done = yield* source; yield ['wrong', done]; }
async function* asyncRelay(source) { const done = yield* source; yield ['wrong', done]; }
async function* recover(source) {
    try { const done = yield* source; yield ['wrong', done]; }
    catch (error) { yield typeof error === 'string' ? error : error.value; }
}
const raw = Promise.resolve(7), leaf = child(), middle = relay(leaf), s = relay(middle);
const first = s.next(), returned = s.return(raw);
const sync = [first.value, returned.value === raw, returned.done, s.next().done,
    middle.next().done, leaf.next().done];

const aLeaf = child(), a = asyncRelay(relay(aLeaf));
const a1 = a.next(), a2 = a.return(raw), a3 = a.next();
const asyncValues = [(await a1).value, (await a2).value, (await a2).done, (await a3).done, aLeaf.next().done];

const spare = child(), r = recover(spare);
const r1 = await r.next(), r2 = await r.return(Promise.reject('no return'));
const rejected = [r1.value, r2.value, r2.done, spare.next().value, (await r.next()).done];

const cursor = new Set([4, 5]).values(), n = asyncRelay(cursor);
const n1 = await n.next(), n2 = await n.return(8);
return [sync, asyncValues, rejected, [n1.value, n2.value, n2.done, cursor.next().value]];