const trace = [];
async function* child() {
    try { yield 1; yield 2; }
    finally { trace.push('cleanup'); yield 3; trace.push('done'); }
}
async function* relay(source) { const end = yield* source; return ['normal', end]; }
const it = relay(relay(child()));
const a = it.next(), b = it.return(Promise.resolve(5)), c = it.next();
const results = [(await a).value, (await b).value, (await b).done, (await c).value, (await c).done];
const loop = relay(child());
for await (const item of loop) { trace.push(item); break; }
const later = await loop.next();

async function* throwing() { try { yield 6; } catch (e) { yield e === 'throw' || e.value === 'throw'; return 9; } }
const t = relay(throwing());
const initial = await t.next(), caught = await t.throw('throw'), finished = await t.next();
async function* exhausted() { yield 12; }
const abrupt = relay(exhausted());
await abrupt.next();
const returned = await abrupt.return(13);
const spare = child(), rejected = relay(spare);
await rejected.next();
let reason;
try { await rejected.return(Promise.reject('rejected')); }
catch (e) { reason = typeof e === 'string' ? e : e.value; }
return [results, later.value[0], later.value[1] === undefined, later.done,
    [initial.value, caught.value, caught.done, finished.value], [returned.value, returned.done],
    reason, (await spare.next()).value, trace];