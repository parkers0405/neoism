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
const dst = Uint8Array.of(0, 255), alias = dst;
const assigned = (dst['0'] = ' 0x101 ');
const post = alias[1]++;
const compound = (dst[0] += -2.9);
const misses = [];
const backing = Uint8Array.of(33, 65, 66, 67, 44);
const view = backing.subarray('1.9', -1), nested = view.subarray(-2, undefined);
const separate = nested.slice(), copiedView = new Uint8Array(view);
const encoded = encoder.encodeInto('éX', nested);
const decodedView = decoder.decode(nested);
const visited = [];
for (const b of view) { visited.push(b); backing[3] = 88; }
nested[1] += 1;
const empty = nested.subarray(99, 0);
const buf = new ArrayBuffer('5.9'), whole = new Uint8Array(buf);
const part = new Uint8Array(buf, '1.9', '2.8'), rest = new Uint8Array(part.buffer, 2, undefined);
part[1] = 42;
const independent = new Uint8Array(part, 9, 9);
rest[0] = 7;
let rangeFailures = 0;
const source = Uint8Array.of(7, 8, 9, 10), raw = source.buffer;
const rawCopy = raw.slice('1.9', -1), copyBytes = new Uint8Array(rawCopy);
source[1] = 80; copyBytes[1] = 90;
const measure = require('node:buffer').Buffer.byteLength;
const node = Buffer.from('c3a94142zz', 'hex'), nodeSlice = node.slice(1, -1), nodeSub = nodeSlice.subarray(1);
const nodeCopy = Buffer.from(nodeSlice, 0, 0), plain = new Uint8Array(node.buffer);
nodeSub[0] = 67;
plain[1] = 169;
let rawRejected = false;
try { Buffer.from(node.buffer); } catch (err) { rawRejected = true; }
try { new Uint8Array(buf, -1); } catch (error) { rangeFailures++; }
try { new Uint8Array(buf, 4, 2); } catch (error) { rangeFailures++; }
for (const key of ['2', '4294967294', '4294967295', '-0', '-1', '1.5', 'NaN', 'Infinity']) {
    try { dst[key] = 1n; misses.push(false); } catch (e) { misses.push(true); }
}
const stop = {lastChunkHandling: 'stop-before-partial'};
let badTail = false;
try { Uint8Array.fromBase64('/x==', {lastChunkHandling: 'strict'}); } catch (error) { badTail = true; }
const nodeResults = [Buffer.isBuffer(node), Buffer.isBuffer(nodeSlice), Buffer.isBuffer(nodeSub), !Buffer.isBuffer(plain), ArrayBuffer.isView(node),
        nodeSub.byteOffset, nodeSlice.buffer === node.buffer, nodeCopy.buffer !== node.buffer, node.toString(), nodeCopy.toString('hex'),
        node.toString('base64', 2), node.toString('ascii', 1, 2), Buffer.from(' -_8!ignored', 'base64').toString('base64url'),
        Buffer.alloc(5, 'abcd', 'hex').toString('hex'), Buffer.alloc(3, nodeSub).toString(), Buffer.allocUnsafe(2).toString('hex'),
        Buffer.allocUnsafeSlow(1).toString('hex'), Buffer.of(511,'1').toHex(), Buffer.from([1,-1]).toString('latin1',1),
        Buffer.from('🦀é','ucs2').toString('utf16le'), rawRejected, node.equals(plain), nodeSlice.equals(nodeCopy), nodeSub.toJSON()];
return {
    node: nodeResults,
    bufferCopies: [rawCopy !== raw, copyBytes.buffer === rawCopy, rawCopy.byteLength, copyBytes.toHex(), source.toHex(),
        raw.slice(3, 1).byteLength, raw.slice('-Infinity', 'Infinity').byteLength, raw.slice(-2, undefined).byteLength],
    bufferStats: [measure(nested), measure('é🦀'), measure('é🦀', 'ascii'), measure('é🦀', 'UCS-2'),
        measure('éx', 'hex'), measure('a b==', 'base64url'), measure('é', 'unknown'), Buffer.isEncoding('UtF-16Le'),
        Buffer.isEncoding(' utf8'), Buffer.isEncoding(123), Buffer.isBuffer(nested), Buffer.isBuffer(raw)],
    buffers: [buf.byteLength, whole.toHex(), independent.toHex(), rest.toHex(), part.byteOffset,
        whole.buffer === buf, nested.buffer === backing.buffer, independent.buffer !== buf,
        new Uint8Array(buf, 5).length, ArrayBuffer.isView(part), ArrayBuffer.isView(whole),
        ArrayBuffer.isView(buf), ArrayBuffer.isView(encoder), ArrayBuffer.isView({byteLength: 5}), rangeFailures],
    views: [view !== backing, nested.byteOffset, nested.byteLength, encoded, decodedView, visited,
        backing.toHex(), view[0], nested.at(-1), separate.toHex(), copiedView.toHex(), empty.byteOffset, empty.length,
        view.indexOf(195), nested.toBase64(), nested.toReversed().join(':'), Array.from(nested.entries())],
    writes: [assigned, post, compound, alias.toHex(), misses],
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