const encoder = new TextEncoder();
const decoder = new TextDecoder('  UnIcOdE11Utf8\t');
const keep = new TextDecoder('utf8', {ignoreBOM: true});
const strict = new TextDecoder(undefined, {fatal: 1});
const bytes = encoder.encode('Aé🦀');
const copy = new Uint8Array(bytes);
const bom = new Uint8Array([239, 187, 191, 65]);
const bad = new Uint8Array([0xe2, 0x82, 65, 0xff, 0xf0, 0x9f]);
let rejected = false;
let badLabel = false;
let needsNew = false;
try { strict.decode(bad); } catch (error) { rejected = true; }
try { new TextDecoder('latin1'); } catch (error) { badLabel = true; }
try { Uint8Array(); } catch (error) { needsNew = true; }
const iterated = [];
for (const byte of bytes) {
    iterated.push(byte);
    if (iterated.length === 2) break;
}
for await (const byte of new Uint8Array([0, 255])) iterated.push(byte);
const binary = Uint8Array.fromHex('FbFf');
function* syncBytes() { yield* binary; }
async function* asyncBytes() { yield* binary; }
const repeated = Uint8Array.of(1, 2, 1);
const stop = {lastChunkHandling: 'stop-before-partial'};
let badTail = false;
try { Uint8Array.fromBase64('/x==', {lastChunkHandling: 'strict'}); } catch (error) { badTail = true; }
return {
    details: [encoder.encoding, decoder.encoding, decoder.fatal, keep.ignoreBOM, strict.fatal],
    bytes: [bytes.length, bytes.byteLength, bytes.byteOffset, bytes[1], bytes.at(-1), bytes[100] === undefined, bytes.at(-9) === undefined, bytes.toHex()],
    identity: [copy === bytes, bytes === bytes, new Map([[bytes, 9]]).get(bytes)],
    arrays: [Array.from(bytes), await Array.fromAsync(bytes, async (value, index) => value + index)],
    iterated,
    decoded: [decoder.decode(copy), decoder.decode(bom), decoder.decode(bom, {stream: false}), keep.decode(bom), decoder.decode(bad), decoder.decode()],
    coercion: [encoder.encode().toHex(), encoder.encode(123).toHex(), new Uint8Array(2.9).toHex(), new Uint8Array([256, -1.8, true, null, undefined]).toHex()],
    binary: [Uint8Array.BYTES_PER_ELEMENT, binary.BYTES_PER_ELEMENT, binary.toBase64(),
             binary.toBase64({alphabet: 'base64url', omitPadding: true}),
             Uint8Array.fromBase64(' -_8\n', {alphabet: 'base64url'}).toHex(),
             Uint8Array.fromBase64('/x==').toHex(), Uint8Array.fromBase64('YQ = =', {lastChunkHandling: 'strict'}).toHex(),
             Uint8Array.fromBase64('YWJjYQ=', stop).toHex(), Uint8Array.fromBase64('YWJjYQ', stop).toHex(), badTail],
    copies: [Uint8Array.of(257, -1.8, undefined).slice(-3, -1).toHex(),
             binary.slice(1, undefined).toHex(), binary.slice(2, 0).length, binary.slice() !== binary,
             Uint8Array.from(binary, (byte, index) => byte + index).toHex(),
             Uint8Array.from(new Set([257, 4])).toHex()],
    searches: [repeated.includes(1, -1), repeated.includes('1'), repeated.indexOf(1, -2),
               repeated.lastIndexOf(1), repeated.lastIndexOf(1, undefined), repeated.lastIndexOf(1, -4)],
    cursors: [Array.from(binary.keys()), Array.from(binary.values()), Array.from(binary.entries())],
    delegated: [Array.from(syncBytes()), await Array.fromAsync(asyncBytes())],
    text: [binary.join(':'), binary.toString(), Uint8Array.of().join('/')],
    changedCopies: [binary.toReversed().toHex(), binary.with(-1, 257).toHex(),
        Uint8Array.of(12, 2, 3, 2).toSorted().toHex(), binary.toHex(),
        Uint8Array.of(12, 2, 3, 2).toSorted((a, b) => b - a).toHex()],
    errors: [rejected, badLabel, needsNew]
};