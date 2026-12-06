let trace = '';
function park() { return 0; /*pause*/ }
const source = { [Symbol.iterator]() { return { next() { trace += 'n'; return {value: 4}; }, return() { trace += 'r'; throw 9; } }; } };
function* g() { try { const value = yield* source; return value; } catch(e) { return typeof e === 'number' ? e : e.value; } }
async function* ag() { try { const value = yield* source; return value; } catch(e) { return typeof e === 'number' ? e : e.value; } }
const s=g(), a=ag();
const first=s.next(); const af=await a.next(); park();
const end=s.throw(8); const ae=await a.throw(8);
return [first.value,af.value,end.value,ae.value,trace];