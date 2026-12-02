const trace = [];
const payload = e => typeof e === 'string' ? e : e.value;
async function* loops() {
    for (let i = 0; i < 3; i++) {
        try {
            if (i === 0) continue;
            if (i === 1) break;
        } finally { yield i; }
    }
    try { trace.push('normal'); } finally { trace.push('finally'); }
    try {
        try { throw 'throw'; } finally { yield 'unwind'; }
    } catch (e) { yield payload(e); }
    try { return 'body return'; }
    finally {
        try { throw 'local'; } catch (e) { trace.push(payload(e)); }
        yield 'cleanup';
    }
}
async function* requests() {
    try { const unbound = yield 'body'; trace.push('wrong'); }
    catch (e) { yield payload(e); }
    finally { yield 'request cleanup'; }
}
async function* override() {
    while (true) {
        try { return 'lost'; }
        finally { break; }
    }
    try { throw 'lost'; }
    finally { return 'override'; }
}
const g = loops(), a = requests(), b = requests(), c = requests();
const pulls = [g.next(), g.next(), g.next(), g.next(), g.next(), g.next(),
    a.next(), a.return(Promise.resolve('returned')), a.next(),
    b.next(), b.throw('injected'), b.next(), b.next(), override().next(),
    c.next(), c.return(Promise.reject('rejected input')), c.next(), c.next()];
const out = [];
for (const pull of pulls) {
    const r = await pull;
    out.push([r.done, r.value === undefined ? 'undefined' : r.value]);
}
return [out, trace];