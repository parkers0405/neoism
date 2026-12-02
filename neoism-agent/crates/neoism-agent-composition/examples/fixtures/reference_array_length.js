const a = [1, 2, 3];
a.length = '1';
a.length = 4;
const b = Object.seal([1, 2]);
let rejected = false;
try { b.length = 1; } catch { rejected = true; }
const c = Object.preventExtensions([]);
let growth = true;
try { c.length = 3; } catch { growth = false; }
return [a.length, Object.keys(a), rejected, b.length, growth, c.length];