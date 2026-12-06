"""Serial differential on the same source bytes; stdout is an inventory-keyed overlay."""
import argparse
import csv
import hashlib
import json
import os
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
FIXTURES = HERE.parent / 'examples/fixtures'
UNKNOWN = 'requires behavioral verification'


def rows(path):
    with path.open() as stream:
        yield from csv.reader(stream, delimiter='\t')


def batches():
    mapping = defaultdict(set)
    for fixture, holder, keys in list(rows(HERE / 'data-fixtures.tsv'))[1:]:
        mapping[fixture].update((holder, key) for key in keys.split())
    for fixture, keys in mapping.items():
        yield fixture, (FIXTURES / (fixture + '.js')).read_bytes(), keys

    # Quantize transcendental results to avoid crediting or failing on libm's final bit.
    groups = {'-2.75': 'abs ceil floor round sign trunc', '0.375': 'acos asin asinh atan atanh cos cosh exp expm1 fround log log10 log1p log2 sin sinh sqrt tan tanh',
              '8': 'acosh cbrt clz32', '-3,4': 'atan2 hypot imul max min pow'}
    exprs = {key: f'Math.round(Math.{key}({args}) * 1000000)' for args, keys in groups.items() for key in keys.split()}
    yield 'math-finite', ('return [' + ','.join(exprs.values()) + '];').encode(), [('Math', k) for k in exprs]

    for prefix in ['', 'UTC']:
        methods = {'FullYear': '2004,1,29', 'Month': '14,0', 'Date': '0', 'Hours': '26,2', 'Minutes': '-1,30', 'Seconds': '61,100', 'Milliseconds': '1100'}
        calls = ['set' + prefix + name for name in methods]
        code = "const d=new Date('2001-03-04T05:06:07.008Z'); return [" + ','.join('[' + f'd.{call}({args}),d.toISOString()' + ']' for call, args in zip(calls, methods.values())) + '];'
        yield 'setters-' + (prefix or 'local'), code.encode(), [('Date.prototype', k) for k in calls]


def observe(command, source, reference, zone='UTC'):
    p = subprocess.run(command, input=source, capture_output=True, timeout=15, env={**os.environ, 'TZ': zone})
    output = p.stdout.decode().strip()
    if p.returncode or (reference and not output.startswith('ok: ')):
        raise ValueError((p.stderr.decode() or output)[:600])
    value = json.loads(output[4:] if reference else output)
    # Python equality alone equates true to 1. Canonicalize integral JSON numbers,
    # not strings, booleans, ordering of array elements, or object member names.
    def norm(v):
        if isinstance(v, float) and v.is_integer(): return int(v)
        if isinstance(v, list): return [norm(item) for item in v]
        if isinstance(v, dict): return {k: norm(item) for k, item in v.items()}
        return v
    return json.dumps(norm(value), ensure_ascii=True, sort_keys=True, separators=(',', ':'), allow_nan=False)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('silly', type=Path)
    ap.add_argument('psycho', type=Path)
    ap.add_argument('--remaining', action='store_true', help='also list unobserved inventory keys')
    ap.add_argument('--require-parity', action='store_true', help='exit nonzero for reproduced Boolean gaps too')
    args = ap.parse_args()
    unknown = {(holder, key) for holder, _, status, _, keys in list(rows(HERE / 'realm.tsv'))[1:] if status == UNKNOWN for key in keys.split()}
    mapped = set()
    passed = defaultdict(list)
    failures = 0
    gaps = {}
    # Do not normalize away host-time authority: demonstrate it before measuring
    # the Date operations on their shared UTC domain.
    source = b'const d=new Date(0);return [d.getTimezoneOffset(),d.getHours(),d.toISOString()];'
    for reference, command, prefix in [(False, [args.silly.resolve()], '[0,0'), (True, [args.psycho.resolve(), '/dev/stdin'], '[300,19')]:
        value = observe(command, source, reference, 'America/New_York')
        if value != prefix + ',"1970-01-01T00:00:00.000Z"]':
            raise ValueError('timezone boundary changed: ' + value)
    for key, expr, expected in [('toString', 'true.toString()', '"true"'), ('valueOf', 'false.valueOf()', 'false')]:
        item = ('Boolean.prototype', key)
        source = f'return {expr};'.encode()
        if observe([args.psycho.resolve(), '/dev/stdin'], source, True) != expected:
            raise ValueError('reference changed: ' + expr)
        try:
            value = observe([args.silly.resolve()], source, False)
        except ValueError as error:
            if f'Statically unsupported primitive member: {key}' not in str(error): raise
            gaps[item] = f'{expr}: reference={expected}, SillyScript preflight rejects'
        else:
            if value != expected: raise ValueError(expr + ': ' + value)
            passed[item].append(expr)
    for fixture, source, keys in batches():
        mapped.update(keys)
        try:
            ref = observe([args.psycho.resolve(), '/dev/stdin'], source, True)
            actual = observe([args.silly.resolve()], source, False)
            if actual != ref:
                raise ValueError('reference: ' + ref + '\ntarget: ' + actual)
        except (ValueError, subprocess.TimeoutExpired) as error:
            print(f'FAIL {fixture}: {error}', file=sys.stderr)
            failures += 1
            continue
        digest = hashlib.sha256(ref.encode()).hexdigest()[:16]
        for key in keys:
            passed[key].append(f'{fixture}:{digest}')
    universe = {(row[0], k) for row in list(rows(HERE / 'realm.tsv'))[1:] for k in row[-1].split()}
    if mapped - universe: raise ValueError(f'stale inventory keys: {mapped - universe}')
    print('holder\tkey\tstatus\tevidence')
    remaining = unknown - passed.keys() - gaps.keys()
    for item in sorted(unknown):
        if item in gaps: print(*item, 'discrepancy', gaps[item], sep='\t')
        elif item in passed: print(*item, 'equal on fixture', ' '.join(passed[item]), sep='\t')
        elif args.remaining: print(*item, 'unobserved', '', sep='\t')
    print(f'{len(unknown)} initially unknown; {len(unknown & passed.keys())} observed equal; {len(unknown & gaps.keys())} discrepancies; {len(remaining)} remaining; {failures} unexpected batch failures', file=sys.stderr)
    return bool(failures or (args.require_parity and gaps))


if __name__ == '__main__':
    sys.exit(main())