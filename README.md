# Nezon

Nezon is a personal fork of [VIctory](https://github.com/Marvisak/VIctory), a
compatibility layer that runs an Xbox Series title natively on Windows from a
dump of the game that you made yourself. It is not an emulator of the whole
console: the title's x64 code runs directly on the PC, while VIctory supplies
the system libraries it calls and translates its GPU work (console shader
programs, command lists, memory layout) to Direct3D 12.

Nezon collects work from several community forks of VIctory into one tree,
adds its own fixes, and is tuned for long play sessions on a desktop PC
(tested on an RTX 4090 and an RX 7900 XTX, Windows 11, 64 GB of RAM).

**This repository contains no game files, code or assets.** You need your own
legally obtained copy of the game. The project is not affiliated with or
endorsed by the game's developer, its publisher, or Microsoft. See
[Assets and legal](#assets-and-legal).

## Download

The latest portable build is on the [Releases](https://github.com/neonovx/Nezon/releases) page:
**[Nezon v1.1](https://github.com/neonovx/Nezon/releases/tag/v1.1)** (`nezon_release v1.1.rar`, about 207 MB).
Unpack it anywhere and double-click `Launch Nezon.cmd`. The first time, it asks for the folder with
your own dump. It holds the Play build (7a8d05c9 with the `unified` 2b2577b9 scripts), the
launcher with hardware detection and a Game settings window, and the NVIDIA Streamline / DLSS
runtime files. `SETUP.txt` inside it explains the rest. No game files are included; the
release does carry a pipeline-cache seed and saves made on the test PC.

The release's launcher is the public version: no tests panel, and ray tracing, DLSS / Frame
Generation and "Fresh copy each run" all start off. Save log and Open saved logs keep a copy of
the game log for bug reports.

On an RTX 4090 with an i9-14900KF, the open world runs at about 30 fps with ray tracing off and
about 19 fps with full ray tracing.

## Requirements

- Windows 10 or 11, x64, a CPU with AVX2.
- A Direct3D 12 GPU with shader model 6.6 and mesh shaders, and a recent driver.
  12 GB of VRAM or more; the open world is happiest with 16 GB or more.
- 32 GB of RAM at least, **64 GB recommended** (the title commits 40 GB or more).
- Rust (the toolchain is pinned in `rust-toolchain.toml`, so `rustup` fetches it),
  the MSVC C++ build tools and a Windows SDK.
- Your own complete dump of the title.
- Optional, for DLSS / Frame Generation: an NVIDIA RTX GPU and the
  [Streamline SDK](https://github.com/NVIDIA-RTX/Streamline) (v2.14.16 tested).
  Its binaries are NVIDIA's and are **not** part of this repository.

## Build

```powershell
git clone <this repository>
cd Nezon
# BCPack format tables (not tracked here): the first build fetches them from upstream VIctory
# and checks their hash (crates\victory-formats\build.rs runs Initialize-FormatTables.ps1).
# To fetch them ahead of time or offline from a VIctory checkout:
#   powershell -ExecutionPolicy Bypass -File .\Initialize-FormatTables.ps1 [-FromCheckout <path>]
# The play build: release, mimalloc allocator
cargo build --release --locked -p victory --features mimalloc
```

Other profiles:

| Build | Command | Output |
|---|---|---|
| Play (default) | `cargo build --release --locked -p victory --features mimalloc` | `target\release\victory.exe` |
| Diagnostics (frame stats, GPU markers, allocator counts) | `cargo build --locked --profile diag -p victory --features diagnostics` | `target\diag\victory.exe` |
| DLSS / Frame Generation | included in the play build, off unless `VICTORY_DLSS=1` / `VICTORY_FRAMEGEN=1` | `target\release\victory.exe` |

`mimalloc` and `diagnostics` don't go together (diagnostics counts blocks with
its own allocator).

## Run

Point VIctory at your dump, either with an environment variable or with a
`victory.toml` copied from `victory.example.toml` (it's git-ignored, and every
path must be outside the repository):

```powershell
$env:VICTORY_GAME_DIR = 'D:\Games\MyDump'
```

### The launcher

Double-click `launcher\Launch.cmd`. It's a small WinForms window (nothing to
install) over `scripts\play-nezon.ps1`:

- **PLAY** runs `target\release\victory.exe` with the tuned preset (below).
- **Ray tracing (full RT)** adds the full ray-tracing switches (`VICTORY_BVH_BUILDER`,
  `VICTORY_PLACED_ORDER`, `VICTORY_ADAPTIVE`) to the preset. The repo launcher remembers the
  choice; the release launcher starts with it off.
- **Save** is the save picker. "Your own save" plays your normal save folder as
  it is. Any other choice (a save from `tests.json`, a folder you browse to, a
  zip of save slots) is copied first and the copy is played, so the original is
  never written. "Fresh copy each run" decides whether a copy keeps its
  progress between runs.
- **Tests** lists queued experiment runs from `launcher\tests.json` (exe,
  variables, arguments, and what to look for). **Copy as PowerShell** gives the
  same run as commands.
- **Save log** keeps the run's log under `launcher\logs\` (git-ignored).
- **DLSS Frame Generation** (off unless ticked) runs the play build with DLSS Frame Generation
  when `tests.json`'s `framegen` entry points at a Streamline folder holding
  `sl.interposer.dll` (the release ships one in `streamline\`).
- A lock file stops a launch while a benchmark or capture script is using the
  GPU, and the other way round.

See [launcher/README.md](launcher/README.md) for details.

### From PowerShell

```powershell
powershell -ExecutionPolicy Bypass -File scripts\play-nezon.ps1 -Game 'D:\Games\MyDump\<title exe>'
```

| Parameter | Meaning |
|---|---|
| `-Preset play` (default; `coolfox` is the old name) / `none` | The tuned switch set below, or plain defaults |
| `-Console series-s` | Series S profile (default is Series X, 1440p inside) |
| `-Cache <dir>` / `-Data <dir>` | Shader/pipeline cache and save folders |
| `-NoWarm` | Skip the shader preload after a new build or driver |
| `-Preload` | Preload shaders even when the build and driver haven't changed |
| `-GpuMarkers` | Named ranges for Nsight Graphics (uses the diagnostics build) |

On the first run of a new build, driver or switch set (RT off, full RT and Frame Generation each
count as their own set), or with `-Preload`, the game first
preloads shaders in its own process (`VICTORY_PRELOAD=1`): it translates every
shader into the cache, then makes the pipelines earlier sessions drew with, so
the driver's cache already holds them and the game stutters less.
`scripts\early-seed.txt` adds about 5,400 pipelines known from RT-off and full-RT runs, so
ray-traced launches don't build pipelines in game. New entries in it trigger one more preload. The window
caption shows shader status while this runs (`VICTORY_SHADER_STATUS`).

The log goes to `%TEMP%\ztrx.log`. Run `scripts\watch-nezon.ps1` in a second window for live
frame stats (fps, ms a frame, GPU wait and the running median) while the game plays. In game,
F3 opens the stats panel.

## Switches

Behaviour is controlled by environment variables. Almost every experiment is
**off by default**, so an unset variable means "as upstream". The play script
only fills in variables you haven't already set, so anything you set wins.

### The play preset (`-Preset play`)

The full list lives in `scripts\play-preset.psd1` (the one source of truth for
play-nezon.ps1, bench.ps1 and shots.ps1). The main entries:

| Variable | Value | What it does |
|---|---|---|
| `VICTORY_THIN` | 1 | Thin command-list translation (also required by Frame Generation) |
| `VICTORY_TEXTURE_NO_WAIT` | 1 | Textures don't stall a frame while they are made |
| `VICTORY_UPLOAD_AHEAD`, `VICTORY_LEVELS_ON_DEMAND` | 1 | Stream texture levels ahead and on demand |
| `VICTORY_TEXTURE_ROOM_PERCENT` | 95 | Textures may use 95% of the card's memory budget |
| `VICTORY_TEXTURE_STAGE_MS`, `VICTORY_TEXTURE_CATCHUP` | 40, 0 | Texture uploads capped at 40 ms a pass with no catch-up (halves travel freezes) |
| `VICTORY_PIPELINE_BOOK` | 1 | Remember the pipelines each run used, for `victory warm --used` |
| `VICTORY_RELAY`, `VICTORY_RELAY_COPY` | 2, 1 | Fetch GPU results back over a copy queue of their own |
| `VICTORY_JOIN_COPIES`, `VICTORY_JOIN_PARTS` | 1, 8 | Batch the title's small copies |
| `VICTORY_INDIRECT_WINDOW`, `VICTORY_INDIRECT_BATCH` | 1, 2 | Batched indirect draws and dispatches |
| `VICTORY_CARD_STEPS`, `VICTORY_CARD_REHASH_RUNS`, `VICTORY_CARD_AWAKE` | 2, 1, 1 | More of each submission done on the GPU |
| `VICTORY_AMBIENT*` | see script | Stand-in ambient and reflections where ray tracing isn't built |
| `SCARLETT_SKIP_TEX_MAP` | 1 | Texture pages are mapped on first touch, not up front |
| `SCARLETT_AOT_TEXTURES` | 3 | Use ahead-of-time texture shards (see below) when they match |
| `VICTORY_HEAP_TWIN` | 1 | 174 MB graphics heap in private memory with a card-side copy, no helper thread |
| `VICTORY_DEFER_FILTER` | 1 | "Nothing deferred" answered without the lock (about half the refresh copies while driving) |
| `VICTORY_SLOT_WAIT` | 1 | A shortage of descriptor slots waits for one GPU batch, not all (less combat stutter) |
| `VICTORY_MESH_ONE_DIM` | 1 | Terrain tessellation's (n,0,0) mesh records run as (n,1,1) (fixes black sand) |
| `VICTORY_GLASS_FIX` | hold | Glass layer resolve held to the ambient light with RT off (fixes smeared glass) |
| `VICTORY_LOADING_WINDOW` | 1 | Loading window while shaders preload |
| `VICTORY_GPU_RO_SKIP`, `VICTORY_REFRESH_MEMO`, `VICTORY_MEMO_FINE` | 1, 2, 1 | Fewer title-memory refreshes |
| `VICTORY_PLACED_NORMAL`, `VICTORY_PLACED_COPIED`, `VICTORY_UPLOAD_GUARD` | 1 | Placed views without padding, over host-written textures |
| `VICTORY_TAKE_BLOCKS`, `VICTORY_WC_NO_BACK` | 1 | Write-watch block handling from the mandy fork |
| `VICTORY_LOG` | warn,victory_gpu::host=info | Quiet log plus one frame line every 5 s (read by `scripts\watch-nezon.ps1`) |

### Notable fixes and features

- **mimalloc** (`--features mimalloc`): global allocator in place of the
  Windows heap. The open world's submit thread spent about 16% of its time in
  the heap and `VirtualAlloc`.
- **Texture skip** (`SCARLETT_SKIP_TEX_MAP=1`): physical pages the title maps
  for textures are left unmapped on the host until something touches them. The
  runtime's own reads of deferred memory go through a safe view, and faults are
  counted and logged.
- **AOT texture shards** (`SCARLETT_AOT_TEXTURES`: `1` observe, `2` verify,
  `3` use): textures detiled offline from your own dump by the separate GameBuild
  toolkit are read from shard files instead of being detiled from title memory.
  A texture is only taken from a shard when its smallest level matches exactly;
  on any doubt it's detiled as before. Inputs: `SCARLETT_ASSET_DIR` (shards) and
  `SCARLETT_GAME_DIR` (your dump). Without shards, leave it unset or `0`.
  `SCARLETT_AOT_SHADERS` / `SCARLETT_AOT_DIR` do the same for pre-translated
  shaders.
- **DLSS and DLSS Frame Generation** (on `unified`, off by default; needs the
  Streamline SDK, which is not included): through NVIDIA
  Streamline, using the title's FidelityFX inputs (depth, motion vectors,
  jitter). `VICTORY_DLSS=1`, `VICTORY_FRAMEGEN=1` (needs `VICTORY_THIN=1`),
  `VICTORY_DLSS_MODE`, `VICTORY_NATIVE_1440P=1`, and `VICTORY_STREAMLINE_DIR`
  pointing at your Streamline `bin\x64`. `victory upscaler-check` reports what
  your GPU and driver support. Off: nothing changes.
- **Save picker** in the launcher, which only ever plays copies of saves other
  than your own.
- **Mesh shader crash fix**: bounded LDS accesses, a typed heap-slot guard, and
  a zeroed constant buffer in place of null ones (fixed a GPU crash in an
  indirect mesh draw).
- **VRAM**: reserved textures are no longer cut from pooled blocks, and a pool
  gate refuses speculative texture blocks near the budget
  (`VICTORY_POOL_GATE`, on). Peak VRAM dropped by about 2 GB in testing.
- **Write tracking** from VIctory-Hydra (`VICTORY_PORT_GUARD`,
  `VICTORY_PORT_JOURNAL`, on by default; `=0` turns them off).
- **NVIDIA sampler fix**: pipelines with static samplers are built rather than
  loaded from the pipeline library, and samplers are created in a fixed order
  (`VICTORY_SAMPLER_ORDER`), fixing unfiltered colour grading on NVIDIA drivers.
- **Paired Wave64**: wave64 console compute programs run two console lanes per
  host lane on 32-lane GPUs, with `VICTORY_LOOPS_WAVE` for dark water tiles.
- **Frame-time warnings**: a frame of 250 ms or more is logged with its
  preparation / GPU wait / copy-back split and the pipelines compiled in it.

Many more switches exist for measurement and experiments; `git log` explains
each one, with measurements, in the commit that added it. `docs/` holds the
architecture notes, the bug journal and findings.

## Repository layout

| Path | Contents |
|---|---|
| `apps/victory` | The `victory` executable (run, warm, translate, upscaler-check, ...) |
| `crates/victory-gpu` | Command lists, resources, textures, pipelines, D3D12 host |
| `crates/victory-shader` | Console shader to DXIL translator |
| `crates/victory-hle` | System libraries the title imports |
| `crates/victory-formats` | File and texture formats (BCPack, tiling, ...) |
| `launcher/` | The GUI launcher and test queue |
| `scripts/` | Play, benchmark, capture and summary scripts |
| `docs/` | Architecture, asset policy, findings, bug journal; the upstream cool_fox README |

## Branches

- `main`: the play tree (Nezon's `unified` line plus the launcher).
- `unified`: the same line without the launcher merge.
- `dlss-framegen`: the DLSS and Frame Generation work, now merged into `unified` (off by default).
- `rt-preload`: shader preload per switch set and the early seed, now merged into `unified`.
- `nezon-launcher`: the launcher's own history.
- `fox-ports`: switches ported from foxhound v0.8.2 (all off; under test).
- `pipeline-pieces`: pipelines built from loose pieces, from VIctory-NVIDIA-RT (off; under test).
- `nv2-ports`: VMEM_ALIGN4 and DirectStorage staging fixes from VIctory-NVIDIA (off; under test).
- `flam-ports`: constants heap read in place and ray-tracing arena fixes from VIctory-Flamingo-Drive (off; under test).
- `ro-skip`: shader writes leave out GPU-read-only title memory (`VICTORY_GPU_RO_SKIP`), now merged into `unified` and on in the play preset.
- `vchg-ports`: descriptor lease and root-view cache from the victory-changes build (off; under test).
- `bside-ports`: full-RT fixes from Broadside-RT: demand-page limit, ambient for RT, BVH size answers (off; under test).
- `rt-hw-clean`: hardware ray walks and memory serving from a Linux ray-tracing fork (off; tested and not adopted).

See [PROGRESS.md](PROGRESS.md) for what's done, what's being worked on, and what's next.

## Assets and legal

- Nothing from the game is stored here: no executables, assets, shader dumps,
  extracted tables, saves, captures or screenshots. `.gitignore` and the
  `cargo xtask policy` check in the pre-commit hook enforce this; see
  [docs/asset-policy.md](docs/asset-policy.md).
- The one exception upstream VIctory makes is the BCPack format's constant
  tables (`crates/victory-formats/src/bcpack-tables.bin`). This repository
  doesn't track it; `Initialize-FormatTables.ps1` (run by the build when the file is missing)
  fetches it from upstream VIctory and checks its hash. The licence below does not cover it.
- Logs, caches, shader caches, saves and pipeline books live outside the
  repository (`%LOCALAPPDATA%`, `%TEMP%`) and must stay there.
- NVIDIA DLSS / Streamline binaries are not in the source tree. Get them from NVIDIA
  under NVIDIA's licence. The portable release ships NVIDIA's runtime DLLs with their
  licence files.
- Use this only with a copy of the game you own.

## Credits

Nezon stands on the work of everyone below. Thank you.

- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak: the original
  compatibility layer this all descends from.
- **victory-world-runtime** by Cleverdee, and **DexNom Runtime** (dexnom):
  the runtime line Nezon started from (via the ZTRX snapshot), including the
  Series S picture path and AMD submission fixes.
- **[cool_fox](https://github.com/codec-d/cool_fox)** by codec-d: the tree
  Nezon was rebased on (VIctory-7900XTX plus RTX residency work).
- **[VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)** by
  avatarmanz: texture pool, safe copies, relay fetch on a copy queue, heap
  buffer pass, fast cores and process priority.
- **fxceless**: the fork whose core/priority work VIctory-7900XTX built on.
- **foxhound** (readmet3xt-lab): host float forms, plane re-upload skip, real VRAM room, bury-aside and leave-out switches (branch `fox-ports`); and **VIctory-NVIDIA** (trustno1-coder): the
  DLSS / Frame Generation integration through Streamline, the NVIDIA static
  sampler fix and wave fixes for 32-lane GPUs.
- **VIctory-Hydra** (ToLIManl): VRAM pool gate and memory fixes, write
  tracking guards and journal.
- **VIctory-Belobug AMD fork** (Belobug): probe colour filter, Series S
  resolution and frame-rate patches.
- **victory-ayu**: buffer pool, card-only UAV buffers, refresh memo, retire batching and the placed-view shape cache (all off by default).
- **Whiplash (NVIDIA)**: the shader preload and the caption's shader status.
- **VIctory-NVIDIA-RT**: pipelines from loose pieces (branch `pipeline-pieces`).
- A **Linux hardware ray-tracing fork**: hardware ray walks and memory serving (branch `rt-hw-clean`).
- **VIctory-Flamingo-Drive**: constants heap in place (`VICTORY_PORT_CONSTANTS`), early arena and partial lanes for the structure builder (branch `flam-ports`).
- **victory-changes** (an AMD RX 9070 build): GPU read-only skip, descriptor lease, root-view cache (branches `ro-skip`, `vchg-ports`).
- **Broadside-RT**: fault-page limit, RT ambient and BVH size answers (branch `bside-ports`).
- **coastingVI**: pool block retiring, DirectStorage worker settings, NaN
  guard and the reflected-glass role (all off by default).
- **CodeWalker** (gta6 branch): the RPF9 and texture database formats the
  GameBuild toolkit reads, which the AOT texture shards depend on.

If your work is in here and you're missing from this list, please open an issue.

## Licence

GPL-3.0-or-later, as upstream. See [LICENSE](LICENSE).
