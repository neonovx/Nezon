# Nezon progress report

Last updated 2026-11-30. Test PC: Windows 11, RTX 4090 (24 GB), i9-14900KF,
64 GB RAM, Series X profile at 1440p unless noted. Frame times are milliseconds
per frame from the play log; lower is better.

## Where it stands

- Open world on foot: around 50-60 ms a frame (about 17-20 fps) with the play
  preset, after the shader cache is warm.
- Long drives still have short travel freezes (single frames of 250 ms or
  more) while new areas stream in. Most of the current work targets those.
- The mesh shader GPU crash (`da22b2adfd4f76d3`) has stayed fixed since
  25 Nov.
- The PC is CPU-bound, not VRAM-bound. The submit thread's preparation (checking
  title memory for changes, copying results back) costs more than the GPU's
  own work in most scenes.

## Done recently (on `main`)

- **Shader preload** (from Whiplash NVIDIA): a new build or driver translates
  every shader and rebuilds last session's pipelines before the game starts,
  with the status in the window caption (`VICTORY_PRELOAD`,
  `VICTORY_SHADER_STATUS`). Neon liked it in playtests, so it's on in the
  play script.
- **Mesh shader group-shared size**: mesh programs declare their group-shared
  bytes the way the module does, fixing a validation mismatch on 5 mesh programs.
- **Freeze recorder**: `VICTORY_TIMELINE_ON_SLOW=<ms>` saves a timeline of
  any frame slower than the limit, so travel freezes can be broken down.
- **Brighter fill light in shade**: the preset's stand-in ambient goes from
  0.8 to 1.4, with `VICTORY_AMBIENT_SKY=3`.
- **Ports from victory-ayu** (all off by default, being measured): buffer pool
  (`VICTORY_BUFFER_POOL`), card-only UAV buffers (`VICTORY_CARD_ONLY_UAV`),
  refresh memo (`VICTORY_REFRESH_MEMO`), retire batching
  (`VICTORY_RETIRE_BATCH`) and the placed-view shape cache
  (`VICTORY_SHAPE_CACHE`).
- **Per-second upload stats** now split heap texture upload bytes out, to see
  how much streaming costs each second.
- Earlier: mimalloc, texture skip, AOT texture shards, DLSS / Frame Generation
  (branch `dlss-framegen`), the launcher with its save picker, VRAM pool fixes
  (about 2 GB less peak VRAM), Hydra's write tracking. See the README.

## Being worked on now

- **Travel freezes: texture upload cap.** Capping how much texture data is
  uploaded per frame while driving brought freezes from about 40 to about 10 per
  drive in the first runs. It's being confirmed over more runs and isn't
  committed yet.
- **RAM and VRAM health.** No leak over 7-minute drives. VRAM peaks around
  22.5 of 24 GB, with one overflow seen. Next: a 60-minute leak test and an
  Nsight capture of the overflow.
- **foxhound v0.8.2 ports** (branch `fox-ports`, all off by default, under test):
  - `VICTORY_HOST_FLOAT`: NVIDIA-exact float min/max/med3/legacy multiply
    forms (foxhound measured 8-10 ms less GPU time near the VRAM limit).
  - `VICTORY_PLANE_SAME`: single-level textures re-uploaded only when their
    bytes changed, instead of every list.
  - `VICTORY_ROOM_REAL`: no texture room counted while card use is within
    256 MB of the budget.
  - `VICTORY_BURY_ASIDE`: retired objects dropped on a thread of their own.
  - `VICTORY_LEAVE_OUT`: named shader pipelines left out, for example the decal
    heap defrag pass (5-12 ms of GPU) and heat haze.
- **Visual bugs under investigation:** speckles on faces in the cafe scene, and
  road markers drawing black (logging all-zero texture uploads with
  `VICTORY_ZERO_TEXTURES` to find the source).

## Being implemented

- **Pipelines from loose pieces** (branch `pipeline-pieces`,
  `VICTORY_PIPELINE_PIECES=1`, off by default): ported from VIctory-NVIDIA-RT.
  Upstream Nezon refuses these pipeline requests (16,000+ refusals in the first
  second of loading). Next step is measuring whether supporting them fixes
  missing or wrong draws.

## Tried and not adopted

- **Hardware ray walks** (branch `rt-hw-clean`, from a Linux ray-tracing fork,
  `VICTORY_HW_RT=1`): it works, but it isn't faster (about 92 ms against 83 ms
  without rays) and the picture comes out darker. It stays off, and the branch
  is kept for reference.
- **Whiplash NVIDIA as a whole**: slower than Nezon in the same save (median
  102 ms against about 59 ms). Only its shader preload was taken.
- Earlier dead ends (no measurable gain): Hydra's guard lock alone, more
  mapping threads, the write-map experiment, BCPack's fast decoder on a CPU
  without AVX-512.

## Branches

| Branch | State |
|---|---|
| `main` | Play tree: `unified` plus the launcher |
| `unified` | Main development line |
| `dlss-framegen` | DLSS and Frame Generation through Streamline (off by default) |
| `fox-ports` | foxhound ports, under test |
| `pipeline-pieces` | Loose-piece pipelines, being implemented |
| `rt-hw-clean` | Hardware ray walks, not adopted |
| `nezon-launcher` | The launcher's history |
