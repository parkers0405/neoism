const edited = [4, 3, 2, 1];
const removed = edited.splice(1, 2, 8);
const words = Array.from(['x', 'y'], (word, index) => index === 0 ? word : word.toUpperCase());
const groups = Array.from(Map.groupBy([1, 2, 3, 4], value => value % 2));
const union = Array.from(new Set([2, 1]).union(new Set([1, 3])));
function* sequence() { yield* 'ab'; yield 5; }
const delegated = [];
for (const value of sequence()) delegated.push(value);
const values = await Array.fromAsync([Promise.resolve(1), 2], (value, index) => value * 10 + index);
const integer = String(9007199254740993n + 1n);
const widths = [String(BigInt.asIntN(8, 255n)), String(BigInt.asUintN(8, -1n))];
const digits = 'x42'.match('([0-9]+)');
const pattern = RegExp('([a-z])([0-9])?');
const namedPattern = RegExp('(?<letter>[a-z])(?<digit>[0-9])?');
const namedMatch = 'x'.match(namedPattern);
const modifiers = [RegExp('(?i:a)b').test('Ab'), RegExp('(?i:a)b').test('AB'),
  RegExp('(?s:a.b)c').test('a\nbc'), RegExp('(?-s:a.b)c', 's').test('a\nbc'),
  RegExp('(?m:^b$)').test('a\nb\nc'), RegExp('(?-i:a)b', 'i').test('aB')];
const regex = [digits[1], digits.index, 'x42'.search('[0-9]+'), 'abc'.match('[0-9]+'),
  'a1b2'.replace(pattern, '$2:$01:$12:$&:$$'), 'xbc'.replace(pattern, '<$2>'), '123'.replace(pattern, 'never'),
  namedMatch.groups.letter, namedMatch.groups.digit === undefined, 'a1b'.replace(namedPattern, '$<digit>:$<letter>:$<absent>'),
  RegExp('a/b', 'ui').toString(), RegExp().toString(), RegExp.escape('a-b/c. \n\u2028'),
  RegExp('^' + RegExp.escape('a.*[b]') + '$').test('a.*[b]')];
const half = [Math.f16round(1 + 2 ** -11), Math.f16round(1 + 2 ** -11 + 2 ** -30),
  Object.is(Math.f16round(-(2 ** -25)), -0), Math.f16round(3 * 2 ** -25),
  Math.f16round(65519), Math.f16round(65520) === Number.POSITIVE_INFINITY];
const unicode = [String.fromCodePoint(65, 0x1f600), String.fromCharCode(65537, 0xd83d, 0xde00)];
const normalized = ['e\u0301'.normalize(), '\u00e9'.normalize('NFD'), '\ufb03'.normalize('NFKC'), '\u212b'.normalize('NFKD')];
const large = Number('1e16');
const precise = [Math.sumPrecise([large, 1, -large]), Math.sumPrecise(new Set([2, 5]).values()),
  Object.is(Math.sumPrecise([]), -0), Object.is(Math.sumPrecise([-0, 0]), 0),
  Math.sumPrecise([1, 2 ** -53]), Math.sumPrecise([1, 2 ** -53, Number.MIN_VALUE]),
  Math.sumPrecise([Number.MAX_VALUE, Number.MAX_VALUE, -Number.MAX_VALUE]) === Number.MAX_VALUE,
  Number.isNaN(Math.sumPrecise([Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]))];
function* forward(iter) { yield* iter; yield 10; }
const inner = sequence();
const outer = forward(inner);
const first = outer.next().value;
const closed = outer.return(23);
const throwing = sequence();
throwing.next();
let caught = false;
try { throwing.throw('stop'); } catch (error) { caught = true; }
const generatorClose = [first, closed.value, closed.done, inner.next().done, outer.next().done, caught, throwing.next().done];
const wellFormed = [''.isWellFormed(), unicode[1].isWellFormed(), unicode[1].toWellFormed() === unicode[1]];
const delimiter = RegExp('([,;])');
const split = ['a,b;'.split(delimiter), 'a,b;'.split(delimiter, 2), 'abc'.split(RegExp('')),
  ''.split(RegExp('')), ''.split(delimiter), 'a'.split(undefined, 0),
  'a-b'.split(RegExp('(-)|(,)'))[2] === undefined];
