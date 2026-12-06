const indexed = /(?<letter>x)([0-9])?/du;
const match = indexed.exec('🌻x');
const spans = match.indices;
const sticky = /x/uy;
sticky.lastIndex = 2;
const before = '🌻x'.search(sticky);
const kept = sticky.lastIndex;
sticky.lastIndex = /* CHECKPOINT */ 2;
const found = sticky.test('🌻x');
const advanced = sticky.lastIndex;
const reset = sticky.exec('🌻x') === null && sticky.lastIndex === 0;
sticky.lastIndex = 1;
const replaced = 'ax'.replace(sticky, 'b');
const global = /x/g;
const exec = global.exec('axbx');
const execEnd = global.lastIndex;
const matches = 'axbx'.match(global);
const matchEnd = global.lastIndex;
const replacedAll = 'x1x2'.replaceAll(/x([0-9])/g, '<$1>');
const empty = '🌻'.replace(/(?:)/gu, '|');
return [indexed.hasIndices, indexed.flags, spans[0], spans.groups.letter,
    spans[2] === undefined, /x/.exec('x').indices === undefined,
    sticky.sticky, sticky.flags, before, kept, found, advanced, reset, replaced, sticky.lastIndex,
    exec.index, execEnd, matches, matchEnd, replacedAll, empty, 'no'.match(global)];