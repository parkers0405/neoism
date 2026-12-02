const seen = [];
const global = /(?<letter>a)|(b)/dgu;
global.lastIndex = 40;
const replace = '😀ab'.replaceAll;
const result = replace(...[global, (match, letter, b, offset, input, groups, extra) => {
    seen.push([match, letter === undefined, b === undefined, offset, input,
               groups.letter === letter, extra === undefined, global.lastIndex]);
    groups.letter = 'changed';
    global.lastIndex = 99;
    return match === 'a' ? '$&' : offset;
}]);
const sticky = /a/y;
sticky.lastIndex = 1;
const hit = 'ba'.replace(sticky, () => sticky.lastIndex);
const miss = 'ba'.replace(sticky, () => { throw 'unexpected sticky callback'; });
const plain = /a/;
plain.lastIndex = 19;
const single = 'aa'.replace(plain, () => undefined);
const zero = '😀'.replace(/(?:)/gu, (match, offset) => offset);
const anchored = 'aba'.replace(/a/gy, () => 'X');
const unchanged = 'b'.replace(/a/g, () => { throw 'unexpected callback'; });
const errors = [];
const marker = {x: 1};
try { 'a'.replaceAll(/a/, () => 'X'); } catch (e) { errors.push(e.kind); }
try { 'a'.replace(/a/, async () => 'X'); } catch (e) { errors.push(e.kind); }
try { 'a'.replace(/a/, String); } catch (e) { errors.push(e.kind); }
try { 'aa'.replace(/a/g, () => { throw marker; }); } catch (e) { errors.push(e.value === marker); }
return [seen, result, global.lastIndex, hit, miss, sticky.lastIndex, single,
        plain.lastIndex, zero, anchored, unchanged, errors, 'ab'.replace(/(a)/, '<$1>')];