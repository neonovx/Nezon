# Nezon launcher

Double-click `Launch.cmd`. It opens a small window over `scripts\play-nezon.ps1`
(PowerShell WinForms, nothing to install).

- **PLAY** runs the main build, `target\release\victory.exe` (unified, mimalloc),
  with play-nezon.ps1's Play preset (scripts\play-preset.psd1).
- **Ray tracing (full RT)** makes PLAY run full RT: the Play preset plus `VICTORY_BVH_BUILDER=1`,
  `VICTORY_PLACED_ORDER=1` and `VICTORY_ADAPTIVE=1` (BASELINE.md "Opt-in"). The list is `raytracing.env`
  in `tests.json` (the launcher falls back to those three without it). Unticked = the RT-off Play build.
  Tests keep their own env. The choice is remembered in `%LOCALAPPDATA%\nezon-launcher\settings.json`.
  The run's name, lock text and auto log name get "+ full RT".
- **Tests** lists the runs other Claude threads want tried, from `tests.json`.
  Each shows its exe, variables, arguments and what to look for.
  **Copy as PowerShell** gives the same run as commands to paste.
- **Save** picks the save. "Your own save" plays `%LOCALAPPDATA%\ztrx\data` as it is (the default).
  Every other choice is copied to `%LOCALAPPDATA%\nezon-launcher\saves\<name>` and the copy is played,
  so neither Neon's save nor a thread's pristine copy is ever written; the launcher refuses to write
  anywhere else. The list holds `tests.json`'s `saves`, every `%LOCALAPPDATA%\nezon-*\pristine`, and the
  zips in `F:\ProjectModding\savefiles` (a zip of save slots alone is added to a copy of Neon's save).
  **Browse...** adds any folder (copied too). **Fresh copy each run** off keeps a copy's progress between
  runs. A test whose `args` has `-Data` keeps its own save. `launcher.ps1 -SaveTest` makes every copy and
  checks that all sources are unchanged.
- **Save log** copies `%TEMP%\ztrx.log` to `launcher\logs\ztrx-<date>-<run>.log`.
- Before a launch it warns if `F:\ProjectModding\GAME_RUN.lock` is held (bench.ps1 and
  capture.ps1 hold it) or `victory.exe` is already running. While a game started from
  here runs, `run-game.ps1` holds that lock, so benches wait for Neon to finish.
- The run starts without the launcher's own `VICTORY_*` variables. A test's `env` wins
  over the preset, because play-nezon.ps1 only fills in variables that are not set.

## RenderDoc capture tests

A test with `"renderdoc": true` starts through `rd-game.ps1` instead of `run-game.ps1`. It runs the exe under
RenderDoc (`rd_f12.py`, same injection as `scripts\rdcap.py`) with no frame/time trigger and no automatic key
presses, so Neon loads the save in the game's menu and presses F12. Uses the Save choice, the test's env, and then
the Play preset. Holds GAME_RUN.lock. Writes `F:\ProjectModding\captures\rdcap\<stamp>_f12` (5-8 GB per capture,
env.txt, game log rd_f12.log). The game freezes 10-60 s per F12 while the capture writes. Quitting before it moves
again leaves a corrupt .rdc.

## Adding a test (for Claude threads)

Append an object to `tests` in `tests.json`, keeping it valid JSON:

```json
{
  "name": "Short name for the drop-down",
  "exe": "target\\diag\\victory.exe",
  "env": { "VICTORY_SOMETHING": "1", "VICTORY_LOG": "info" },
  "args": ["-Preset", "none"],
  "look_for": "What Neon should check, and what to report back.",
  "from": "Thread name",
  "added": "2026-11-29"
}
```

Relative `exe` paths are from the Nezon-perf folder. `args` are extra play-nezon.ps1
parameters (`-Preset none`, `-Cache <dir>`, `-Data <dir>` for a test copy of the saves,
`-Console series-s`). Remove the entry once its result is in. Check it with
`powershell -File launcher\launcher.ps1 -SelfTest`; that prints every launch and starts nothing.

## DLSS Frame Generation

The checkbox is disabled on purpose. The Nezon build has no DLSS or Streamline code. The
only trace is a comment in `crates\victory-gpu\src\pipeline\samplers.rs` carried over from
the NVIDIA fork.

A full integration exists in `F:\ProjectModding\VIctory-NVIDIA-main` (`crates\victory-gpu\src\streamline.rs`,
about 2,200 lines, plus hooks in host, draw, list and the FidelityFX module in victory-hle; see its
`docs\dlss.md`). It uses the title's FidelityFX dispatch for depth, motion vectors and jitter, forces
the FidelityFX renderer on Series X, and runs frame generation on the present through Streamline's proxies.
It is not built on this PC, and the Streamline SDK is not at
`C:\dev\sdk\streamline-sdk-v2.14.16\bin\x64`.

The checkbox turns on by itself once `framegen.exe` in `tests.json` points at an exe that exists
and `framegen.streamline_dir` holds `sl.interposer.dll`. It then sets `VICTORY_DLSS=1`,
`VICTORY_FRAMEGEN=1`, `VICTORY_THIN=1`, `VICTORY_NATIVE_1440P=1` and `VICTORY_STREAMLINE_DIR`.
