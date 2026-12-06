const parent = { inherited: 1 };
const record = Object.create(parent);
Object.defineProperty(record, 'hidden', {value: 2});
record.visible = 3;
const empty = Object.create(null);
const child = Object.create(empty);
const custom = {x: 'receiver', toString() { return this.x; }};
const shadow = {valueOf: undefined};
const cursor = [4,5].values();
const unbound = cursor[Symbol.iterator];
async function* items() { yield 8; }
const asyncCursor = items();
const sym = Symbol.toPrimitive;
const fake = {'Symbol.toPrimitive': 17};
return [
    record.hasOwnProperty('inherited'),record.hasOwnProperty('hidden'),record.propertyIsEnumerable('hidden'),record.propertyIsEnumerable('visible'),
    parent.isPrototypeOf(record),record.isPrototypeOf(record),parent.isPrototypeOf(null),typeof empty.toString,typeof child.valueOf,
    record.valueOf()===record,record.toString(),custom.toLocaleString(),typeof shadow.valueOf,
    unbound()===undefined,cursor[Symbol.iterator]()===cursor,cursor.next().value,cursor[Symbol.iterator]().next().value,
    asyncCursor[Symbol.asyncIterator]()===asyncCursor,(await asyncCursor.next()).value,
    sym.description,String(Symbol.toStringTag),sym[Symbol.toStringTag],sym[Symbol.toPrimitive]('string')===sym,
    sym!==Symbol.toStringTag,typeof fake[sym],fake['Symbol.toPrimitive']
];