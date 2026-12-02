const re = /./uy;
re.lastIndex = 1;
const m = re.exec('🌻x');
const low = m[0];
const high = m.input.slice(0, 1);
return [low.charCodeAt(0), m.index, re.lastIndex, typeof low, low.length, low === '🌻'[1], low.at(-1) === low, high < low, high + low, (low + 'x').substring(1)];