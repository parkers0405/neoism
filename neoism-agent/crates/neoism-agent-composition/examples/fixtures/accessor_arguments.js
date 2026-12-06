let trace = "";
const key = Symbol.iterator;
const base = {
  n: 2,
  get [key]() { trace += "g"; /* getter pause */ return this.n; },
  set [key](v) { trace += "s"; /* setter pause */ this.n = v; }
};
const child = Object.create(base);
child[key] += 3;
const d = Object.getOwnPropertyDescriptor(base,key);
const source = {get z() {trace += "z";return 1;},get a() {trace += "a"; /* spread pause */ delete this.b; return 6;}, b:4,
  get [Symbol.toStringTag]() {trace += "T"; return "tag";}, get [Symbol.toPrimitive]() {trace += "P"; return 42;}, get [Symbol.asyncIterator]() {trace += "A"; return 8;}};
const copy = {get a() {return 0;}, ...source, ...base, set c(v) {trace += v;}};
const reflected=[source[Symbol.toStringTag],source[Symbol.toPrimitive],Object.getOwnPropertyDescriptor(source,Symbol.toStringTag).enumerable,Object.getOwnPropertySymbols(source).map(s=>String(s))];
copy.c = "c";
function ordinary(a) {
  const old = arguments[0]; a = 9; arguments[0] = 7;
  const arrow = () => arguments[0];
  const seen=[]; for(const v of arguments){seen.push(v);arguments[1]=11;}
  /* arguments pause */
  return [old,a,arrow(),arguments.length,Array.isArray(arguments),Object.keys(arguments),Object.getOwnPropertyDescriptor(arguments,"length").enumerable,seen,typeof arguments[Symbol.iterator],Object.getOwnPropertyDescriptor(arguments,Symbol.iterator).enumerable];
}
return [child.n,base.n,copy.a,Object.hasOwn(copy,"b"),copy[key],typeof d.get,typeof d.set,Object.hasOwn(child,key),key in child,Object.getOwnPropertySymbols(base)[0]===key,copy[Symbol.toStringTag]===undefined,copy[Symbol.toPrimitive]===undefined,copy[Symbol.asyncIterator],Object.getOwnPropertySymbols(copy).length,reflected,ordinary(1,2),trace];