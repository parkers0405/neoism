const k = Symbol.iterator;
const o = {"Symbol.iterator": 9, [k]() { return 4; }};
const both = {[Symbol.asyncIterator]() {}, [k]() {}};
const keys = Object.getOwnPropertySymbols(both);
return [typeof k, k === Symbol.iterator, k === "Symbol.iterator", o["Symbol.iterator"], o[k](), k in o, o, keys.length, keys[0] === Symbol.asyncIterator, keys[1] === k, Object.getOwnPropertySymbols(o)[0] === k, Object.getOwnPropertySymbols('x').length];