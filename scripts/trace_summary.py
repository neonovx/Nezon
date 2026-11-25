"""Per-event GPU time from a GPU Trace export (trace.ps1 on a capture made
with VICTORY_PERF_RANGES=1): totals by kind of op and by pipeline, and the
top single events.

usage: python -I scripts/trace_summary.py <trace dir> [--top 25]
"""
import argparse, collections, csv, pathlib, re, sys


def main():
    a = argparse.ArgumentParser()
    a.add_argument('dir')
    a.add_argument('--top', type=int, default=25)
    o = a.parse_args()
    d = pathlib.Path(o.dir)
    frame = next(d.rglob('FRAME.xls'), None)
    events = next(d.rglob('D3DPERF_EVENTS.xls'), None)
    if frame:
        print(open(frame).read().strip())
    if not events:
        print('no D3DPERF_EVENTS.xls')
        return 1
    rows = []
    text = open(events, encoding='utf-8', errors='replace').read()
    text = text.split('\n', 1)[1]  # header
    # Event names may hold newlines: a record ends at a tab, a number, a newline.
    for m in re.finditer(r'(.*?)\t(-?[0-9.]+(?:[eE][-+]?\d+)?)\r?\n', text, re.S):
        rows.append((' '.join(m.group(1).split()), float(m.group(2))))
    total = sum(t for _, t in rows)
    print(f'{len(rows)} events, {total:.1f} ms in events')

    kind = collections.Counter()
    count = collections.Counter()
    pipe = collections.Counter()
    pcount = collections.Counter()
    for text, t in rows:
        k = text.split(' ', 1)[0]
        kind[k] += t
        count[k] += 1
        # The pipeline name: the shader hashes after the kind and its size.
        m = re.search(r'\[([a-z]+ [0-9a-f]{16}(?:[ ,]+[a-z]+ [0-9a-f]{16})*)\]', text)
        p = m.group(1) if m else ' '.join(text.split()[:2])
        pipe[(k, p)] += t
        pcount[(k, p)] += 1
    print('\nby kind (ms, count, us each):')
    for k, t in kind.most_common():
        print(f'  {k:12} {t:8.2f} {count[k]:6d} {t / count[k] * 1000:8.1f}')
    print(f'\ntop {o.top} pipelines (ms, count, us each):')
    for (k, p), t in pipe.most_common(o.top):
        n = pcount[(k, p)]
        print(f'  {t:7.2f} {n:5d} {t / n * 1000:8.1f}  {k} {p[:110]}')
    print(f'\ntop {o.top} single events:')
    for text, t in sorted(rows, key=lambda r: -r[1])[:o.top]:
        print(f'  {t:7.3f}  {text[:150]}')
    return 0


if __name__ == '__main__':
    sys.exit(main())
