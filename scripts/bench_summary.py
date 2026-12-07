"""Frame split of one bench.ps1 run, compared with the best run so far.

usage: python -I bench_summary.py <log> --label L [--env E] [--commit C]
           [--warm 10] [--window 20] [--results bench/results.csv] [--seconds N] [--max-making 50]

Samples are the runtime's one-second frame reports (VICTORY_REPORT_SECONDS=1)
from `warm` to `warm + window` seconds after the heavy scene started. Parts
of a frame, as the report gives them (ms a frame):
  prep      preparing submissions (copies and textures sent up)
  gpu_wait  waiting for the GPU
  back      copying GPU writes back to title memory
  other     the rest: the title's own CPU work and everything not above

A window whose samples show more than --max-making pipelines still being made (a cold or new exe) is
INVALID: printed in the summary and written to the CSV's note column (so it never counts as 'best').
"""
import argparse, csv, datetime as dt, os, re, statistics, sys

ANSI = re.compile(r'\x1b\[[0-9;]*m')
TS = re.compile(r'^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z')
FPS = re.compile(r'([0-9.]+) fps, ([0-9.]+) ms/frame \(([0-9.]+) preparing: copies ([0-9.]+) ms ([0-9.]+) MB, '
                 r'textures ([0-9.]+) ms[^;]*; ([0-9.]+) on the GPU; ([0-9.]+) copying back ([0-9.]+) MB\), ([0-9.]+) draws/frame')
# Every frame's ms (VICTORY_REPORT_SECONDS=1 lines from crate::host Meter::frame_times_line).
TIMES = re.compile(r'frame times: longest ([0-9.]+) ms \(prep ([0-9.]+), GPU wait ([0-9.]+), copy-back ([0-9.]+)\);.* ms: ([0-9. ]+)')
# The card's own timestamps around submissions (VICTORY_CARD_SPANS=1, crate::host::spans).
# 'dropped N without a host pipeline (M being made)' in the same one-second report.
MAKING = re.compile(r'dropped ([0-9]+) without a host pipeline \(([0-9]+) being made\)')
CARD = re.compile(r"the card's own stamps per frame: ([0-9.]+) submissions, working ([0-9.]+) ms, "
                  r"idle between them ([0-9.]+) ms, the longest ([0-9.]+) ms")
FIELDS = ['when', 'label', 'commit', 'env', 'samples', 'fps', 'ms', 'prep', 'upload_mb', 'gpu_wait', 'back',
          'other', 'p90_ms', 'draws', 'seconds', 'note']


def ts(line):
    m = TS.match(line)
    return dt.datetime.fromisoformat(m.group(1)[:26]) if m else None


