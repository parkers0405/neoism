let log = '';
function mark(k) { log += k; return 0; /*pause*/ }
function fail(k) { return { then(resolve, reject) { mark(k); reject(3); } }; }
function adapted(done) { return { [Symbol.iterator]() { return { next() { return { done: done, value: fail('v') }; }, return() { mark('c'); return {}; } }; } }; }
let errors = [];
for (const done of [false, true]) {
    try { for await (const x of adapted(done)) { mark('!'); } }
    catch (e) { errors.push(typeof e === 'number' ? e : e.value); }
}
const source = { [Symbol.asyncIterator]() { return { next() { return fail('n'); }, return() { mark('!'); return {}; } }; } };
try { for await (const x of source) { mark('!'); } }
catch (e) { errors.push(typeof e === 'number' ? e : e.value); }
return [log, errors];