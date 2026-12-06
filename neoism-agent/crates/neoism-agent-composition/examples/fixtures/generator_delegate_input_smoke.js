function* child(first) {
    const got = yield first;
    const last = yield got;
    return last;
}
function* relay(source) { yield* source; yield 'after'; }
function* sync(source) { yield 0; yield* source; }
async function* asyncRelay(source) { { yield* source; } yield 'after'; }

const payload = {n: 7};
const s = sync(relay(child(1)));
const syncValues = [s.next(99).value, s.next(88).value, s.next(payload, 77).value === payload,
    s.next('discarded completion').value, s.next(66).done];

const primed = child(2);
primed.next();
const p = relay(primed);
const firstDelegatePull = [p.next(99).value === undefined, p.next(88).value];

const a = asyncRelay(child(3));
const first = a.next(99), second = a.next(payload), third = a.next(88), fourth = a.next(77);
const asyncValues = [(await first).value, (await second).value === payload, (await third).value, (await fourth).done];

const array = relay([4, 5]);
const cursor = new Set([6, 7, 8]).values(), collection = asyncRelay(cursor);
const nativeValues = [array.next(99).value, array.next(88).value, array.next(77).value,
    (await collection.next(99)).value, cursor.next(88).value, (await collection.next(77)).value,
    (await collection.next(66)).value, cursor.next().done];
return [syncValues, firstDelegatePull, asyncValues, nativeValues];