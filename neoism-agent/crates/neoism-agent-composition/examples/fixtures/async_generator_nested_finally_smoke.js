const trace = [];
async function* nested() {
    try {
        try { return 'body'; }
        finally { trace.push('inner'); yield 1; }
    } finally {
        try { throw 'local'; }
        finally {
            try { yield 2; } catch (e) { trace.push(e.value); }
            trace.push('nested cleanup');
            return 'override';
        }
    }
}
async function* jumps() {
    for (let i = 0; i < 3; i++) {
        try {
            try { if (i === 0) continue; break; }
            finally { yield i + 10; }
        } finally { yield i + 20; }
    }
    try { return 'kept'; } finally {
        for (let j = 0; j < 2; j++) {
            try { break; } finally { trace.push('local jump'); }
        }
    }
}
async function* fault() {
    try {
        try { throw 'body fault'; } finally { yield 30; }
    } catch (e) { trace.push(e.value); return 'caught'; }
    finally { yield 31; }
}
async function* overriddenJump() {
    while (true) {
        try { try { return 'discarded'; } finally { break; } }
        finally { yield 40; }
    }
    return 'jump wins';
}
const n = nested(), j = jumps(), f = fault(), b = overriddenJump();
const a = [ (await n.next()).value, (await n.next()).value, (await n.throw('injected')).value ];
const values = [];
for await (const value of j) values.push(value);
const j2 = jumps();
for (let k = 0; k < 4; k++) await j2.next();
values.push((await j2.next()).value);
return [a, values, [(await f.next()).value, (await f.next()).value, (await f.next()).value],
    [(await b.next()).value, (await b.next()).value], trace];