def main():
    a = argparse.ArgumentParser()
    a.add_argument('log')
    a.add_argument('--label', default='run')
    a.add_argument('--env', default='')
    a.add_argument('--commit', default='')
    a.add_argument('--warm', type=float, default=10)
    a.add_argument('--window', type=float, default=20)
    a.add_argument('--results', default='')
    a.add_argument('--seconds', default='')
    a.add_argument('--max-making', type=int, default=50)
    o = a.parse_args()

    heavy, rows, note = None, [], ''
    frames, longest, card = [], [], []
    making, dropped = [], []
    with open(o.log, encoding='utf-8', errors='replace') as f:
        for raw in f:
            line = ANSI.sub('', raw)
            t = ts(line)
            if 'heavy scene started' in line and heavy is None:
                heavy = t
            elif 'device removed' in line:
                note = 'DEVICE REMOVED'
            elif heavy and t and "the card's own stamps per frame" in line:
                d = (t - heavy).total_seconds()
                if o.warm <= d <= o.warm + o.window and (m := CARD.search(line)):
                    card.append(tuple(float(x) for x in m.groups()))
            elif heavy and t and 'frame times: ' in line:
                d = (t - heavy).total_seconds()
                if o.warm <= d <= o.warm + o.window and (m := TIMES.search(line)):
                    frames += [float(x) for x in m.group(5).split()]
                    longest.append(tuple(float(x) for x in m.groups()[:4]) + (round(d),))
            elif heavy and t and ' fps, ' in line:
                d = (t - heavy).total_seconds()
                if o.warm <= d <= o.warm + o.window and (m := FPS.search(line)):
                    v = [float(x) for x in m.groups()]
                    rows.append(dict(ms=v[1], prep=v[2], upload_mb=v[4], gpu_wait=v[6], back=v[7], draws=v[9]))
                    if (mk := MAKING.search(line)):
                        dropped.append(int(mk.group(1)))
                        making.append(int(mk.group(2)))
    if heavy is None:
        print(f'{o.label}: the heavy scene never started ({o.log}) {note}')
        return 1
    if len(rows) < 3:
        print(f'{o.label}: only {len(rows)} samples in the window ({o.log}) {note}')
        return 1
    if making and max(making) > o.max_making:
        inv = f'INVALID: pipelines being made in the window (max {max(making)}, dropped draws max {max(dropped)})'
        note = f'{note}; {inv}' if note else inv
    med = lambda k: statistics.median(r[k] for r in rows)
    ms = med('ms')
    res = dict(when=dt.datetime.now().strftime('%Y-%m-%d %H:%M'), label=o.label, commit=o.commit, env=o.env,
               samples=len(rows), fps=round(1000 / ms, 2), ms=round(ms, 1), prep=round(med('prep'), 1),
               upload_mb=round(med('upload_mb'), 1), gpu_wait=round(med('gpu_wait'), 1), back=round(med('back'), 1),
               other=round(ms - med('prep') - med('gpu_wait') - med('back'), 1),
               p90_ms=round(sorted(r['ms'] for r in rows)[int(len(rows) * 0.9) - 1], 1),
               draws=round(med('draws')), seconds=o.seconds, note=note)
    best = None
    if o.results and os.path.exists(o.results):
        with open(o.results, newline='') as f:
            old = [r for r in csv.DictReader(f) if r.get('ms') and not r.get('note')]
        if old:
            best = min(old, key=lambda r: float(r['ms']))
    print(f"{res['label']}: {res['fps']} fps, {res['ms']} ms a frame (p90 {res['p90_ms']}, {res['samples']} samples) = "
          f"prep {res['prep']} ({res['upload_mb']} MB up) + GPU wait {res['gpu_wait']} + copy-back {res['back']} "
          f"+ other {res['other']}; {res['draws']} draws; run {res['seconds']} s {note}")
    if frames:
        s = sorted(frames)
        pct = lambda p: s[min(len(s) - 1, int(len(s) * p))]
        worst = sorted(longest, reverse=True)[:5]
        print(f"  frames: {len(s)}, median {pct(0.5):.1f} ms, p99 {pct(0.99):.1f}, longest {s[-1]:.1f}; "
              f"{sum(x > 33.3 for x in s) / len(s) * 100:.1f}% over 33.3 ms, {sum(x > 50 for x in s) / len(s) * 100:.1f}% over 50")
        print('  longest frames (ms: prep / GPU wait / copy-back, at s): ' +
              ', '.join(f'{w[0]:.0f}: {w[1]:.0f}/{w[2]:.0f}/{w[3]:.0f} @{w[4]}' for w in worst))
    if card:
        cm = lambda i: statistics.median(c[i] for c in card)
        print(f"  GPU (its own clock): working {cm(1):.1f} ms a frame in {cm(0):.0f} submissions, idle between them "
              f"{cm(2):.1f} ms; longest submission {max(c[3] for c in card):.1f} ms")
    if 'INVALID' in note:
        print(f'  *** {o.label}: window INVALID - preload the exe first (bench.ps1 -AutoPreload) or warm longer ***')
    elif making and max(making) > 0:
        print(f'  pipelines being made in the window: max {max(making)} (under --max-making {o.max_making})')
    if best:
        d = res['ms'] - float(best['ms'])
        print(f"  best so far: {best['label']} ({best['commit']} {best['env']}) {best['ms']} ms: "
              f"{'+' if d >= 0 else ''}{d:.1f} ms ({d / float(best['ms']) * 100:+.1f}%)")
    if o.results:
        new = not os.path.exists(o.results)
        with open(o.results, 'a', newline='') as f:
            w = csv.DictWriter(f, FIELDS)
            if new:
                w.writeheader()
            w.writerow(res)
    return 0


if __name__ == '__main__':
    sys.exit(main())
