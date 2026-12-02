const D = Date;
const epoch = new D('1970-01-01T05:30:00+05:30');
const before = new D(-1.9);
const bad = new D('not a date');
const latest = new D(8640000000000000);
const earliest = new D(-8640000000000000);
let rangeError = false;
try { bad.toISOString(); } catch (e) { rangeError = true; }
const edited = new D('invalid');
const unchanged = Number.isNaN(edited.setUTCMonth(4));
edited.setUTCFullYear(5, 1, 29);
const repaired = edited.toISOString();
edited.setMonth(12, 1);
edited.setUTCHours(-1, 61, 2, 300);
return {
    parse: [D.parse('1969-12-31T23:30:00-0130'), D.parse('1970-01-01t00:00:00.12399z'),
        D.parse('2000-02-29'), D.parse('1970-01'), D.parse('1970-01-01T24:00Z'),
        D.parse('1900-02-29T00:00:00Z'), D.parse('+275760-09-13T01:00:00+01:00'),
        Number.isNaN(D.parse('1970-01-01T00:00:00+24:00'))],
    utc: [D.UTC(1970), D.UTC(70.9), D.UTC(1971, -12), D.UTC(1969, 11, 32),
        D.UTC(1970, 0, 1, -1, 60, -1, 999), D.UTC('1970', 0, 1, 0, 0, 0, 1, 999),
        Number.isNaN(D.UTC()), Number.isNaN(D.UTC(1970, undefined)),
        Number.isNaN(D.UTC(275760, 8, 13, 0, 0, 0, 1)), D.UTC('0x7b2', '\ufeff ')],
    values: [epoch.getTime(), before.valueOf(), before.toISOString(), latest.toISOString(),
        earliest.toISOString(), D.parse(earliest.toISOString()), new D(-0.9).getTime(),
        new D(epoch).toJSON(), typeof epoch, epoch !== new D(0)],
    invalid: [Number.isNaN(bad.getTime()), Number.isNaN(bad.valueOf()), bad.toJSON(), rangeError,
        Number.isNaN(new D(8640000000000001).getTime()), Number.isNaN(new D(undefined).getTime())],
    fields: [before.getUTCFullYear(), before.getUTCMonth(), before.getUTCDate(), before.getUTCDay(),
        before.getUTCHours(), before.getUTCMinutes(), before.getUTCSeconds(), before.getUTCMilliseconds(),
        epoch.getUTCDay(), latest.getUTCFullYear(), earliest.getUTCFullYear(), Number.isNaN(bad.getUTCDate())],
    utcText: [epoch.toUTCString(), before.toUTCString(), earliest.toUTCString(), bad.toUTCString()],
    gmtParse: [D.parse(epoch.toUTCString()), new D(before.toGMTString()).getTime(),
        D.parse('Tue, 29 Feb 2000 00:00:00 GMT')],
    aliases: [before.toString(), bad.toString(), epoch.toGMTString() === epoch.toUTCString()],
    parts: [before.toDateString(), before.toTimeString(), bad.toDateString(), bad.toTimeString()],
    localNames: [before.getFullYear(), before.getMonth(), before.getDate(), before.getDay(), before.getHours(),
        before.getMinutes(), before.getSeconds(), before.getMilliseconds(), before.getTimezoneOffset(),
        Number.isNaN(bad.getTimezoneOffset())],
    components: [new D(70, 0).toISOString(), new D(1970, 0, 1, 0, 0, -1, 999).getTime(),
        new D(2000, 1, 30).toISOString(), Number.isNaN(new D(2000, undefined).getTime())],
    setters: [unchanged, repaired, edited.toISOString(), Number.isNaN(edited.setSeconds(undefined))],
    json: JSON.stringify([epoch, { date: bad }])
};