const fixed = [(2.5).toFixed(), (1.005).toFixed(2), (-0.0001).toFixed(2), (-0).toFixed(2),
  Number('1e21').toFixed(2), Number.NEGATIVE_INFINITY.toFixed(2), (0.5).toFixed(100).length, (4).valueOf()];
const scientific = [(9.875).toExponential(2), (9.999).toExponential(2), (3.25).toPrecision(2),
  (0.000001).toPrecision(2), (0.0000001).toPrecision(2), (0).toExponential(2),
  Number.MIN_VALUE.toExponential(2), (1234).toPrecision(3), (1234).toPrecision(),
  (0.000001).toExponential(), Number.NEGATIVE_INFINITY.toPrecision(2)];
const radices = [(255).toString(16), (-35).toString(36), (1024).toString(2), (-0).toString(2),
  (0.0000001).toString(), (2 ** 85).toString(16), Number.POSITIVE_INFINITY.toString(2)];
function* sumValues(x) { yield x; yield 4; yield -x; }
let rejectedTail = 0;
function* badValues() { yield 1; yield 'bad'; rejectedTail += 1; yield 2; }
const bad = badValues();
let rejected = false;
try { Math.sumPrecise(bad); } catch (error) { rejected = true; }
const generatorSum = [Math.sumPrecise(sumValues(large)), rejected, bad.next().done, rejectedTail];
const source = {x: {value: 3}};
const target = {start: true, label: 'old'};
const assigned = Object.assign(target, source, ['array'], 'ab', null, {label: 'new'});
const objectAssign = [assigned === target, assigned.x === source.x, target[0], target[1], target.label, target.start];
const booleans = [Boolean(), Boolean(0n), Boolean(1n), Boolean('0'), Boolean([]), Boolean(Number.NaN)];
const filteredJson = JSON.stringify({id: 1, internal: 2, rows: [{id: 3, internal: 4, label: 'ok'}]}, ['rows', 'label', 'id', 'id']);
const uri = [encodeURIComponent('a+b /' + unicode[0]), decodeURIComponent('a+b%20%2f%F0%9F%98%80'), encodeURIComponent("!~*'()"),
  encodeURI('https://example.test/a b?x=+%#' + unicode[0]), decodeURI('/a%2fb?x=%2B%25%23%20%F0%9F%98%80')];
const prettyJson = [JSON.stringify({nested: [1], hidden: 2}, ['nested'], 2), JSON.stringify([1], null, '0123456789extra')];
const parsedJson = [JSON.parse(target) === target, JSON.parse(edited) === edited, JSON.parse('{"id":42}').id];
const reviverOrder = [];
const revived = JSON.parse('{"a":[1,2],"b":3}', (key, value) => {
  reviverOrder.push(key);
  if (key === 'b') return undefined;
  return typeof value === 'number' ? value * 2 : value;
});
const reviver = [revived, reviverOrder];
let invalidBase64 = 0;
for (const value of ['a', 'Zg=', 'Zg===', 'Zm-_']) {
  try { atob(value); } catch (error) { invalidBase64++; }
}
try { btoa(unicode[0]); } catch (error) { invalidBase64++; }
const base64 = [btoa('\u00ff\u0000A'), atob(' /wB B\n'), atob('Zh'), btoa(''), invalidBase64];
const rawString = [String.raw({raw: ['x\\n', 'y', 'z']}, 2),
  String.raw({raw: {0: 'a', 2: 'c', length: 3}}, true, null), String.raw({raw: []}, 'unused'),
  String.raw`x\n${2}y`, String.raw`\u{wrong}`];
return {edited, removed, words, groups, union, delegated, values, integer, widths, regex, modifiers, half, unicode, normalized, precise, generatorClose, wellFormed, split, fixed, scientific, radices, generatorSum, objectAssign, booleans, filteredJson, uri, prettyJson, parsedJson, reviver, base64, rawString};