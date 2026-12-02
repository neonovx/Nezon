"""RenderDoc frame capture of Nezon through RenderDoc's python module (target control).

Launches victory.exe injected (ExecuteAndInject), then either queues captures of given frame numbers
(QueueCapture, frames as RenderDoc counts presents) or triggers one capture N seconds after launch, waits
for the .rdc files, and stops the game it started. Run it through scripts\\rdcap.ps1, which holds
GAME_RUN.lock and sets the save copy and preset; the game inherits this process's environment.
Captures of this title are ~8.5 GB each.

    python -I rdcap.py --exe victory.exe --game game.exe --out DIR (--frames 1862,1878 | --after-seconds 110)
"""
import argparse
import os
import subprocess
import sys
import time

RD = r"F:\ProjectModding\tools\renderdoc-py"
sys.path.insert(0, RD)
os.add_dll_directory(RD)
import renderdoc as rd  # noqa: E402


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", required=True)
    ap.add_argument("--game", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--frames", default="", help="comma-separated present numbers")
    ap.add_argument("--after-seconds", type=float, default=-1, help="trigger one capture this long after launch")
    ap.add_argument("--count", type=int, default=1, help="frames per capture")
    ap.add_argument("--timeout", type=float, default=600)
    ap.add_argument("--victory-args", default="")
    a = ap.parse_args()
    frames = [int(f) for f in a.frames.split(",") if f.strip()]
    if not frames and a.after_seconds < 0:
        sys.exit("give --frames or --after-seconds")
    wanted = len(frames) if frames else 1
    os.makedirs(a.out, exist_ok=True)

    opts = rd.CaptureOptions()
    opts.hookIntoChildren = False
    opts.captureCallstacks = False
    opts.apiValidation = False
    cmd = f'run "{a.game}" --execute {a.victory_args}'.strip()
    res = rd.ExecuteAndInject(a.exe, os.path.dirname(a.game), cmd, [], os.path.join(a.out, "victory"), opts, False)
    if res.ident == 0:
        sys.exit(f"inject failed: {res.result}")
    print(f"injected ident={res.ident}", flush=True)
    ctl = None
    for _ in range(60):
        ctl = rd.CreateTargetControl("", res.ident, "rdcap", True)
        if ctl:
            break
        time.sleep(1)
    if not ctl:
        sys.exit("no target control connection")
    pid = ctl.GetPID()
    print(f"connected pid={pid} api={ctl.GetAPI()}", flush=True)
    for f in frames:
        ctl.QueueCapture(f, a.count)
        print(f"queued frame {f}", flush=True)

    start = time.time()
    triggered = False
    got = []
    try:
        while time.time() - start < a.timeout and len(got) < wanted:
            if not ctl.Connected():
                print("target disconnected (game exited)", flush=True)
                break
            if a.after_seconds >= 0 and not triggered and time.time() - start >= a.after_seconds:
                ctl.TriggerCapture(a.count)
                triggered = True
                print(f"triggered capture at {time.time() - start:.0f} s", flush=True)
            msg = ctl.ReceiveMessage(None)
            if msg.type == rd.TargetControlMessageType.NewCapture:
                c = msg.newCapture
                got.append(c.path)
                print(f"capture={c.path} frame={c.frameNumber} size={c.byteSize / 2**30:.2f} GB local={c.local}", flush=True)
            elif msg.type == rd.TargetControlMessageType.Disconnected:
                print("target disconnected (game exited)", flush=True)
                break
            elif msg.type == rd.TargetControlMessageType.Noop:
                time.sleep(0.25)
    finally:
        try:
            ctl.Shutdown()
        except Exception:
            pass
        # The game this script started (and its children): never another thread's.
        if pid:
            subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True)
    if len(got) < wanted:
        print(f"FAILED: {len(got)} of {wanted} captures written", flush=True)
        sys.exit(1)
    print("done", flush=True)


if __name__ == "__main__":
    main()
