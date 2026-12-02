let trace = '';
class A {
  a = (trace += 'a');
  constructor(x) { trace += x; this.x = x; this.early = this.read(); }
  read() { return this.x; }
  who() { return this; }
}
class B extends A {
  b = (trace += 'b');
  constructor(n) { trace += 'p'; const arg=n+1; super(arg); trace += 'z'; }
  read() { return super.read()+10; }
}
class C extends B {}
class D extends A {}
let c = new C(4), log = trace, d = new D(9);
const borrowed = {x:20,read:c.read};
class Replacement { constructor() { return {x:3}; } }
class Leaf extends Replacement { y = this.x + 1; }
let leaf = new Leaf();
function family(n) {
  class Root { value() { return n; } }
  class Child extends Root { value() { return super.value()+1; } }
  return {root:Root, child:Child, item:new Child()};
}
const one=family(7), two=family(9);
class Bad extends A {constructor(){super(0);return 1;}}
let rejected=false; try {new Bad();} catch(e){rejected=true;}
return [log,c.early,c.who()===c,d.who===c.who,c instanceof A,c instanceof B,c instanceof C,d instanceof C,c instanceof D,borrowed.read(),Object.hasOwn(c,'who'),'who' in c,leaf.y,leaf instanceof Leaf,leaf instanceof Replacement,one.item instanceof one.root,one.item instanceof two.root,one.item instanceof two.child,one.item.value(),two.item.value(),rejected];