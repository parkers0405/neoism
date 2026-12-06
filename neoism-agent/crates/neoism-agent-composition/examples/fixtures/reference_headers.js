const h = new Headers([['Z',' \tÀ\r\n'],['Set-Cookie','a=1'],['z','two'],['set-cookie','b=2']]);
const copy = new Headers(h);
const it = h.keys(); const first = it.next().value;
h.set('A', 7);
const next = it.next().value;
const seen = []; h.forEach((v,k,self) => { seen.push([k,v,self === h]); if (k === 'a') h.delete('set-cookie'); });
let errors = 0;
try { Headers(); } catch(e) { errors++; }
try { new Headers(null); } catch(e) { errors++; }
try { new Headers([['x']]); } catch(e) { errors++; }
try { h.get('x y'); } catch(e) { errors++; }
try { h.set('z','a\nb'); } catch(e) { errors++; }
try { h.append('z','Ā'); } catch(e) { errors++; }
try { h.set('z'); } catch(e) { errors++; }
const joined = copy.get('SET-Cookie'); const cookies = copy.getSetCookie(); copy.set('SET-cookie','c=3');
return [typeof Headers, typeof h, String(h), first, next, seen, errors, joined, cookies, copy.getSetCookie(), h.get('z'), h.get('missing'), h.has('set-cookie'), Array.from(h.values()), Array.from(new Headers({B:true}).entries())];