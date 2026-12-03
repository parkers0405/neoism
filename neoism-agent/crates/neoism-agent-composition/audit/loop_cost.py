"""Isolate loop costs with paired, same-shape 0/500 iteration CLI runs."""
import json
import random
import statistics
import subprocess
import sys
import time


def main(silly, psycho):
    rng = random.Random(500)
    for label, body in [('empty', ';'), ('add', 's+=i;'), ('block add', '{s+=i;}')]:
        deltas = [[], []]
        for sample in range(25):
            jobs = [(engine, n) for engine in range(2) for n in (0, 500)]
            rng.shuffle(jobs)
            times = {}
            for engine, n in jobs:
                code = f'let s=0; for(let i=0;i<{n};i++){body} return s;'
                cmd = [silly] if engine == 0 else [psycho, '/dev/stdin']
                start = time.perf_counter_ns()
                p = subprocess.run(cmd, input=code, text=True, capture_output=True, check=True, timeout=10)
                times[engine, n] = (time.perf_counter_ns() - start) / 1e6
                if json.loads(p.stdout.removeprefix('ok: ')) != (124750 if n and body != ';' else 0):
                    raise ValueError((code, p.stdout))
            if sample >= 4:
                for engine in range(2):
                    deltas[engine].append(times[engine, 500] - times[engine, 0])
        print(label, 'median paired 500-0 ms (SillyScript, PsychoScript):', *(round(statistics.median(t), 3) for t in deltas))


if __name__ == '__main__':
    main(*sys.argv[1:])