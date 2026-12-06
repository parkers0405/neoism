let operands = 0;
const payload = {x: 9}, promised = Promise.resolve(payload);
function* child(end) { const sent = yield 1; yield sent; return end; }
function* sync(source) {
    const result = yield* (operands++, source);
    return result === promised;
}
async function* relay(source) {
    let result = yield* (operands++, source);
    result = result === payload;
    return result;
}
function* native(source) {
    let result = yield* source;
    const missing = result === undefined;
    result = 'mutable';
    return [missing, result];
}
const s = sync(child(promised));
const syncResults = [s.next(99).value, s.next('sync').value, s.next(88).value];
const it = relay(child(promised));
const a = it.next(99), b = it.next('async'), c = it.next(88);
const asyncResults = [(await a).value, (await b).value, (await c).value];
const arr = native([]), cursor = native(new Set([3]).values());
return [syncResults, asyncResults, arr.next().value, cursor.next().value, cursor.next().value, operands];