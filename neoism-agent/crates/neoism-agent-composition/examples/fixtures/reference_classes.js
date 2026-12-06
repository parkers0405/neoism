let calls = 0;
class Counter {
  values = [];
  constructor(n) { calls++; this.n = n; }
  add(a,b) { this.n += a+b; return this.n; }
  receiver() { return this; }
  closure() { return () => this; }
}
const a = new Counter(4), b = new Counter(10);
const detached = a.receiver, other = {n:20, add:b.add};
class Replacement { constructor() { return {answer:42}; } }
let threw=false;
try { Counter(3); } catch(e) { threw=true; }
const shared=a.add;
a.add=17;
delete a.add;
return [calls,a.add(1,2),b.n,a.add===b.add,other.add(2,3),a.receiver()===a,detached()===undefined,a.values!==b.values,new Replacement().answer,threw,Object.hasOwn(a,'add'),Object.keys(a).length,a.add===shared,'add' in a,a.closure()()===a];