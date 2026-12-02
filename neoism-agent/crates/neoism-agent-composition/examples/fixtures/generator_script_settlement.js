let trace = '';
function park() { return 0; /*pause*/ }
function later(k,v) { return { then(resolve) { trace += k; resolve(v); } }; }
const src = { [Symbol.asyncIterator]() { let n=0; return {
    next() { n++; return later('r',{done:n>1,value:later('v',3)}); }
}; } };
async function* delegate() { const result = yield* src; return typeof result; }
async function* loop() { for await (const x of src) { yield typeof x; } }
const g=delegate(), l=loop();
const a=await g.next(); park(); const b=await g.next(); const c=await l.next(); park(); const d=await l.next();
return [typeof a.value,b.value,c.value,d.done,trace];