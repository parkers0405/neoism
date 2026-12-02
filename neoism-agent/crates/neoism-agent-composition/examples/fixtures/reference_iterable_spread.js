let trace = '';
function tail() { trace += 't'; return '!'; }
function collect(...args) { return args; }
function* numbers() { yield 2; yield 3; }
function mark(c) { trace += c; /*pause*/ }
const custom = { [Symbol.iterator]() { mark('o'); let i = 0; return { next() { mark('n'); return { get done() { mark('d'); return i === 2; }, get value() { mark('v'); return i++; } }; } }; } };
class Parent { constructor(a, b) { this.text = a + b; } }
class Child extends Parent { constructor() { super(...'ab'); } }
async function* parked() { return [...(yield 1), ...(yield 2)]; }
const g = parked(); await g.next(); await g.next(custom);
const a = (await g.next('🌱')).value;
const b = collect(...new Set([3, 2, 3]), tail());
const c = new Array(...numbers());
async function* argumentsAtYield() { return collect(...(yield 'first'), new Array(...(yield 'second'))); }
const h = argumentsAtYield(); await h.next(); await h.next(new Set([5, 6]));
const nested = (await h.next('xy')).value;
const failed = argumentsAtYield(); await failed.next();
try { await failed.next(7); } catch (e) { trace += e.name; }
try { collect(...42, tail()); } catch (e) { trace += 'e'; }
try { new Array(...{[Symbol.iterator]() { throw 'open'; }}, tail()); } catch (e) { trace += e; }
try { collect(...{[Symbol.iterator]() { return {next() { throw 'pull'; }}; }}, tail()); } catch (e) { trace += e; }
const errors = [];
for (const bad of [{}, parked(), { [Symbol.iterator]() { return 3; } }, { [Symbol.iterator]() { return {next: 1}; } }, { [Symbol.iterator]() { return {next() { return 4; }}; } }]) {
    try { collect(...bad, tail()); } catch (e) { errors.push([e.name, e.message]); }
}
return [a, b, c, new Child().text, trace, errors, nested];