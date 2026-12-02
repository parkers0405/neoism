// A separate receiver-contract witness: direct iteration alone cannot tell if
// reading a method retained its view. Do not export native functions as JSON.
const results = [];
let previous;
for (const C of [Uint8Array, Uint16Array, Uint32Array, Int32Array, Float32Array, Float64Array]) {
    const a = C.of(0, 1, 2).subarray(1), f = a[Symbol.iterator], named = a.values;
    const first = a.values(/* checkpoint */), second = a[Symbol.iterator](/* checkpoint */);
    a[0] = 9;
    const row = [C.name, f === named, C.of(3).values === f, f !== previous, first.next().value, second.next().value,
        second.next().value, second.next().done, typeof a[Symbol.asyncIterator]];
    previous = f;
    for (const fn of [f, named]) {
        try { row.push(fn().next().value); } catch (error) { row.push([error.name,error.message]); }
    }
    results.push(row);
}
return results;