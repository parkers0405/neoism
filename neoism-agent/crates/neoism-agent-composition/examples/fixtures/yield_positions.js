let trace = '';
function mark(k,x) { trace += k; return x; }
let args = [2,3];
const obj = {n: 4, sum(a,b,c,d) { trace += 'm'; return this.n+a+b+c+d; }};
class Pair { constructor(a,b) { this.n = a+b; } }
async function* positions(base) {
  const call = base?.[yield 'key']?.(...mark('s',args), yield 'arg', ...(yield 'spread'));
  const result = new Pair(...(yield 'ctor'));
  return `${mark('t',call ?? 0)}:${yield result.n}`;
}
function* loop() {
  let total = 0;
  for (let i = yield 'init'; i < (yield 'test'); i += (yield 'update')) {
    total += i; continue;
  }
  do { total++; continue; } while (yield total);
  for (const n of (yield 'items')) total += n;
  for (const k in (yield 'keys')) total++;
  return total;
}
let a = positions(obj), b = positions(null), l = loop();
let out = [await a.next(), await a.next('sum'), await b.next(), l.next(), l.next(1)];
const tags = {n:10, fmt(site,v) {return this.n + site.raw[0] + v;}};
async function* extra() {
  let closures = [];
  for (let i = 0; i < 2; i += (yield 'inc')) closures.push(() => i);
  for await (const x of (yield 'async-items')) {
    return [closures[0](), closures[1](), tags.fmt`raw${yield x}`];
  }
}
let e = extra(); out.push(await e.next(),await e.next(1),await e.next(1),await e.next([7]));
function* plain() { return `x${yield 1}y${yield 2}`; }
let p = plain(); out.push(p.next(),p.next(6));
let noMethod = positions({sum:null}); out.push(await noMethod.next(),await noMethod.next('sum'));
/*pause*/
args[0] = 99; obj.sum = null;
tags.fmt = null; out.push(await e.next('!'),await noMethod.return(5),p.next(8));
out.push(await a.next(5), await a.next([6]), await a.next([3,4]), await b.next([1,1]));
out.push(l.next(2),l.next(2),l.next(2),l.next(false));
/*pause*/
out.push(await a.next('ok'),await b.next('skip'),l.next([5]),l.next({a:1}));
return [trace,out];