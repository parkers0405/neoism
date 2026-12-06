"""Independent same-source overlay for the 240 residual non-byte keys (stdout TSV)."""
import argparse
import collections
import csv
import json
import os
from pathlib import Path
import re
import subprocess
import sys


def probes():
    constructors = 'AggregateError Array BigInt Boolean Date Error EvalError Headers Iterator Map Number Object Promise RangeError ReferenceError RegExp Set String Symbol SyntaxError TypeError URIError URL URLSearchParams WeakMap WeakSet'.split()
    functions = 'atob btoa decodeURI decodeURIComponent encodeURI encodeURIComponent isFinite isNaN parseFloat parseInt require structuredClone'.split()
    for h in constructors + functions:
        for k in ['length', 'name']:
            yield h, k, f'const d=Object.getOwnPropertyDescriptor({h},"{k}");return [{h}.{k},d.value,d.writable,d.enumerable,d.configurable];'
    for h in constructors + ['Function']:
        yield h, 'prototype', f'return typeof {h}.prototype;'
        yield h+'.prototype', 'constructor', f'return {h}.prototype.constructor === {h};'
    for h in constructors:
        if h.endswith('Error'):
            for k in ['name','message']:
                yield h+'.prototype', k, f'return {h}.prototype.{k};'
    for h, keys in [('Math','E LN10 LN2 LOG10E LOG2E PI SQRT1_2 SQRT2'), ('Number','EPSILON MAX_SAFE_INTEGER MAX_VALUE MIN_SAFE_INTEGER MIN_VALUE NEGATIVE_INFINITY NaN POSITIVE_INFINITY')]:
        for k in keys.split():
            yield h,k,f'const d=Object.getOwnPropertyDescriptor({h},"{k}");return [String({h}.{k}),String(d.value),d.enumerable,d.configurable,d.writable];'
    for k in ['arguments','caller','length','name']:
        yield 'Function.prototype',k,f'const d=Object.getOwnPropertyDescriptor(Function.prototype,"{k}");return [typeof d.get,typeof d.value,d.enumerable,d.configurable];'
    yield 'Array.prototype','length','return Array.prototype.length;'
    for h, expr in {'atob':'atob("YWI=")','btoa':'btoa("ab")','Infinity':'Infinity>1','NaN':'NaN!==NaN','undefined':'undefined===void 0','JSON':'JSON.parse("[1]")[0]','Math':'Math.abs(-2)','Promise':'await new Promise(r=>r(5))','Symbol':'typeof Symbol','require':'typeof require'}.items():
        yield h,'@global','return '+expr+';'
    yield 'Math','random','const x=Math.random();return x>=0 && x<1;'
    yield 'Date.prototype','setTime','const d=new Date(0);return [d.setTime(-321),d.toISOString()];'
    for k in 'dotAll global hasIndices ignoreCase multiline source sticky unicode'.split():
        yield 'RegExp.prototype',k,f'return [new RegExp("ab","dgimsuy").{k},new RegExp("c").{k}];'
    for key, src in {
        'create':'const p={x:1};return Object.create(p).x;',
        'getPrototypeOf':'const p={x:1};return Object.getPrototypeOf(Object.create(p))===p;',
        'defineProperty':'const x={};Object.defineProperty(x,"p",{value:3});return [x.p,Object.keys(x)];',
        'defineProperties':'const x={};Object.defineProperties(x,{p:{value:3},q:{value:4,enumerable:true}});return [x.p,x.q,Object.keys(x)];',
        'getOwnPropertyDescriptor':'return Object.getOwnPropertyDescriptor({x:2},"x");',
        'getOwnPropertyDescriptors':'return Object.getOwnPropertyDescriptors({x:2});',
        'getOwnPropertyNames':'return Object.getOwnPropertyNames(Object.defineProperty({x:1},"y",{value:0})).sort();',
    }.items(): yield 'Object',key,src
    for method, query in [('freeze','isFrozen'),('seal','isSealed'),('preventExtensions','isExtensible')]:
        src=f'const o={{x:1}};const a=Object.{query}(o);const b=Object.{method}(o);return [a,b===o,Object.{query}(o)];'
        for k in (method,query): yield 'Object',k,src
    for k,args in {'hasOwnProperty':'"x"','propertyIsEnumerable':'"x"','isPrototypeOf':'Object.create(o)','toLocaleString':'','toString':'','valueOf':''}.items():
        yield 'Object.prototype',k,'const o={x:1};return o.'+k+'('+args+')'+('===o' if k=='valueOf' else '')+';'
    for k,src in {'all':'return await Promise.all([Promise.resolve(1),2]);','allSettled':'return await Promise.allSettled([3,Promise.reject(4)]);','any':'return await Promise.any([Promise.reject(1),3]);','race':'return await Promise.race([4,5]);','resolve':'return await Promise.resolve(9);','reject':'try {await Promise.reject(7);} catch(e){return e;} return 0;','try':'return await Promise.try(x=>x+2,3);','withResolvers':'const a=Promise.withResolvers();a.resolve(6);return await a.promise;'}.items(): yield 'Promise',k,src
    for k,src in {'then':'return await Promise.resolve(4).then(x=>x+1);','catch':'return await Promise.reject(4).catch(x=>x+1);','finally':'let n=0;const x=await Promise.resolve(4).finally(()=>{n++;});return [x,n];'}.items(): yield 'Promise.prototype',k,src
    for prefix in ['', 'Async']:
        gen=('async ' if prefix else '')+'function* g(){try {yield 1;}catch(e){yield e;}return 2;}'
        aw='await ' if prefix else ''
        h=prefix+'Generator.prototype'
        for k,args in [('next',''),('return','4'),('throw','7')]:
            yield h,k,gen+f'const i=g();const a={aw}i.next();return [a,{aw}i.{k}({args})];'
        yield h,'constructor',gen+'return typeof Object.getPrototypeOf(Object.getPrototypeOf(g())).constructor;'
        yield prefix+'GeneratorFunction.prototype','prototype',gen+'return Object.getPrototypeOf(g).prototype === Object.getPrototypeOf(Object.getPrototypeOf(g()));'
    for h,k,src in [('AsyncIterator.prototype','Symbol(Symbol.asyncIterator)','async function* g(){yield 1;} const i=g();return i[Symbol.asyncIterator]()===i;'),('Iterator.prototype','Symbol(Symbol.iterator)','const i=[2].values();return i[Symbol.iterator]()===i;'),('Iterator.prototype','next','return [2].values().next();'),('Headers.prototype','Symbol(Symbol.iterator)','const h=new Headers({x:"y"});return h[Symbol.iterator]().next();')]: yield h,k,src
    for k in ['asyncIterator','iterator','toPrimitive','toStringTag']:
        yield 'Symbol',k,f'return [typeof Symbol.{k},String(Symbol.{k})];'
    for k,expr in [('description','s.description'),('toString','s.toString()'),('valueOf','s.valueOf()===s'),('Symbol(Symbol.toPrimitive)','s[Symbol.toPrimitive]()===s'),('Symbol(Symbol.toStringTag)','Symbol.prototype[Symbol.toStringTag]')]:
        yield 'Symbol.prototype',k,'const s=Symbol.iterator;return '+expr+';'


