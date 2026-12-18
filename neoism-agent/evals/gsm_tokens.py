"""Paired zero-shot GSM8K sample, counting all MLX calls per fresh session."""
import argparse
import json
import re
import threading
import urllib.request
from http.server import ThreadingHTTPServer
from pathlib import Path
from hermes_replay import trial, workspace
from sales_live import Live

URL = 'https://raw.githubusercontent.com/openai/grade-school-math/master/grade_school_math/data/test.jsonl'


def run(name, prompt):
    with workspace() as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Live) as server:
        server.limit = 256
        server.usage = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            answer, _ = trial(name, Path(tmp).resolve(), server, prompt)
        finally:
            server.shutdown()
        if not server.usage:
            raise ValueError('No MLX usage data')
        nums = re.findall(r'-?\d+(?:\.\d+)?', answer.replace(',', ''))
        return nums[-1] if nums else None, server.usage


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--first', type=int, default=1)
    parser.add_argument('--last', type=int, default=10)
    args = parser.parse_args()
    if not 1 <= args.first <= args.last:
        parser.error('Use 1-based inclusive question numbers')
    with urllib.request.urlopen(URL, timeout=30) as data:
        tasks = [json.loads(next(data)) for _ in range(args.last)]
    names = ('Neoism', 'Hermes')
    totals = {name: [0]*5 for name in names}
    print('row agent gold last_number correct calls input cached output', flush=True)
    for i in range(args.first - 1, args.last):
        task = tasks[i]
        gold = task['answer'].split('#### ')[-1].replace(',', '').strip()
        prompt = task['question']+'\nSolve briefly. End with #### followed by the numeric answer.'
        for name in names[::(-1)**i]:
            pred, calls = run(name, prompt)
            stats = [int(pred is not None and float(pred) == float(gold)), len(calls),
                     sum(c['prompt_tokens'] for c in calls),
                     sum(c['prompt_tokens_details']['cached_tokens'] for c in calls),
                     sum(c['completion_tokens'] for c in calls)]
            print(i+1, name, gold, pred, *stats, flush=True)
            totals[name] = [a+b for a,b in zip(totals[name], stats)]
    for name, stats in totals.items():
        total = stats[2]+stats[4]
        print(name, *stats, 'total', total, 'per correct', total/stats[0] if stats[0] else None)