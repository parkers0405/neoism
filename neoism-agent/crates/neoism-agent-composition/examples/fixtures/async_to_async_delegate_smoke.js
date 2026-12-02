const trace = [], raw = Promise.resolve(7);
async function* leaf() {
    const got = yield 1;
    trace.push(got === raw);
    yield got;
    return await got + 1;
}
async function* relay(source) {
    const end = yield* (trace.push('operand'), source);
    return end + 1;
}
const inner = leaf(), outer = relay(relay(inner));
const a = outer.next(99), b = outer.next(raw), c = outer.next(88), d = outer.next();
const first = await a, second = await b, end = await c;
return [first.value, second.value, end.value, end.done, (await d).done, (await inner.next()).done, trace];