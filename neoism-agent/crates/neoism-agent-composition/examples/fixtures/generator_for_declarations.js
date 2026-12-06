let trace = '', i = 90;
function mark(tag, x) { trace += tag; if (tag === 'b') { /*pause*/ } return x; }
async function* rows() {
    let readers = [];
    for (let [i] = mark('a', yield 'row'), original = () => i,
             {step = mark('b', 2)} = yield i, end = mark('c', i + 4);
         i < end; i += step) {
        readers.push(() => i);
        yield original();
        continue;
    }
    return [i, readers[0](), readers[1]()];
}
function* sync() {
    for (const {n} = yield 1, [m] = yield n;;) return m + n;
}
let r = rows(), s = sync(), out = [await r.next(), s.next()];
out.push(await r.next([3]), s.next({n:4}));
/*pause*/
out.push(await r.next({}), s.next([7]), await r.next());
/*pause*/
out.push(await r.next());
return [trace, out];