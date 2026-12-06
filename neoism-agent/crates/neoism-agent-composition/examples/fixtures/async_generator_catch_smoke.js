const trace = [];
const payload = e => typeof e === 'string' ? e : e.value;
async function* producer() {
    for (let i = 0; i < 3; i++) {
        try {
            if (i === 0) { yield 'standalone'; }
            if (i === 1) { const unused = yield 'receiving'; trace.push('wrong'); }
            if (i === 2) { return Promise.reject('returned'); }
        } catch (e) {
            trace.push(payload(e));
            yield i;
            if (i < 2) continue;
            break;
        }
    }
    try {
        try { yield (trace.push('operand'), Promise.reject('yielded')); }
        catch (e) { trace.push(payload(e)); throw 'rethrow'; }
    } catch (e) { yield payload(e); }
    try { const value = await Promise.reject('awaited'); }
    catch (e) { return payload(e); }
}
const g = producer();
const requests = [g.next(), g.throw('one'), g.next(), g.throw('two'), g.next(), g.next(), g.next(), g.next()];
const out = [];
for (const request of requests) {
    const result = await request;
    out.push([result.done, result.value === undefined ? 'undefined' : result.value]);
}
return [out, trace];