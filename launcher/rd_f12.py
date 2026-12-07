"""Manual RenderDoc capture: inject victory.exe, no queued/triggered frames; a person presses F12 in the game.
Waits until the game exits or --timeout, printing each capture. Same API use as Nezon-perf\\scripts\\rdcap.py.
    python -I rd_f12.py --exe victory.exe --game game.exe --out DIR [--timeout 900]
"""
import argparse, os, sys, time
RD = r"F:\ProjectModding\tools\renderdoc-py"
sys.path.insert(0, RD)
os.add_dll_directory(RD)
import renderdoc as rd  # noqa: E402

ap = argparse.ArgumentParser()
ap.add_argument("--exe", required=True)
ap.add_argument("--game", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--timeout", type=float, default=900)
a = ap.parse_args()
os.makedirs(a.out, exist_ok=True)
opts = rd.CaptureOptions()
opts.hookIntoChildren = False
opts.captureCallstacks = False
opts.apiValidation = False
res = rd.ExecuteAndInject(a.exe, os.path.dirname(a.game), f'run "{a.game}" --execute', [], os.path.join(a.out, "victory"), opts, False)
if res.ident == 0:
    sys.exit(f"inject failed: {res.result}")
print(f"injected ident={res.ident}", flush=True)
ctl = None
for _ in range(60):
    ctl = rd.CreateTargetControl("", res.ident, "rd_f12", True)
    if ctl:
        break
    time.sleep(1)
if not ctl:
    sys.exit("no target control connection")
print(f"READY pid={ctl.GetPID()} (press F12 in the game to capture)", flush=True)
start = time.time()
n = 0
while time.time() - start < a.timeout:
    if not ctl.Connected():
        print("target disconnected (game exited)", flush=True)
        break
    msg = ctl.ReceiveMessage(None)
    if msg.type == rd.TargetControlMessageType.NewCapture:
        c = msg.newCapture
        n += 1
        print(f"capture={c.path} frame={c.frameNumber} size={c.byteSize / 2**30:.2f} GB t={time.time() - start:.0f}s", flush=True)
    elif msg.type == rd.TargetControlMessageType.Disconnected:
        print("target disconnected", flush=True)
        break
    time.sleep(0.2)
else:
    print("timeout reached", flush=True)
print(f"done captures={n}", flush=True)
