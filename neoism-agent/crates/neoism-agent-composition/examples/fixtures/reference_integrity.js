function flags(x) { return [Object.isExtensible(x), Object.isSealed(x), Object.isFrozen(x)]; }
function stages(x) {
  const before = flags(x);
  const same = Object.preventExtensions(x) === x;
  const closed = flags(x);
  Object.seal(x);
  const sealed = flags(x);
  Object.freeze(x);
  return [same, before, closed, sealed, flags(x)];
}
let calls = 0;
const acc = { get x() { calls++; return calls; }, set x(v) { calls += v; } };
const a = [,2];
const o = {x:1};
const results = [stages(o), stages(acc), stages(a), stages([]), stages({}), stages(null), stages('abc'), stages(new Map()), stages(new Date(0)), stages(/x/), stages(new Uint8Array([1])), stages(function(){}), stages(Math)];
acc.x = 4;
results.push(stages(new Set()), stages(Promise.resolve(1)), stages(new ArrayBuffer(2)), stages(new Uint8Array(0)), stages(new URL('https://example.org/')), stages(new URLSearchParams('a=b')), stages(new Error('x')), stages(JSON), stages(Array), stages(Object.freeze));
let blocked = 0;
try { o.x = 3; } catch(e) { blocked++; }
try { a[0] = 4; } catch(e) { blocked++; }
try { a.push(3); } catch(e) { blocked++; }
try { results.push(delete o.x); } catch(e) { blocked++; }
try { results.push(delete a[1]); } catch(e) { blocked++; }
const bytes = Object.freeze(new Uint8Array([1]));
try { bytes[0] = 7; } catch(e) { blocked++; }
const re = Object.freeze(/a/g);
try { re.lastIndex = 3; } catch(e) { blocked++; }
results.push(stages(new Error()), stages([,]), stages([2].values()), stages(new TextEncoder()), stages(new TextDecoder()), stages(new Headers()), stages(new WeakSet()), stages(undefined), stages(9n), stages(Symbol.iterator));
const shallow = Object.freeze({child:{v:1}}); shallow.child.v++;
results.push(flags(tools));
results.push(stages(console), stages(encodeURIComponent), stages(atob));
const grow = Object.preventExtensions([1]);
grow.length=3;
try { grow[2]=1; } catch(e){ blocked++; }
try { mutLength(); } catch(e){ blocked++; }
function mutLength(){ const fixed=Object.freeze([1]); fixed.length=1; }
results.push(grow.length, Object.keys(grow));
class WithStatic { static value=1; }
const cls = Object.freeze(WithStatic);
try { cls.value=2; } catch(e){ blocked++; }
results.push(cls === WithStatic, Object.isFrozen(WithStatic), cls.value);
const closed = Object.preventExtensions({x:1}); closed.x++;
try { closed.y=4; } catch(e) { blocked++; }
delete closed.x;
const sealed = Object.seal({x:1}); sealed.x++;
try { delete sealed.x; } catch(e) { blocked++; }
try { Object.assign(o,o); } catch(e) { blocked++; }
const applied = Object.preventExtensions({a:0});
try { Object.assign(applied,{a:8,b:9}); } catch(e) { blocked++; }
const holes = Object.seal([,2]);
try { holes[0]=3; } catch(e) { blocked++; }
holes[1]=6;
const mut = Object.freeze([2,1]);
for (const f of [()=>mut.shift(),()=>mut.unshift(1),()=>mut.pop(),()=>mut.push(),()=>mut.splice(0,1),()=>mut.reverse(),()=>mut.sort(),()=>mut.fill(3),()=>mut.copyWithin(1,0)]) {
  try { f(); } catch(e) { blocked++; }
}
const removed = {get x(){ calls++; return 1; }};
delete removed.x;
results.push(flags(Object.preventExtensions(removed)), shallow.child.v, flags(closed), sealed.x, applied.a, holes[1], mut[0], Object.freeze([1]).reverse()[0]);
return [results, calls, blocked, o.x, Object.keys(a), bytes[0], re.lastIndex];