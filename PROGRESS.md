# Nezon progress report

Last updated 2026-12-01. Test PC: Windows 11, RTX 4090 (24 GB), i9-14900KF,
64 GB RAM, Series X profile at 1440p unless noted. Frame times are milliseconds
per frame from the play log; lower is better.

## Where it stands

- Open world on foot: around 50-60 ms a frame (about 17-20 fps) with the play
  preset, after the shader cache is warm.
- Travel freezes while driving are about half of what they were, thanks to the
  texture upload cap (see below). They aren't gone.
- The mesh shader GPU crash (`da22b2adfd4f76d3`) has stayed fixed since
  25 Nov.
- The PC is CPU-bound, not VRAM-bound. The submit thread's preparation costs
  more than the GPU's own work in most scenes. The biggest CPU costs right now
  are refreshes (checking title memory for changes, about 21 ms a frame) and
  readbacks (copying GPU results back, about 13 ms a frame).

## Done recently (on `main`)

- **Texture upload cap, now the Play default**: texture uploads stop at 40 ms a
  pass, with no catch-up afterwards (`VICTORY_TEXTURE_STAGE_MS=40`,
  `VICTORY_TEXTURE_CATCHUP=0`). Over 2-minute drives, freezes went from 28-40
  to 12-20, and the average freeze from 90-120 ms to 65-70 ms.
- **Run lock taken atomically**: the bench and screenshot scripts take
  `GAME_RUN.lock` in one step, so two runs can't start on the GPU together.
- **Fill light in shade 1.4 → 1.1**: characters looked too light in shade at 1.4.
- **Shader preload** (from Whiplash NVIDIA): a new build or driver translates
  every shader and rebuilds last session's pipelines before the game starts,
  with the status in the window caption (`VICTORY_PRELOAD`,
  `VICTORY_SHADER_STATUS`).
- **Mesh shader group-shared size**: fixes a validation mismatch on 5 mesh
  programs.
- **Freeze recorder**: `VICTORY_TIMELINE_ON_SLOW=<ms>` saves a timeline of
  any frame slower than the limit.
- **Ports from victory-ayu** (all off by default): buffer pool, card-only UAV
  buffers, refresh memo, retire batching, placed-view shape cache.
- Earlier: mimalloc, texture skip, AOT texture shards, DLSS / Frame Generation
  (branch `dlss-framegen`), the launcher with its save picker, VRAM pool fixes
  (about 2 GB less peak VRAM), Hydra's write tracking. See the README.

## Being worked on now

- **Texture heap packing.** An Nsight capture shows the texture heaps hold
  about 15 GB reserved but only about 4 GB in use, with about 7 GB of empty
  space. Packing textures tighter is next, to stop the VRAM overflows (VRAM
  peaks around 22.5 of 24 GB).
- **RAM growth.** Committed memory grows about 12-17 GB an hour over long
  sessions. The cause is being tracked down.
- **Ray-tracing frame swings.** With ray tracing on, frame times swing because
  of a wait in the middle of the frame for a tiny upload fill. A fix is in
  progress.
- **Next CPU targets:** refreshes (about 21 ms a frame) and readbacks (about
  13 ms a frame).
- **Ports under test** (all off by default):
  - Branch `nv2-ports`, from VIctory-NVIDIA: `VICTORY_VMEM_ALIGN4` (dword
    memory accesses drop the two low address bits), `VICTORY_DSTORAGE_STAGING_NEXT`
    and `VICTORY_DSTORAGE_POLL_WAIT_US` (DirectStorage staging fixes).
  - Branch `flam-ports`, from VIctory-Flamingo-Drive: `VICTORY_PORT_CONSTANTS`
    (the title's 174 MB constants buffer read in place, a lead for the cafe
    face speckle and for prep time), `VICTORY_ARENA_EARLY` and
    `VICTORY_PARTIAL_LANES` (fixes for empty ray-tracing structures on NVIDIA).
  - Branch `fox-ports`, from foxhound: `VICTORY_PLANE_SAME`,
    `VICTORY_ROOM_REAL` and `VICTORY_BURY_ASIDE` are still being measured.
- **Visual bugs:** speckles on faces in the cafe scene, and road markers
  drawing black.

## Being implemented

- **Pipelines from loose pieces** (branch `pipeline-pieces`,
  `VICTORY_PIPELINE_PIECES=1`, off by default): ported from VIctory-NVIDIA-RT.
  Nezon refuses these pipeline requests today (16,000+ refusals in the first
  second of loading). Work continues; the newest changes aren't committed yet.

## Tried and not adopted

- **Every ray-tracing idea from the Linux hardware ray-tracing fork** (branch
  `rt-hw-clean`). GPU time per frame: 36.8 ms with Nezon's own rays, 38.4 ms with
  unbounded rays off, 49.2 ms with hardware ray walks, which also came out
  darker.
- **foxhound's host float forms** (`VICTORY_HOST_FLOAT`) and the **decal
  leave-out** (`VICTORY_LEAVE_OUT`): no gain worth the change.
- **RTX Memory Shim**: nothing to port. Nezon already pools texture memory,
  and its eviction rate would make things worse.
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
| `nv2-ports` | VIctory-NVIDIA ports, under test |
| `flam-ports` | VIctory-Flamingo-Drive ports, under test |
| `fox-ports` | foxhound ports, partly rejected, rest under test |
| `pipeline-pieces` | Loose-piece pipelines, being implemented |
| `rt-hw-clean` | Hardware ray walks, not adopted |
| `nezon-launcher` | The launcher's history |
