# ZTRX on RTX 4090: handoff notes (2026-11-24)

## Setup
- ZTRX repo: F:\ProjectModding\ztrx-main (Victory fork). Victory copy: F:\ProjectModding\VIctory-main.
- Game exe: F:\xboxgame1234\game_scarlett_master.exe
- Diagnostics build: `cargo build --profile diag -p victory --features diagnostics` -> target\diag\victory.exe
- Run (PowerShell; play.ps1 needs -Exe on PS 5.1):
  $env:VICTORY_SHADER_LOOP_LIMIT="128"; $env:VICTORY_D3D12_DRED="1"; $env:VICTORY_PIPELINE_WAIT_MS="2000"
  powershell -ExecutionPolicy Bypass -File scripts\play.ps1 -Game "F:\xboxgame1234\game_scarlett_master.exe" -Exe "F:\ProjectModding\ztrx-main\target\diag\victory.exe"
- Log: %TEMP%\ztrx.log. Aftermath dumps: C:\Users\PC\Documents\NVIDIA Corporation\CrashDump (monitor must be running).
- Nsight shader binaries folder: F:\ProjectModding\VIctory-main\nsight_shaders (ztrx_*.dxil, made with ZTRX translator,
  host_max_wave=32, view_heap_limit=999999, loop limit 128 -> hashes match).
- Shader dumps (console containers): F:\ProjectModding\VIctory-main\shader_dumps (2074 files).

## Applied to ZTRX
- crates/victory-shader/src/emit/{lower.rs,shader.rs}: LDS accesses bounds-checked; out-of-range go to a spare
  dword past the end (backups *.bak_lds). Fixed "Out-Of-Range Address Error" in 8x8 mip downsamplers
  5b2ce592c3a5dd09 / e798cc38df9dabc0. Translation of all 2074 dumps unchanged (2070 ok).
- Ruled out: loop limit, VICTORY_GROUP_SYNC (barriers).

## Current crash (~68 s, first world frames)
- Aftermath: Shader Instruction Error, mesh da22b2adfd4f76d3 (+ pixel f87e29908986f4d8), indirect mesh draw
  writing the 6 G-buffer targets. Fault PC lands on ALU (imprecise). Full IL: VIctory-main\ztrx_mesh_il.txt.
- Same shader family crashed Victory (mesh a56a584996afb040).
- Lead: u13 = 0x10000093 makes the shader take the bindless path: typed bufferLoad (props {10,1033}) from
  ResourceDescriptorHeap[u13 & 1023] = slot 147 (IL lines 60-75). If that host slot is not a TYPED buffer view
  (unmade -> Tex2D null_view, refused -> raw null_buffer_view, structured -> raw) the typed load faults on NVIDIA.
- Planned fix (not done): host fills SLOT_STRIDES entries with bit 31 set for typed buffer views; slot_stride()
  masks bit 31 off; typed heap-picked bufferLoad (lower.rs ~10030) guarded with begin_guarded on bit 31,
  result 0 when not typed. Verify slot 147's actual view first if possible.

## Victory (untested) patches
- Raw-buffer unification (lower.rs structured->raw, descriptor/host.rs raw_srv/raw_uav with 16-byte check),
  plus earlier typed nulls/heap redirect, loop limit 128, low-4GB hold, etc. Backups *.bak*.
