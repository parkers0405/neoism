"""Behavioral overlay for the original 266 unobserved byte-family rows, serial/no builds."""
import argparse
from collections import Counter
import hashlib
import sys
from pathlib import Path

from data_diff import FIXTURES, HERE, UNKNOWN, observe, rows

WIDE = 'Uint16Array Uint32Array Int32Array Float32Array Float64Array'.split()
CTORS = ['ArrayBuffer', 'Buffer', 'Uint8Array', 'TextDecoder', 'TextEncoder', *WIDE]


def keys(holder, words):
    return {(holder, k) for k in words.split()}


def batches():
    byte = keys('TextEncoder', '@global') | keys('TextEncoder.prototype', 'encode encodeInto encoding')
    byte |= keys('TextDecoder', '@global') | keys('TextDecoder.prototype', 'decode encoding fatal ignoreBOM')
    byte |= keys('ArrayBuffer', '@global isView') | keys('ArrayBuffer.prototype', 'slice byteLength')
    byte |= keys('Uint8Array', '@global of from fromBase64 fromHex BYTES_PER_ELEMENT')
    byte |= keys('Uint8Array.prototype', 'BYTES_PER_ELEMENT at buffer byteLength byteOffset entries includes indexOf join keys lastIndexOf length slice subarray toBase64 toHex toReversed toSorted toString with')
    byte |= keys('Buffer', 'isBuffer isEncoding byteLength alloc allocUnsafe allocUnsafeSlow of from') | keys('Buffer.prototype', 'slice subarray equals toJSON toString')
    yield 'byte_codec_smoke', (FIXTURES / 'byte_codec_smoke.js').read_text(), byte, False

    bulk = keys('Buffer', '@global compare concat copyBytesFrom poolSize') | keys('Buffer.prototype', 'compare copy fill includes indexOf lastIndexOf swap16 write')
    # The existing round-trip loop also calls numeric aliases. They receive
    # separate credit below only after independent fixed-byte reads and raw writes.
    yield 'buffer_operations', (FIXTURES / 'buffer_operations.js').read_text(), bulk, False
    for width in [32, 64]:
        method = 'swap' + str(width)
        code = f"const b=Buffer.from('ee0123456789abcdefff','hex'), v=b.subarray(1,-1);const same=v.{method}()===v;let bad=false;try{{v.subarray(1).{method}();}}catch(e){{bad=true;}}return [same,b.toHex(),bad];"
        yield method, code, keys('Buffer.prototype', method), False

    tails = ('UInt8 Uint8 Int8 UInt16LE Uint16LE UInt16BE Uint16BE Int16LE Int16BE UInt32LE Uint32LE UInt32BE Uint32BE Int32LE Int32BE FloatLE FloatBE DoubleLE DoubleBE UIntLE UintLE UIntBE UintBE IntLE IntBE BigInt64LE BigInt64BE BigUInt64LE BigUint64LE BigUInt64BE BigUint64BE').split()
    for suffix in tails:
        r, w = 'read' + suffix, 'write' + suffix
        v = ('-72623859790382856n' if suffix.startswith('BigInt') else '18364758544493064720n' if suffix.startswith('Big') else '-2.75' if suffix.startswith(('Double', 'Float')) else '-39' if suffix.startswith('Int') else '201')
        # Distinct read and write vectors: reversing both implementations cannot pass.
        code = f"const source=Buffer.from('00e10102030405060708ff','hex').subarray(1,-1); const dest=Buffer.alloc(11,90), view=dest.subarray(1,-1); return [String(source.{r}(1,3)),view.{w}({v},1,3),dest.toHex()];"
        yield suffix, code, keys('Buffer.prototype', r + ' ' + w), False

    for c in WIDE:
        code = f"""const src={c}.from([2,4,2],(n,i)=>n+i), init={c}.of(2,-1,2,8);
const raw=init.buffer, view=new {c}(raw,{c}.BYTES_PER_ELEMENT,3); view.set(src.subarray(0,2),1);
const it=view.entries(), first=it.next().value; init[2]=11; const seen=[]; for(const x of view) seen.push(x);
return [src.toString(),init.join(':'),{c}.BYTES_PER_ELEMENT,view.BYTES_PER_ELEMENT,view.buffer===raw,view.byteLength,view.byteOffset,view.length,view.includes(11),view.indexOf(11),init.lastIndexOf(2),first,Array.from(it),Array.from(view.keys()),Array.from(view.values()),seen];"""
        yield c, code, keys(c, '@global from of BYTES_PER_ELEMENT') | keys(c + '.prototype', 'BYTES_PER_ELEMENT buffer byteLength byteOffset entries includes indexOf join keys lastIndexOf length set toString'), False

    group = set().union(*(keys(c+'.prototype','values Symbol(Symbol.iterator)') for c in ['Uint8Array', *WIDE]))
    yield 'typed-receivers', (FIXTURES/'byte_iterator_receivers.js').read_text(), group, False

    for c in CTORS:
        # Direct static access (also exercises preflight); alias reads must return
        # a primitive, never a callable with the correct display name.
        yield c+'-metadata', f"const C={c};return [{c}.name,{c}.length,C.name+'!',C.length+1];", keys(c, 'name length'), False
        args = "'x'" if c == 'Buffer' else '' if c.startswith('Text') else '2'
        for holder, key, expr in [(c, 'prototype', f'Object.getPrototypeOf(new {c}({args}))==={c}.prototype'), (c + '.prototype', 'constructor', f'new {c}({args}).constructor==={c}')]:
            yield c+'-'+key, 'return '+expr+';', keys(holder, key), True


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('silly', type=Path)
    ap.add_argument('psycho', type=Path)
    ap.add_argument('--only', nargs='+', help='exact batch identifiers; do not repeat passing batches')
    ap.add_argument('--require-parity', action='store_true', help='retained for compatibility; behavioral mismatches always fail')
    ap.add_argument('--durable-receivers', action='store_true', help='also compare validated checkpoint/resume results for typed-receivers')
    args = ap.parse_args()
    cases = list(batches())
    mapped = [item for _, _, group, _ in cases for item in group]
    inventory = {(holder, k) for holder, _, status, _, words in list(rows(HERE/'realm.tsv'))[1:] if status == UNKNOWN and holder.split('.')[0] in CTORS for k in words.split()}
    if set(mapped) != inventory or len(mapped) != len(inventory):
        raise ValueError(f'manifest drift: missing {inventory-set(mapped)}, extra {set(mapped)-inventory}, duplicates {[k for k,n in Counter(mapped).items() if n>1]}')
    if args.only and set(args.only)-{n for n, *_ in cases}: ap.error('unknown batch id')
    counts = Counter()
    print('holder\tkey\tstatus\tbatch\treference-result-sha256-prefix')
    for name, code, group, guarded in cases:
        if args.only and name not in args.only: continue
        source = code.encode()
        ref = observe([args.psycho.resolve(), '/dev/stdin'], source, True)
        try:
            actual = observe([args.silly.resolve()], source, False)
            status = 'equal' if actual == ref else 'mismatch'
            if name == 'typed-receivers' and args.durable_receivers and status == 'equal':
                actual = observe([args.silly.resolve(), '--byte-receivers'], source, False)
                status = 'equal' if actual == ref else 'mismatch'
        except ValueError as error:
            actual = str(error)
            status = 'prototype boundary' if guarded and ref == 'true' and 'Prototype member access is forbidden' in actual else 'mismatch'
        if status == 'mismatch': print(f'{name}: reference={ref}, target={actual}', file=sys.stderr)
        digest = hashlib.sha256(ref.encode()).hexdigest()[:16]
        for h, k in sorted(group):
            counts[status] += 1
            print(h,k,status,name,digest,sep='\t')
    print(dict(counts), file=sys.stderr)
    return bool(counts['mismatch'])


if __name__ == '__main__':
    sys.exit(main())