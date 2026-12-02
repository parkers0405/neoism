function* sync(source) { yield* source; yield 'end'; }
async function* relay(source) { yield* source; yield 'end'; }

const map = new Map([['a', 1], ['b', 2], ['c', 3]]);
const m = sync(map), independent = sync(map), out = [m.next().value];
out.push(independent.next().value);
map.delete('b');
map.set('c', 30);
map.set('b', 20);
out.push(m.next().value, m.next().value, m.next().value, m.next().done);

const keys = map.keys(), mk = sync(keys);
out.push(mk.next().value, keys.next().value, mk.next().value, mk.next().value);
map.set('d', 4);
out.push(keys.next().done);

const set = new Set([5, 6, 7]);
const s = relay(set);
out.push((await s.next()).value);
set.delete(6);
set.add(8);
for await (const value of s) out.push(value);
const pairs = new Set(['p', 'q']).entries(), sp = relay(pairs);
out.push((await sp.next()).value, (await sp.return(9)).value, pairs.next().value);

const url = new URL('https://example.test/?a=1&b=2');
const params = url.searchParams, query = sync(params), values = params.values();
out.push(query.next().value, values.next().value);
const alias = url.searchParams;
alias.delete('a'); alias.delete('b');
alias.append('x', '3'); alias.append('y', '4'); alias.append('z', '5');
const qv = relay(values);
out.push(query.next().value, (await qv.next()).value);
params.append('z', '6');
out.push(query.next().value, (await qv.next()).value, values.next().value);
out.push(query.next().value, (await qv.next()).value, query.next().value);
params.append('w', '7');
out.push(values.next().done, url.search);
return out;