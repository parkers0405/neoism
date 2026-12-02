function* sync() {
    let x = yield 'ready';
    x += 1;
    const y = yield x;
    yield;
    const z = yield y;
    return z === undefined;
}
const s = sync();
const syncValues = [s.next(900).value, s.next(6, 900).value, s.next('sent').value === undefined,
    s.next('discarded').value, s.next().value, s.next(900).done];

async function* asyncValues() {
    const callbacks = [];
    for (let i = 0; i < 2; i++) {
        const x = yield Promise.resolve(i);
        callbacks.push(() => x);
        yield x;
    }
    const p = yield;
    return [callbacks[0](), callbacks[1](), p === sentPromise, await p];
}
const sentPromise = Promise.resolve('native promise');
const a = asyncValues();
const requests = [a.next(900), a.next('one'), a.next('discarded'), a.next('two'), a.next(), a.next(sentPromise), a.next(900)];
const asyncResults = [];
for (const request of requests) {
    const item = await request;
    asyncResults.push([item.done, item.value === undefined ? 'undefined' : item.value]);
}

function* implicit() { const x = yield 3; yield x === undefined; }
async function* implicitAsync() { const x = yield 4; yield x === undefined; }
const implicitValues = [];
for (const x of implicit()) implicitValues.push(x);
for await (const x of implicitAsync()) implicitValues.push(x);
return [syncValues, asyncResults, implicitValues];