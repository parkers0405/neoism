let log = '';
function mark(k) { log += k; return 0; /*pause*/ }
const input = { length: 1, 0: 42, [Symbol.asyncIterator]() {
    mark('a'); let i = 0;
    return { async next() { mark('n'); return { done: i++ === 1, value: { then(resolve) { mark('v'); resolve(3); } } }; }, async return() { mark('r'); throw 8; } };
} };
const result = await Array.fromAsync(input, (x,i) => { mark('m'); return typeof x + i; });
let caught = 0;
try { await Array.fromAsync(input, x => { mark('e'); throw 6; }); }
catch (e) { caught = typeof e === 'number' ? e : e.value; }
return [result, log, caught];