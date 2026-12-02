let log = '';
function mark() { log += 'n'; return 0; /*pause*/ }
const receiver = {n: 10};
const methods = {map(v) { this.n += v; mark(); return this.n; }};
const iterable = {[Symbol.iterator]() { let n=0; return {next() { return {done:n++>0, value:1}; }}; }};
const a = await Array.fromAsync([1], methods.map, receiver);
const b = await Array.fromAsync(iterable, methods.map, receiver);
return [a,b,receiver.n,log];