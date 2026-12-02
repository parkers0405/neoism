const U = URL;
const base = new U('HTTPS://user:p%40ss@BÜCHER.example:443/a/b?old#previous');
const relative = new U('../café?q=a b#new', base);
const ipv6 = U.parse('//[2001:db8::1]:8080/p?#', 'http://example.org');
const opaque = new U('mailto:user@example.org');
let errors = 0;
try { new U(); } catch (e) { errors++; }
try { new U('http://['); } catch (e) { errors++; }
try { U('https://example.org'); } catch (e) { errors++; }
try { U.canParse(); } catch (e) { errors++; }
try { U.parse(); } catch (e) { errors++; }
const changed = new U('http://example.org/old?one=1');
const params = changed.searchParams;
const cursor = params.entries();
const firstParam = cursor.next().value;
changed.protocol = 'https';
changed.host = 'other.example:444';
changed.hostname = 'new.example';
changed.username = 'a b';
changed.password = 'p@ss';
changed.pathname = '/a b';
changed.search = '?x=2&y=3';
changed.hash = 'c d';
changed.port = 'invalid';
const changedHref = changed.href;
const secondParam = cursor.next().value;
let invalidHref = false;
try { changed.href = 'http://['; } catch (e) { invalidHref = changed.href === changedHref; }
changed.href = 'https://example.org/replaced?z=4';
return {
    components: [relative.href, relative.origin, relative.protocol, relative.username,
        relative.password, relative.host, relative.hostname, relative.port, relative.pathname,
        relative.search, relative.hash],
    other: [ipv6.href, ipv6.host, ipv6.hostname, ipv6.port, ipv6.origin, ipv6.search, ipv6.hash,
        opaque.protocol, opaque.pathname, opaque.host, opaque.origin,
        new U('file:///tmp/example').origin, new U('blob:https://example.org/id').origin],
    statics: [U.canParse('../x', base), U.canParse('/x'), U.canParse('https://example.org', 'bad'),
        U.parse('http://['), U.parse(42, base).pathname, U.parse(undefined, base).pathname,
        U.parse('http://127.1:80', undefined, 'ignored').href, U.parse('https://example.org', null)],
    values: [relative.toString(), relative.toJSON(), typeof relative, new U(relative) !== relative,
        new U(relative).href === relative.href, errors],
    changed: [changedHref, firstParam, secondParam, invalidHref, changed.searchParams === params,
        params.toString(), changed.href],
    json: JSON.stringify([ipv6, { url: opaque }])
};