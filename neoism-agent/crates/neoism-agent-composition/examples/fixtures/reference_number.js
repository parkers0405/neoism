const pattern = /a/g;
pattern.lastIndex = '0x2';
const start = pattern.exec('aaa').index;
const afterMatch = pattern.lastIndex;
pattern.lastIndex = 'bad';
return [Number(), Number('\ufeff '), Number('0x20'), Number('0b101'), Number('0o11'),
    Object.is(Number('-0'), -0), Number('1.25e2'), Number.isNaN(Number(undefined)),
    Number.isNaN(Number('1e')), Number.isNaN(Number('-0x1')), Number.isNaN(Number('inf')),
    isNaN('bad'), isNaN('0x20'), isFinite(null), isFinite(' +Infinity '),
    Number.isFinite('12'), isFinite('12'), (255n).toString('0x10'), String(BigInt.asIntN('0b1000', 255n)),
    (255).toString('0x10'), (1.25).toFixed('0b10'), (125).toPrecision('0o2'), (125).toExponential('0x1'),
    parseInt('ff!', '0x10'), parseInt('11z', 4294967298), parseInt('123z', 'invalid'),
    String.fromCodePoint('0x1f33b'), String.fromCharCode('0xd83c', '0xdf3b'),
    'x'.padStart('0b100', 'ab'), 'x'.padEnd('invalid', '!'), Math.max('0x20', 2), Math.abs(''), Number.isNaN(Math.floor('bad')),
    Number.isNaN(Math.pow(1, Number('Infinity'))), Number.isNaN(1 ** Number('bad')), Math.pow(-4, 3), Math.hypot(2, 3, 6), Math.hypot(1, 2, 2, 4), start, afterMatch, Number.isNaN(pattern.lastIndex), (-12.625).toString(2), (0.5).toString(3), Number.MIN_VALUE.toString(2).length];