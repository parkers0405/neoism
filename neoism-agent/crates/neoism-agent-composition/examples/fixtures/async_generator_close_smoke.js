const trace = [];
const payload = e => typeof e === 'string' ? e : e.value;
async function* items() {
    try { yield 1; yield 2; }
    finally { trace.push('close'); yield 3; trace.push('resumed'); yield 4; }
}
async function* failing() {
    try { yield 1; }
    finally { trace.push('fail'); throw 'cleanup'; }
}
const it = items();
for await (const x of it) { trace.push(x); break; }
trace.push('after');
const later = await it.next();
try { for await (const x of failing()) break; }
catch (e) { trace.push(payload(e)); }
try { for await (const x of failing()) throw 'body'; }
catch (e) { trace.push(payload(e)); }
async function returns() {
    for await (const x of items()) return x + 9;
}
const returned = await returns();
outer: for (let i = 0; i < 1; i++) {
    for await (const x of items()) continue outer;
    trace.push('wrong');
}
return [later.value, returned, trace];