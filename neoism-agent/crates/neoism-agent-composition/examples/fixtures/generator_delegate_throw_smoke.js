function* child(finish) {
    try { const sent = yield 1; yield sent; }
    catch { if (finish) return 7; const sent = yield 2; return sent; }
}
function* relay(source) { const result = yield* source; yield result + 10; }
function* pass(source) { const result = yield* source; return result; }
async function* asyncRelay(source) { let result = yield* source; result += 10; yield result; }
function* fail() { yield 3; }
function* recover(source) {
    try { const result = yield* source; yield result; }
    catch (error) { yield typeof error === 'string' ? error : error.value; }
}
function* native(source) {
    try { yield* source; }
    catch (error) { yield error.kind === 'type' || error.name === 'TypeError'; }
}
async function* asyncNative() {
    try { yield* [6, 7]; }
    catch (error) { yield error.kind === 'type' || error.name === 'TypeError'; }
}
const s = relay(pass(child(false)));
const sync = [s.next().value, s.throw('sync').value, s.next(5).value, s.next().done];
const a = asyncRelay(child(true));
const first = a.next(), thrown = a.throw('async'), next = a.next();
const asyncValues = [(await first).value, (await thrown).value, (await next).done];
const r = recover(fail());
const caught = [r.next().value, r.throw('uncaught').value, r.next().done];
const cursor = new Set([4, 5]).values(), n = native(cursor), an = asyncNative();
const natives = [n.next().value, n.throw('missing').value, cursor.next().value, n.next().done,
    (await an.next()).value, (await an.throw('missing')).value, (await an.next()).done];
return [sync, asyncValues, caught, natives];