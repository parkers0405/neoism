return [Number(), Number('\ufeff '), Number('0x20'), Number('0b101'), Number('0o11'),
    Object.is(Number('-0'), -0), Number('1.25e2'), Number.isNaN(Number(undefined)),
    Number.isNaN(Number('1e')), Number.isNaN(Number('-0x1')), Number.isNaN(Number('inf')),
    isNaN('bad'), isNaN('0x20'), isFinite(null), isFinite(' +Infinity '),
    Number.isFinite('12'), isFinite('12'), (255n).toString('0x10'), String(BigInt.asIntN('0b1000', 255n)),
    (255).toString('0x10'), (1.25).toFixed('0b10'), (125).toPrecision('0o2'), (125).toExponential('0x1'),
    parseInt('ff!', '0x10'), parseInt('11z', 4294967298), parseInt('123z', 'invalid'),
    String.fromCodePoint('0x1f33b'), String.fromCharCode('0xd83c', '0xdf3b'),
    'x'.padStart('0b100', 'ab'), 'x'.padEnd('invalid', '!')];