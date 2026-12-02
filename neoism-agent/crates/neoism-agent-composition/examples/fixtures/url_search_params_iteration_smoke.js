const p = new URLSearchParams('b=0&a=1&a=2&&=+%2B&bad=%FF');
const keys = p.keys(), alias = keys, independent = p.keys();
const keyResults = [keys === alias, keys === independent, keys.next().value,
    alias.next().value, independent.next().value, Array.from(keys)];
const values = Array.from(p.values());
const entries = p.entries();
const first = entries.next().value;
first[1] = 'not stored';
p.sort();
const sortedAtIndex = entries.next().value;
p.delete('a');
p.set('b', 'changed');
const afterDelete = entries.next().value;
const rest = Array.from(entries);
p.append('later', 'ignored by exhausted cursor');
const done = entries.next();

const url = new URL('https://example.org/?q=0&q=1&z=2');
const linked = url.searchParams;
const linkedKeys = linked.keys();
const linkedFirst = linkedKeys.next().value;
const loop = [];
for (const [key, value] of linked) {
    loop.push([key, value]);
    if (value === '0') {
        linked.delete('q', '0');
        linked.append('end', '3');
    }
}
const callbackRows = [];
p.forEach((value, name, owner) => {
    callbackRows.push([name, value, owner === p]);
    if (name === 'b') p.append('extra', 'visited');
});
const grouped = Object.groupBy(linked, ([key]) => key);
return [keyResults, values, first, sortedAtIndex, afterDelete, rest,
    done.done, done.value === undefined, linkedFirst, Array.from(linkedKeys), loop, url.search, callbackRows,
    Array.from(linked), await Array.fromAsync(linked, async ([key, value]) => key + value),
    await Promise.all(linked), grouped.q, Object.fromEntries(linked), new Map(linked).get('z'),
    Array.from(new Set(Uint8Array.of(1, 1, 255))),
    [Object.getOwnPropertyNames([undefined]), Object.getOwnPropertyNames('ab'),
        Object.getOwnPropertyNames(Object.fromEntries(linked)).sort(), Object.getOwnPropertyNames(false)]];