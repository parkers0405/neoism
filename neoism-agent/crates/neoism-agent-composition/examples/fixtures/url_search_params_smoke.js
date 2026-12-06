const p = new URLSearchParams('?a=1&a=2&space=+%2B&tilde=~&bad=%FF&flag&&=blank');
const reads = [p.size, p.get('missing'), p.get('a'), p.getAll('a'), p.get('space'),
    p.get('bad'), p.get('flag'), p.get(''), p.has('a', 2), p.has('a', 3), p.has('a', undefined)];
const copy = new URLSearchParams(p);
p.append('a', 2);
p.delete('a', '2');
p.set('a', 'new');
p.append('z', true);
p.delete('missing');

const pairs = new URLSearchParams([['\uE000', 1], ['𐀀', false], ['\uE000', 2], ['', null]]);
pairs.sort();
const map = new URLSearchParams(new Map([['a', 1], ['b', true]]));
const record = new URLSearchParams({ a: 1, b: false, c: undefined });
const primitives = [String(new URLSearchParams()), String(new URLSearchParams(null)),
    String(new URLSearchParams(true)), String(new URLSearchParams(42)), String(new URLSearchParams('??x=y'))];

const url = new URL('https://example.org/p?q=a%20b&raw=~#frag');
const linked = url.searchParams;
const before = url.href;
linked.delete('not present');
const normalized = url.search;
const detached = new URLSearchParams(linked);
linked.set('q', 'a+b');
const after = url.toJSON();
url.searchParams.delete('q');
linked.delete('raw');
const empty = new URL('mailto:a?#f');
empty.searchParams.sort();
const literalQuestion = new URL('https://example.org/??a=b');
const errors = [];
try { URLSearchParams('x'); } catch (_) { errors.push('requires new'); }
try { p.set('x'); } catch (_) { errors.push('requires value'); }
try { p.get(); } catch (_) { errors.push('requires name'); }
try { new URLSearchParams([['a', 'b', 'c']]); } catch (_) { errors.push('pair arity'); }

return {
    reads, mutated: p.toString(), copy: copy.toString(), pairs: pairs.toString(), record: record.toString(),
    map: map.toString(), primitives, errors,
    linked: [before, normalized, detached.toString(), after, url.href, url.search, linked.size,
        linked === url.searchParams, empty.href, literalQuestion.searchParams.get('?a')],
    json: JSON.stringify([detached, url]),
};