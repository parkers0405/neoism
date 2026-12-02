"""Read a pristine 0.1.3 realm through its already-built examples/run. TSV to stdout."""
import argparse
import csv
import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path


REV = '99de27fb572d7b54962b9660e3dbb12895e9eeda'
VERIFY = 'requires behavioral verification'
MISSING = 'confirmed missing'
AUTH = 'deliberate authority difference'
FILES = {
    'array': 'Array', 'bigint': 'BigInt', 'buffer': 'Buffer',
    'bytes': 'Uint8Array atob btoa TextDecoder TextEncoder',
    'collections': 'Set Map Promise', 'sets': 'WeakMap WeakSet',
    'date': 'Date', 'iterator': 'Iterator IteratorHelper', 'regexp': 'RegExp',
    'string': 'String Math Number', 'mod': 'NaN undefined Infinity',
    'typed': 'ArrayBuffer Uint16Array Uint32Array Int32Array Float32Array Float64Array',
    'uri': 'encodeURI decodeURI encodeURIComponent decodeURIComponent',
    'web': 'URL URLSearchParams Headers structuredClone crypto',
    'object': 'Object Function Error EvalError URIError TypeError RangeError ReferenceError SyntaxError AggregateError Boolean Symbol JSON console parseInt parseFloat isFinite isNaN',
}
FILES = {name: 'src/builtins/' + f + '.rs' for f, names in FILES.items() for name in names.split()}
FILES.update(require='src/host.rs', Generator='src/builtins/collections.rs', AsyncGenerator='src/promise.rs',
             AsyncIterator='src/promise.rs', GeneratorFunction='src/promise.rs', AsyncGeneratorFunction='src/promise.rs')


