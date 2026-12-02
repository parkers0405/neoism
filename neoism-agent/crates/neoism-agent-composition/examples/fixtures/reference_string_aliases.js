const text = 'abcdef';
const identity = [];
let rejected = false;
try { Object(3); } catch (error) { rejected = true; }
return [text.substr(-3, 2), text.substr(2), text.substr(1, -1), text.substr(99, 2),
    text.toString(), text.valueOf(), 'MiXeD'.toLocaleLowerCase(), 'MiXeD'.toLocaleUpperCase(),
    Math.sumPrecise(Uint8Array.of(255, 1, 2)), Object.is(Math.sumPrecise(Uint8Array.of()), -0),
    '\u00e9'.localeCompare('e\u0301'), '\u00e4'.localeCompare('z'), 'B'.localeCompare('a'),
    '\u00e4'.localeCompare('z', ['sv', 'en']), '10'.localeCompare('2', 'en', {numeric: true}),
    '\u00e9'.localeCompare('E', undefined, {sensitivity: 'base'}),
    'A'.localeCompare('a', 'en', {caseFirst: 'upper'}), 'a-b'.localeCompare('ab', 'en', {ignorePunctuation: true}),
    Array(3).length, new Array(1, 2, 3), Array('2'), new Array(),
    Object.hasOwn(text, 'length'), Object.hasOwn(text, 5), Object.hasOwn(text, '05'), Object.hasOwn(1, 0),
    Object(), new Object(null), Object(identity) === identity, new Object(identity) === identity, rejected,
    Object.keys('ab'), Object.values('ab'), Object.entries('ab'), Object.entries(true),
    [1, null, undefined, 'end'].toString(), [].toString(), parseInt('ff!', 16), parseFloat('  -1.5x'),
    ((parseInt) => parseInt('abc'))(value => value.length),
    [[1, null, [2, 3]], [], [4, 5]].join('|'), [[1, 2], [3]].toString(),
    '\u{1F33B}x'.codePointAt(0), '\u{1F33B}x'.codePointAt(1), '\u{1F33B}x'.codePointAt(2),
    '\u{1F33B}x'.codePointAt(3) === undefined, 'ab'.repeat('2.9'), 'x'.repeat(null)];