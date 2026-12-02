let reads = 0, calls = 0;
const record = {get then() {
    reads++;
    return resolve => { calls++; resolve(7); };
}};
const wait = Promise.withResolvers();
const cursor = [record, wait.promise, 9, 10].values();
async function* values() { yield* cursor; }
const outer = values();
const first = await outer.next();
const pending = outer.next();
wait.resolve(8);
const second = await pending;
const skipped = cursor.next().value;
const third = await outer.next();
return [first.value, second.value, skipped, third.value, (await outer.next()).done, reads, calls];