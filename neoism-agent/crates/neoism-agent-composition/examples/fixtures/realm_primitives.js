const s=' \tAÉz  ';
return [s.trim(),s.trimStart(),s.trimEnd(),s.trimLeft(),s.trimRight(),s.toLowerCase(),s.toUpperCase(),s.concat(false,2),
    Array.from('a🌻'), 'a-a'.replaceAll('a','b'), Number.parseInt('ff!',16),Number.parseFloat(' -12.5e1xx'),
    Number.isInteger(2.1),Number.isInteger('2'),Number.isSafeInteger(2**53),Number.isSafeInteger(-1),
    BigInt('0xff').toString(10),String((16n).valueOf())];