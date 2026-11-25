"""Summarize ngfx-replay perf reports: steady-state frame time per capture.

usage: python -I scripts/replay_summary.py <replay dir or iteration_times.csv> ...
"""
import csv, pathlib, statistics, sys

def rows(path):
    with open(path, newline='') as f:
        return [{k.strip(): v.strip() for k, v in r.items()} for r in csv.DictReader(f)]

for arg in sys.argv[1:]:
    p = pathlib.Path(arg)
    files = [p] if p.is_file() else sorted(p.rglob('iteration_times.csv'))
    for f in files:
        r = rows(f)[2:]  # the first two iterations warm up
        if not r:
            continue
        ms = sorted(float(x['msFrameTime']) for x in r)
        reset = statistics.median(float(x['msResetTimePerFrame']) for x in r)
        print(f"{f.parent.parent.parent.name}: frame median {statistics.median(ms):.1f} ms "
              f"(min {ms[0]:.1f}, max {ms[-1]:.1f}, n={len(ms)}; reset {reset:.1f} ms not counted)")
