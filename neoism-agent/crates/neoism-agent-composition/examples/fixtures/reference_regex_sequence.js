const r = /(?<=(a))(?<x>.)\k<x>(?!z)/dgu;
const m = r.exec('🌻abb');
const v = RegExp('[[a-z]--[aeiou]]+', 'gv');
const half = /(?<unit>.)(?=x)/duy;
half.lastIndex = 1;
const h = half.exec('🌻x');
const repeated = /(.)\1/g;
const legacy = /([\s\S])/dg;
const hi = legacy.exec('🌻');
const lo = legacy.exec('🌻');
return [m[0], m[1], m.groups.x, m.index, m.indices[1], m.indices.groups.x, r.lastIndex,
        v.flags, v.unicodeSets, 'abcde'.match(v), RegExp('[[a-z]&&[b-d]]','v').test('c'),
        h.groups.unit.charCodeAt(0), h.indices.groups.unit, half.lastIndex,
        'abbacc'.replace(repeated,'<$1>'), 'ax'.search(/(?<!a)x/), 'x'.search(/(?<!a)x/),
        'abbcc'.split(repeated), /a(?=b)/.test('ac'), /a(?!c)/.test('ab'),
        hi[1].charCodeAt(0), lo[1].charCodeAt(0), hi.indices[1], lo.indices[1], legacy.lastIndex];