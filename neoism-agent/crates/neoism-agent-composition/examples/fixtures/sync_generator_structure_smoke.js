const input = Promise.resolve(12);
function* values(input) {
    let n = 0;
    while (n < 2) {
        const received = yield n;
        n++;
        if (received !== input) continue;
        yield received;
    }
    do {
        const n = 5;
        yield n;
        break;
    } while (true);
    for (let i = 0; i < 4; i++) {
        if (i === 0) continue;
        if (i === 3) break;
        const n = i + 5;
        yield* [n];
    }
    return n;
}
const it = values(input);
const out = [it.next(99).value, it.next(null).value, it.next(input).value === input,
    it.next().value, it.next().value, it.next().value, it.next().value, it.next().done];
function* items(input) { if (true) { yield input; } }
for await (const n of items(input)) out.push(n);
return out;