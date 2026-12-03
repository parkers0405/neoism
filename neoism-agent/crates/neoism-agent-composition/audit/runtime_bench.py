"""Fresh-process benchmark. Usage: python3 runtime_bench.py REALM_EVAL PSYCHOSCRIPT_RUN"""
import json
import statistics
import subprocess
import sys
import time


def main(silly, psycho):
    cases = [
        ("minimal return", "return 1;", 1),
        ("500 loop iterations", "let s=0; for(let i=0;i<500;i++){s+=i;} return s;", 124750),
        ("JSON map/reduce", "const a=JSON.parse('" + json.dumps(list(range(100))) + "'); return a.map(x=>x*2).reduce((a,b)=>a+b,0);", 9900),
        ("25 promise reactions", "let p=Promise.resolve(0); for(let i=0;i<25;i++){p=p.then(x=>x+1);} return await p;", 25),
    ]
    for label, source, expected in cases:
        times = [[], []]
        for i in range(22):  # two warmup pairs, then twenty measured pairs
            for idx in (i % 2, 1 - i % 2):
                cmd = [silly] if idx == 0 else [psycho, '/dev/stdin']
                start = time.perf_counter_ns()
                p = subprocess.run(cmd, input=source, text=True, capture_output=True, timeout=10, check=True)
                ms = (time.perf_counter_ns() - start) / 1e6
                if json.loads(p.stdout.removeprefix('ok: ')) != expected:
                    raise ValueError((label, cmd, p.stdout))
                if i >= 2:
                    times[idx].append(ms)
        print(label, 'median ms (SillyScript, PsychoScript):', *(round(statistics.median(t), 3) for t in times), flush=True)


if __name__ == '__main__':
    main(*sys.argv[1:])