"""Ranks one sweep's switch sets by median frame time against its baselines.

usage: python -I sweep_rank.py bench/results.csv <label prefix>
"""
import collections, csv, statistics, sys

path, prefix = sys.argv[1], sys.argv[2]
ms = collections.defaultdict(list)
with open(path, newline='') as f:
    for r in csv.DictReader(f):
        if r['label'].startswith(prefix) and r.get('ms') and not r.get('note'):
            ms[r['label'][len(prefix):]].append(float(r['ms']))
base = statistics.median(ms.pop('base', [float('nan')]))
print(f'baseline median {base:.1f} ms ({1000 / base:.2f} fps)')
for label, v in sorted(ms.items(), key=lambda kv: statistics.median(kv[1])):
    m = statistics.median(v)
    print(f'  {label:18} {m:7.1f} ms {(m - base) / base * 100:+6.1f}%  runs {", ".join(f"{x:.0f}" for x in v)}')