def observe(cmd, source, reference):
    p=subprocess.run(cmd,input=source,text=True,capture_output=True,timeout=15,env={**os.environ,'TZ':'UTC'})
    if reference:
        if p.returncode or not p.stdout.startswith('ok: '): raise RuntimeError((source,p.stdout,p.stderr))
        return 'value',json.loads(p.stdout[4:])
    if p.returncode:
        m=re.fullmatch(r'Some\(Diagnostic \{ kind: "(\w+)", message: ("(?:\\.|[^"\\])*"), line: .* \}\)\s*',p.stderr)
        if not m: raise RuntimeError((source,p.stderr))
        return m[1],json.loads(m[2])
    return 'value',json.loads(p.stdout)


def main():
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument('silly');ap.add_argument('reference')
    ap.add_argument('--check',action='store_true',help='fail on any change from the reviewed nonbyte-overlay.tsv')
    ap.add_argument('--focused',action='store_true',help='exercise record/symbol receiver edge cases and the record/symbol/rejection follow-up keys')
    a=ap.parse_args()
    inventory={(r['holder'],k) for r in csv.DictReader(Path(__file__).with_name('realm.tsv').read_text().splitlines(),delimiter='\t') for k in r['keys'].split()}
    seen=set(); counts=collections.Counter()
    lines=['holder\tkey\tstatus\treference\tsilly']
    focus={('Object.prototype',k) for k in 'hasOwnProperty isPrototypeOf propertyIsEnumerable toLocaleString toString valueOf'.split()} | {('Iterator.prototype','Symbol(Symbol.iterator)'),('AsyncIterator.prototype','Symbol(Symbol.asyncIterator)'),('Symbol','toPrimitive'),('Symbol','toStringTag'),('Symbol.prototype','Symbol(Symbol.toPrimitive)')}
    focus |= {('Promise','allSettled'),('Promise','reject'),('Promise.prototype','catch'),('Generator.prototype','throw'),('AsyncGenerator.prototype','throw')}
    if a.focused:
        fixture=Path(__file__).resolve().parents[1]/'examples/fixtures/realm_record_symbol_surface.js'
        src=fixture.read_text()
        ref=observe([a.reference,'/dev/stdin'],src,True);actual=observe([a.silly],src,False)
        if json.dumps(ref)!=json.dumps(actual): sys.exit(f'{fixture.name}: {ref} != {actual}')
    for h,k,src in sorted(probes()):
        if a.focused and (h,k) not in focus: continue
        assert (h,k) in inventory and (h,k) not in seen,(h,k)
        seen.add((h,k));ref=observe([a.reference,'/dev/stdin'],src,True);actual=observe([a.silly],src,False)
        enc=lambda v:json.dumps(v,separators=(',',':'),sort_keys=True)
        if enc(ref)==enc(actual): status='equal'
        elif actual[1] in ('Prototype member access is forbidden','Prototype access is forbidden','Prototype operation requires a script record'): status='authority'
        elif actual[1]=='Undefined is not JSON data; omit optional properties explicitly': status='JSON boundary'
        else: status='difference'
        counts[status]+=1;lines.append('\t'.join([h,k,status,enc(ref),enc(actual)]))
    if a.focused:
        if seen!=focus or counts['equal']!=len(focus): sys.exit('\n'.join(lines))
    else: assert len(seen)==240,len(seen)
    output='\n'.join(lines)+'\n'
    sys.stdout.write(output)
    print(dict(counts),file=sys.stderr)
    if a.check:
        expected=Path(__file__).with_name('nonbyte-overlay.tsv').read_text().splitlines()
        if a.focused: expected=expected[:1]+[line for line in expected[1:] if tuple(line.split('\t')[:2]) in focus]
        if lines==expected: return
        sys.exit('changed non-byte observation(s); diff the TSV before updating')


if __name__=='__main__': main()