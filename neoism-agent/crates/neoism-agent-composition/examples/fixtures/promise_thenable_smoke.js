const data = {then: 1};
const native = Promise.resolve(8);
let calls = 0;
const record = {then: (resolve, reject) => {
    calls++;
    resolve({then: next => { calls++; next(native); }});
    reject('late');
    throw 'also late';
}};
const adopted = Promise.resolve(record);
const rejected = Promise.resolve({then: (resolve, reject) => {
    reject('first');
    resolve('late');
}});
const thrown = Promise.resolve({then: () => { throw 'thrown'; }});
let cycle;
cycle = Promise.resolve({then: resolve => resolve(cycle)});
let awaitedRejection;
try { await {then: (resolve, reject) => { reject('first'); resolve('late'); }}; }
catch (error) { awaitedRejection = 'caught'; }
const awaited = await {then: resolve => resolve({then: next => next(native)})};
return [await adopted, calls, (await Promise.resolve(data)) === data, Promise.resolve(native) === native,
        await rejected.catch(() => 'rejected'), await thrown.catch(() => 'threw'),
        await cycle.then(() => false, () => true), awaited, awaitedRejection, (await data) === data, await 7];