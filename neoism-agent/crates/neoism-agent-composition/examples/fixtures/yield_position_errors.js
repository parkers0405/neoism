async function* errors(obj) {
  let messages = [];
  try { obj.bad?.(yield 'call'); } catch(e) { messages.push(e.message); }
  try { new (yield 'ctor')(yield 'arg'); } catch(e) { messages.push(e.message); }
  try { obj.good(...(yield 'spread'), yield 'never'); } catch(e) { messages.push(e.message); }
  return messages;
}
let it = errors({bad:3, good() {return 1;}});
let out = [await it.next(),await it.next(0),await it.next(7)];
/*pause*/
out.push(await it.next(1),await it.next(42));
return out;