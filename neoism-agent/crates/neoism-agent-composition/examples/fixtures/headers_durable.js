const h = new Headers([['Z','one'],['SET-Cookie','a'],['Set-cookie','b']]);
const alias = h; const cursor = h.entries(); const cursorAlias = cursor;
const first = cursor.next().value;
const seen = []; h.forEach((v,k,self) => { seen.push(v); if (k === 'z') { suspend(); self.append('z',''); self.set('SET-COOKIE','new'); } });
return [alias === h, first, seen, alias.get('z'), cursorAlias.next().value, cursor.next().done];