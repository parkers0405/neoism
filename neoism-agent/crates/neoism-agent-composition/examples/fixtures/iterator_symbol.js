const k = Symbol.iterator;
const o = {"Symbol.iterator": 9, [k]() { return 4; }};
return [typeof k, k === Symbol.iterator, k === "Symbol.iterator", o["Symbol.iterator"], o[k](), k in o, o];