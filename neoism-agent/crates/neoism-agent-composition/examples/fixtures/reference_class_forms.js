let log=''; function key(n){log+=n;return 'k'+n;}
const C = class Named {
  static [key(1)] = (log+='s');
  [key(2)]() {return Named;}
  [key(3)] = 9;
  static n=4;
  static read() {return this.n;}
};
const Alias=C, box={ctor:C};
const a=new Alias(), b=new box.ctor();
class Base {static n=2;static read(){return this.n;} static get total(){return this.n+1;}static set total(v){this.n=v-1;} constructor(n){this.n=n;} get value(){return this.n;} set value(v){this.n=v;}}
class Child extends Base {static n=7;static read(){return super.read()+1;}constructor(n){if(n)super(n);else return {n:8};}}
const d=new Child(3); d.value+=2;
Child.total+=2;
let k='z';class Keyed {get [k](){return this.store;} set [k](v){this.store=v;}static get [k](){return this;}}
const kk=new Keyed();kk.z=11;k='changed';let enumerated='';for(const item in kk){enumerated+=item;}
class Shadow extends Base {value=13;}
const shadow=new Shadow(6);
class Via extends Base {run(){super['value']=12;return super.value;}static run(){super.total=5;return super['read']();}}
class Tasks {x=6; async f({k}={k:2}){return this.x+k;} *g(){yield this.x;}}
const task=new Tasks();
class SpreadBase { constructor(a,b,c) {this.sum=a+b+c;} }
class SpreadChild extends SpreadBase { constructor(args) {super(1,...args);} }
if (new SpreadChild([2,3]).sum !== 6) throw 'invalid spread super arguments';
return [log,a.k2()===C,a.k2===b.k2,a.k3,a instanceof C,C.read(),Child.read(),Base.read(),d.value,new Child(0).n,Object.hasOwn(d,'value'),typeof Named,Child.total,Base.total,Keyed.z===Keyed,kk.z,enumerated,shadow.value,shadow.n,new Via(2).run(),Via.run(),Via.n,Base.n,await task.f(),task.g().next().value];