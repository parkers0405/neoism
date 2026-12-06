let trace = [];
function mark(x) { trace.push(x); /*pause*/ return x; }
function local(p) {
  let before = x === undefined;
  { var p; var x = mark(p); }
  var x;
  { using alias = x; return [before, alias]; }
}
let old;
function tag(parts, value) {
  let same = old === parts;
  old = parts;
  return [same, parts[0], parts.raw[0], value];
}
function site(x) { return tag`a\tb${mark(x)}`; }
let o = { value: 1, get [mark('x')]() { return this.value; }, set [mark('x')](v) { this.value = v; } };
o.x = 9;
let closed = 0;
function* values() {
  let n = 2;
  try { return n++ + (yield n) * (yield n++); } finally { closed++; }
}
let iter = values();
let first = iter.next().value;
mark('between');
return [local(4), site(1), site(2), o.x, first, iter.next(5).value, iter.next(6).value, closed, trace];