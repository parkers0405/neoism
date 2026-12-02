let log = '';
function mark(k) { log += k; }
function park() { return 0; /*pause*/ }
const methods = {
    next(x) { mark('n'); this.i++; return { value: this.i === 1 ? 1 : x, done: this.i > 2 }; },
    return(x) { mark('r'); return { value: x === undefined ? 0 : x + this.i, done: this.i !== 1 }; },
    throw(x) { mark('t'); return { value: x + this.i, done: false }; }
};
function cursor() { return { i: 0, next: methods.next, return: methods.return, throw: methods.throw }; }
const sync = Object.create({ [Symbol.iterator]() { if (this.tag !== 7) throw 'wrong receiver'; mark('s'); return cursor(); } });
sync.tag = 7;
const both = { [Symbol.asyncIterator]() { mark('a'); return cursor(); }, [Symbol.iterator]() { throw 'wrong factory'; } };
function* g(src) { const result = yield* src; return result; }
function* nested(src) { const result = yield* src; return result; }
async function* ag(src) { park(); const result = yield* src; return result; }
function* loop(src) { for (const x of src) { yield x; break; } return 2; }
async function* aloop(src) { for await (const x of src) { yield x; break; } return 2; }
let out = [];
const s = nested(g(sync));
out.push(s.next()); park(); out.push(s.throw(10), s.return(20)); park(); out.push(s.next(30), s.return(40));
const a = ag(both);
out.push(await Promise.all([a.next(), a.throw(10), a.return(20), a.next(30), a.return(40)]));
const l = loop(sync), al = aloop(sync);
out.push(l.next()); park(); out.push(l.next(), await al.next()); park(); out.push(await al.next());
return [log,out];