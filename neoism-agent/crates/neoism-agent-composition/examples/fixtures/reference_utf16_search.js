const text = 'a🌻b🌻';
const keys = []; for (const source of [null, undefined, true, 42, '🌻']) { for (const key in source) keys.push(key); }
const properties = [text.length, text[3], Object.keys('🌻'), Object.getOwnPropertyNames('🌻'), Object.hasOwn('🌻',1), Array.from('🌻'), '🌻' < '\ue000'];
properties.push(keys);
return [text.indexOf('b'), text.indexOf('🌻', 2), text.lastIndexOf('🌻', 3), text.lastIndexOf(''), text.indexOf('', 2), text.startsWith('b', 3), text.startsWith('b', 2), text.endsWith('🌻', 3), text.endsWith('🌻', 2), text.includes('b', 3), text.startsWith('', 2), text.slice(-3), text.substring(3, 1), text.substr(-3, 1), text.substring(2,2), '🌻'.padEnd(4, '🌻'), text.at(-3), text.charAt(3), properties];