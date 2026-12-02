function twice(value) { return Math.max(value, value * 2); }
function* leaf() {
  try { yield twice(3); }
  finally { yield* [7, 8]; }
}
function* outer() {
  try { yield* leaf(); }
  finally { yield 9; }
}
class Boxed { constructor(value) { /* in constructor */ this.value = value; } }
const table = { box: Boxed, array: Array };
const g = outer();
const first = g.next();
const cleanup = g.return(10);
/* parked */
function* make() { return new (yield 'target')(yield 'arg', 99); }
const factory = make();
factory.next(); factory.next(Array);
function* relay(inner) { yield* inner; }
const child = leaf();
for (const value of relay(child)) { break; }
return [first.value, cleanup.value, g.next().value, g.next().value, g.next().done,
  new table['box'](11).value, new table['array'](12, 13).length, factory.next(3).value, child.next().value];