const re = /(?<letter>x)([0-9])/dgu;
re.lastIndex = 2;
const cursor = '🌻x1x2x3'.matchAll(re);
const first = cursor.next().value;
// CHECKPOINT
re.lastIndex = 0;
const rest = Array.from(cursor, row => [row.index, row.groups.letter, row.indices[2]]);
let rejected = false;
try { 'x'.matchAll(/x/); } catch (error) { rejected = true; }
return [first[0], first.index, rest, cursor.next().done, re.lastIndex, rejected,
    Array.from('🌻'.matchAll(/(?:)/gu), row => row.index)];