const proto = { get amount() { return this.n; }, set amount(v) { this.n = v; }, read() { return this.amount; }, z: 1 };
const obj = Object.create(proto, { z: { value: 3 }, n: { value: 2, enumerable: true, writable: true } });
obj.amount = 7;
const keys = [];
for (const k in obj) { keys.push(k); }
const nextProto = { next() { this.i++; return { done: this.i > 1, value: this.i }; } };
const factory = { [Symbol.iterator]() { const it = Object.create(nextProto); it.i = this.start; return it; } };
const seq = Object.create(factory);
seq.start = 0;
const values = [];
for (const value of seq) { values.push(value); }
return [Object.getPrototypeOf(obj) === proto, Object.getPrototypeOf(Object.create(null)) === null, obj.read(), keys, values];