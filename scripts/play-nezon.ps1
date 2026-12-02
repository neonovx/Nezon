# Nezon-on-cool_fox launcher: runs the game for normal play (no scripted presses, no capture).
param(
    [Parameter(Mandatory = $true)][string]$Game,
    [string]$Cache = "$env:LOCALAPPDATA\nezon-coolfox\cache",
    [string]$Data = "$env:LOCALAPPDATA\ztrx\data",
    [string]$Exe = "$PSScriptRoot\..\target\release\victory.exe",
    # empty: Series X (sharp, 1440p inside); series-s: Series S
    [string]$Console = "",
    # "coolfox": cool_fox's Play-VIctory.cmd switches (this branch's fast path); "none".
    [string]$Preset = "coolfox",
    # Named ranges per command for Nsight Graphics' GPU Trace (diagnostics build).
    [switch]$GpuMarkers,
    # Skip making the pipelines earlier runs drew with before a new build's or driver's first run.
    [switch]$NoWarm,
    # Preload shaders before the game starts even when the build and driver are the ones last
    # preloaded for (victory preload: translate every shader, then make the pipelines earlier
    # runs drew with; about half a minute when nothing changed). A new build or driver preloads
    # by itself.
    [switch]$Preload
)
if ($GpuMarkers) {
    $env:VICTORY_GPU_MARKERS = "1"
    if (-not $PSBoundParameters.ContainsKey("Exe")) { $Exe = Join-Path $PSScriptRoot "..\target\diag\victory.exe" }
}
if ($Preset -eq "coolfox") {
    $fast = @{ VICTORY_AMBIENT_AIR='1.5'; VICTORY_TEXTURE_NO_WAIT='1'; VICTORY_RELAY='2'; VICTORY_WIDE_BACK='1'
        VICTORY_CARD_REHASH_RUNS='1'; VICTORY_JOIN_COPIES='1'; VICTORY_INDIRECT_WINDOW='1'; VICTORY_RELAY_COPY='1'
        VICTORY_CARD_STEPS='2'; VICTORY_INDIRECT_BATCH='2'; VICTORY_MAP_THREADS='1'; VICTORY_CARD_AWAKE='1'
        VICTORY_SHOW_AFTER='1'; VICTORY_AMBIENT='1.1'; VICTORY_AMBIENT_SKY='3'; VICTORY_AMBIENT_REFLECT_GLASS='1'; VICTORY_AMBIENT_SPECULAR='0.8,0.6,3'; SCARLETT_SKIP_TEX_MAP='1'; SCARLETT_AOT_TEXTURES='3'; VICTORY_THIN='1'; VICTORY_JOIN_PARTS='8'
        VICTORY_UPLOAD_AHEAD='1'; VICTORY_LEVELS_ON_DEMAND='0'; VICTORY_CARD_BUFFERS_MIN_KB='64'; VICTORY_LOG='warn,victory_gpu::host=info'
        VICTORY_PIPELINE_BOOK='1'; VICTORY_TEXTURE_ROOM_PERCENT='95'
        VICTORY_TEXTURE_STAGE_MS='40'; VICTORY_TEXTURE_CATCHUP='0'; VICTORY_PLACED_NORMAL='1'
        VICTORY_TAKE_BLOCKS='1'; VICTORY_WC_NO_BACK='1'; VICTORY_GPU_RO_SKIP='1'; VICTORY_REFRESH_MEMO='2'; VICTORY_MEMO_FINE='1' }
    foreach ($k in $fast.Keys) { if (-not (Test-Path "Env:$k")) { Set-Item "Env:$k" $fast[$k] } }
}
foreach ($v in "VICTORY_KEYS", "VICTORY_CAPTURE", "VICTORY_CAPTURE_FRAMES", "VICTORY_DUMP_TARGETS") {
    Remove-Item "Env:$v" -ErrorAction SilentlyContinue
}
New-Item -ItemType Directory -Force $Cache, $Data | Out-Null
$env:VICTORY_CACHE_DIR = $Cache
$env:VICTORY_DATA_DIR = $Data
if (-not $env:SCARLETT_ASSET_DIR) { $env:SCARLETT_ASSET_DIR = "F:\ProjectModding\tools\GameBuild\out\assets\shards" }; if (-not $env:SCARLETT_AOT_DIR) { $env:SCARLETT_AOT_DIR = "F:\ProjectModding\tools\GameBuild\out\shaders" } # GameBuild moved to tools\ (2026-12-02); the exe's compiled default is the old path
# Shader preload (after Whiplash's "Warm up & Launch"): the first run of a new build or driver,
# or any run with -Preload, first translates every shader into the cache and then makes the
# pipelines earlier runs drew with (victory preload = `shaders` + `warm --used`, the pipelines in
# child processes), so the game does not stop for them while you play. The game's own process
# does it before the title starts (VICTORY_PRELOAD=1), with this run's switches, which the
# translations depend on: in this window when it shows, else (the launcher starts its runs
# without one) in a window of its own. Translations already cached are skipped, so it takes about
# half a minute when the translator did not change. Pipelines need the pipeline book
# (VICTORY_PIPELINE_BOOK=1, in the preset) of at least one earlier run. warm-stamp.txt: the build
# and driver last preloaded for.
$pipes = Join-Path $Cache "pipelines"
if (-not $NoWarm -and (Test-Path $Exe)) {
    $built = Get-Item $Exe
    $driver = (Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Select-Object -ExpandProperty DriverVersion) -join ","
    $stamp = "$($built.Length) $($built.LastWriteTimeUtc.Ticks) $driver"
    $stampFile = Join-Path $pipes "warm-stamp.txt"
    $changed = -not (Test-Path $stampFile) -or (Get-Content $stampFile -Raw).Trim() -ne $stamp
    if ($Preload -or $changed) {
        Write-Host $(if ($changed) { "New build or driver: shaders are preloaded before the game starts." } else { "Shaders are preloaded before the game starts." }) -ForegroundColor Cyan
        $env:VICTORY_PRELOAD = "1"
        # (What is done is kept, and a later -Preload goes on from there.)
        New-Item -ItemType Directory -Force $pipes | Out-Null
        Set-Content $stampFile $stamp -Encoding utf8
    }
}
$extra = @(); if ($Console) { $extra = @("--console", $Console) }
& $Exe run $Game --execute @extra 2>&1 | Out-File "$env:TEMP\ztrx.log" -Encoding utf8
Write-Host "Exited with $LASTEXITCODE; log: $env:TEMP\ztrx.log"
