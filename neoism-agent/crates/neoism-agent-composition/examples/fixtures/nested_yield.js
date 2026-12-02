let trace = '';
let box = { n: 5, f(a,b,c) { trace += 'F'; return this.n+a+b+c; } };
let alias = box;
function tick(x) { trace += x; if (x === 'B') { /*pause*/ } return 2; }
async function* calls() {
  try { return box.f(tick('A'), yield 1, tick('B')); }
  finally { trace += '!'; }
}
function* writes(on) {
  try {
    let value = on && (alias.n += (yield 'rhs'));
    return [value, on ? -(yield 'neg') : (null ?? (yield 'alt'))];
  } finally { trace += 'w'; }
}
let a = calls(), b = writes(true), c = writes(false), early = calls();
let out = [await a.next(), b.next(), c.next(), await early.next()];
function* refs(obj) {
  if (yield 'test') {
    obj[yield 'key'] ||= (yield 'write');
    return {skip: null?.[yield 'never'] ?? 12, read: obj?.[yield 'read']};
  }
}
function* abrupt() {
  try { return 10 + (yield 4); } catch { return 1 + (yield 8); } finally { trace += 'z'; }
}
function* child() { yield 20; return 9; }
function* outer(it) { return 2 + (yield* it); }
function* tests() { let i = 0; while (yield i) { i++; continue; } return i; }
let w = tests(); out.push(w.next(), w.next(true));
let obj = {}, r = refs(obj), t = abrupt(), del = outer(child());
out.push(r.next(), r.next(true), r.next('x'), t.next(), t.throw(7), del.next());
/*pause*/
box.f = function() { return -99; }; alias = {n: 80}; box.n = 30;
out.push(await early.return(88), b.next(3), c.next(9), await a.next(4));
out.push(r.next(17), t.next(2), del.next(), w.next(false));
/*pause*/
out.push(b.next(6), r.next('x'));
return [trace,out,box.n,alias.n];