const raw = new ArrayBuffer(12);
const a = new Uint16Array(raw, 2, 4), b = new Uint8Array(raw);
a.set([258, 3, 4, 5]);
const sub = a.subarray(1, -1), copy = sub.slice();
sub.fill(513).reverse();
a.set(a.subarray(0, 3), 1);
const entries = a.entries();
const first = entries.next().value;
a[1] = -1;
const signed = Int32Array.of(4294967295, 2147483648);
const u = new Uint32Array(signed);
const f = Float32Array.from([16777217, 2], (x,i) => x+i);
const d = Float64Array.of(Number.NaN, -3.5, Number.NaN);
let errors = 0;
function* gen() { yield -1; yield 4294967297; }
const g = new Uint32Array(gen());
g.subarray(1).set([9]);
g.set(gen());
try { new Uint32Array(raw, 2); } catch (e) { errors++; }
try { new Float64Array(raw); } catch (e) { errors++; }
try { Uint16Array(); } catch (e) { errors++; }
try { a.set([8,9], 3); } catch (e) { errors++; }
return [Uint16Array.BYTES_PER_ELEMENT, u.BYTES_PER_ELEMENT, Float64Array.BYTES_PER_ELEMENT,
    a.buffer === raw, sub.buffer === raw, copy.buffer === raw, ArrayBuffer.isView(d),
    a.length,sub.byteLength,sub.byteOffset, b.toHex(),copy.toString(),
    first,Array.from(entries),Array.from(sub.keys()),Array.from(f.values()),
    signed.at(-2),u.join(':'),d.includes(Number.NaN),d.indexOf(Number.NaN),a.lastIndexOf(513),errors,g.toString(),Buffer.copyBytesFrom(sub,1,1).toHex()];