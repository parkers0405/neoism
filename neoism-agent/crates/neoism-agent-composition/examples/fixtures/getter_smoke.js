let calls = 0;
const o = { n: 4, get twice() { calls++; return this.n * 2; }, get fail() { throw 'bad'; } };
const a = o.twice;
o.n = 6;
let caught = false;
try { o.fail; } catch (e) { caught = true; }
let writes = 0;
const pair = { saved: 0, set x(value) { writes++; this.saved = value + 1; return 99; }, get x() { return this.saved; } };
const only = { set x(value) { throw 'setter error'; } };
const assigned = pair.x = 5;
let failed = false;
try { only.x = 9; } catch (err) { failed = true; }
let trace = '';
const acc = { n:2, get v(){ trace+='g'; return this.n; }, set v(x){ trace+='s'; this.n=x; return 100; } };
function rhs(){ trace+='r'; return 3; }
const sum = acc.v += rhs();
const post = acc.v++;
const pre = --acc.v;
const skipped = acc.v ||= rhs();
const assignedLogical = acc.v &&= rhs();
return [a, o['twice'], calls, caught, assigned, pair.x, writes, typeof only.x, failed, sum, post, pre, skipped, assignedLogical, acc.n, trace];