def classification(owner, key):
    base = owner.split('.')[0]
    if owner == 'Uint8Array.prototype' and key in ('copyWithin every fill filter find findIndex findLast findLastIndex forEach map reduce reduceRight reverse set setFromBase64 setFromHex some sort').split():
        return 'implemented', 'src/runtime/byte_codec/uint8.rs; src/runtime/array_callbacks.rs::Iteration::uint8; examples/fixtures/uint8_instance.js'
    if owner == 'Headers.prototype' and key in 'set append delete get has getSetCookie'.split():
        return 'implemented', 'src/runtime/web_url/headers.rs::headers_call; examples/fixtures/reference_headers.js'
    if FILES[base] == 'src/builtins/typed.rs' and base != 'ArrayBuffer' and owner.endswith('.prototype') and key in 'at slice subarray fill reverse'.split():
        return 'implemented', 'src/runtime/byte_codec/wide.rs::wide_method; examples/wide_array_smoke.rs'
    if owner == 'crypto' or (owner, key) == ('Date', 'now'):
        return AUTH, 'README.md (host boundary and deterministic dates)'
    if (owner == 'Function' and key in ('@global', 'length', 'name')) or (owner == 'Function.prototype' and key in ('apply', 'bind', 'call')):
        return 'implemented', 'src/runtime/function_surface.rs; examples/reference_smoke.rs functions-only (script targets)'
    if (owner == 'Iterator' and key in ('@global', 'from')) or owner == 'IteratorHelper.prototype' or (
            owner == 'Iterator.prototype' and key in 'map filter take drop flatMap toArray reduce forEach some every find'.split()):
        return 'implemented', 'src/runtime/iterator_helpers.{rs,js}; examples/iterator_helpers_smoke.rs'
    if owner == 'console':
        if key in ('time', 'timeEnd', 'timeLog'):
            return AUTH, 'src/runtime/console.rs (VM steps, not wall time)'
        return 'implemented', 'src/runtime/console.rs; examples/console_smoke.rs (bounded data)'
    if (owner, key) == ('Array.prototype', 'toLocaleString') or (
            owner == 'Date.prototype' and key in ('toLocaleString', 'toLocaleDateString', 'toLocaleTimeString')):
        return 'implemented', 'examples/fixtures/reference_date_array_locale.js (fixed default zone UTC)'
    if (owner, key) == ('Object', 'getOwnPropertySymbols'):
        return 'implemented', 'examples/iterator_symbol_smoke.rs (own VM symbol slots, identity and ordering)'
    if owner == 'Date.prototype' and key in ('getYear', 'setYear'):
        return MISSING, 'src/members.rs::{allowed,builtin_member,array_method}'
    if (owner, key) in {('Array', 'isArray'), ('Array', 'of'), ('Number', 'isFinite')}:
        return 'implemented', 'src/runtime.rs (Array.isArray / Array.of / Number.isFinite dispatch)'
    if (owner, key) == ('structuredClone', '@global'):
        return 'implemented', 'src/runtime/structured_clone.rs::Engine::structured_clone (inert graph subset)'
    routes = {'date': 'date.rs', 'bigint': 'bigint.rs', 'regexp': 'regex.rs', 'sets': 'collection.rs',
              'collections': 'collection.rs', 'buffer': 'byte_codec/node_buffer.rs', 'typed': 'byte_codec/wide.rs',
              'bytes': 'byte_codec.rs', 'web': 'web_url.rs'}
    family = Path(FILES[base]).stem
    if family in routes and base not in ('Promise', 'Generator', 'structuredClone'):
        return VERIFY, 'src/members.rs; src/runtime/' + routes[family]
    return VERIFY, 'src/runtime.rs; src/members.rs (dispatch review required)'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('package', type=Path)
    parser.add_argument('runner', type=Path)
    a = parser.parse_args()
    if json.loads((a.package / '.cargo_vcs_info.json').read_text())['git']['sha1'] != REV:
        parser.error('wrong package revision')

    def run(js):
        output = subprocess.run([a.runner, '/dev/stdin'], input=js, text=True,
                                capture_output=True, timeout=10, check=True).stdout.strip()
        if not output.startswith('ok: '):
            raise ValueError(output)
        return json.loads(json.loads(output[4:]))

    names = set()
    for f in ('src/host.rs', 'src/builtins/mod.rs'):
        block = (a.package / f).read_text().split('pub const GLOBAL_NAMES:', 1)[1].split('];', 1)[0]
        names.update(re.findall(r'^\s*"(\w+)",', block, re.M))
    # Reserved, but not bound. A direct read (unlike typeof) must fail.
    try:
        run('return JSON.stringify([globalThis]);')
    except ValueError as e:
        if "Unknown identifier 'globalThis'" not in str(e):
            raise
    else:
        raise ValueError('globalThis became reachable')
    names.remove('globalThis')
    extras = {'IteratorHelper': 'Object.getPrototypeOf(Iterator.from([]).take(1))',
              'Generator': 'Object.getPrototypeOf(Object.getPrototypeOf((function*(){})()))',
              'AsyncGenerator': 'Object.getPrototypeOf(Object.getPrototypeOf((async function*(){})()))',
              'AsyncIterator': 'Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf((async function*(){})())))',
              'GeneratorFunction': 'Object.getPrototypeOf(function*(){})',
              'AsyncGeneratorFunction': 'Object.getPrototypeOf(async function*(){})'}
    out = csv.writer(sys.stdout, delimiter='\t', lineterminator='\n')
    out.writerow(['holder', 'reference_source', 'classification', 'silly_evidence_or_review_site', 'keys'])
    for name in sorted(names | extras.keys()):
        # Use ordinary reads for globals; enumerate own keys without invoking accessors.
        probe = '''function keys(x) { return Object.getOwnPropertyNames(x).concat(Object.getOwnPropertySymbols(x).map(s=>String(s))); }
const x = EXPR; const obj = x !== null && (typeof x === 'object' || typeof x === 'function');
return JSON.stringify([obj ? keys(x) : [], obj && x.prototype ? keys(x.prototype) : []]);'''
        static, proto = run(probe.replace('EXPR', extras.get(name, name)))
        holders = [(name + '.prototype', static)] if name in extras else [(name, ['@global'] + static), (name + '.prototype', proto)]
        for owner, keys in holders:
            by = defaultdict(list)
            for key in keys:
                by[classification(owner, key)].append(key)
            for (status, site), members in sorted(by.items()):
                ref = FILES[name]
                if name in ('Map', 'Set', 'Object'):
                    ref += ';src/builtins/sets.rs'
                out.writerow([owner, ref, status, site, ' '.join(sorted(members))])


if __name__ == '__main__':
    main()