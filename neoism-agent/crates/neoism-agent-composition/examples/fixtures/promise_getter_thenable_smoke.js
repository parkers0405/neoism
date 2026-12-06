let reads = 0;
const proto = {get then() {
    reads++;
    return function (resolve, reject) { resolve(this.answer); reject('late'); };
}};
const record = Object.create(proto);
record.answer = 7;
const plain = {get then() { reads++; return 0; }};
const asyncRecord = {answer: 9, then: async function (resolve) {
    await Promise.resolve(0);
    resolve(this.answer);
    throw 'ignored async return';
}};
const rejected = {get then() { throw 'getter rejected'; }};
const shadowed = Object.create(proto);
Object.defineProperty(shadowed, 'then', {value: 0});
let failed = false;
try { await Promise.resolve(rejected); } catch (e) { failed = true; }
return [await record, (await plain) === plain, await asyncRecord, failed, (await shadowed) === shadowed, reads];