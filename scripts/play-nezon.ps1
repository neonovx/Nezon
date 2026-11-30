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
    [switch]$NoWarm
)
if ($GpuMarkers) {
    $env:VICTORY_GPU_MARKERS = "1"
    if (-not $PSBoundParameters.ContainsKey("Exe")) { $Exe = Join-Path $PSScriptRoot "..\target\diag\victory.exe" }
}
if ($Preset -eq "coolfox") {
    $fast = @{ VICTORY_AMBIENT_AIR='1.5'; VICTORY_TEXTURE_NO_WAIT='1'; VICTORY_RELAY='2'; VICTORY_WIDE_BACK='1'
        VICTORY_CARD_REHASH_RUNS='1'; VICTORY_JOIN_COPIES='1'; VICTORY_INDIRECT_WINDOW='1'; VICTORY_RELAY_COPY='1'
        VICTORY_CARD_STEPS='2'; VICTORY_INDIRECT_BATCH='2'; VICTORY_MAP_THREADS='1'; VICTORY_CARD_AWAKE='1'
        VICTORY_SHOW_AFTER='1'; VICTORY_AMBIENT='1.4'; VICTORY_AMBIENT_SKY='3'; VICTORY_AMBIENT_REFLECT_GLASS='1'; VICTORY_AMBIENT_SPECULAR='0.8,0.6,3'; SCARLETT_SKIP_TEX_MAP='1'; SCARLETT_AOT_TEXTURES='3'; VICTORY_THIN='1'; VICTORY_JOIN_PARTS='8'
        VICTORY_UPLOAD_AHEAD='1'; VICTORY_LEVELS_ON_DEMAND='1'; VICTORY_CARD_BUFFERS_MIN_KB='64'; VICTORY_LOG='warn'
        VICTORY_PIPELINE_BOOK='1'; VICTORY_TEXTURE_ROOM_PERCENT='95' }
    foreach ($k in $fast.Keys) { if (-not (Test-Path "Env:$k")) { Set-Item "Env:$k" $fast[$k] } }
}
foreach ($v in "VICTORY_KEYS", "VICTORY_CAPTURE", "VICTORY_CAPTURE_FRAMES", "VICTORY_DUMP_TARGETS") {
    Remove-Item "Env:$v" -ErrorAction SilentlyContinue
}
New-Item -ItemType Directory -Force $Cache, $Data | Out-Null
$env:VICTORY_CACHE_DIR = $Cache
$env:VICTORY_DATA_DIR = $Data
# Pipeline baker: the first run of a new build or driver makes the pipelines earlier runs drew
# with first (victory warm --used, in child processes at idle priority), so the driver's own
# cache has them before the game asks. Needs the pipeline book (VICTORY_PIPELINE_BOOK=1, in the
# preset) from at least one earlier run. warm-stamp.txt: the build and driver last warmed for.
$pipes = Join-Path $Cache "pipelines"
if (-not $NoWarm -and (Test-Path (Join-Path $pipes "known-pipelines.bin")) -and (Test-Path $Exe)) {
    $built = Get-Item $Exe
    $driver = (Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Select-Object -ExpandProperty DriverVersion) -join ","
    $stamp = "$($built.Length) $($built.LastWriteTimeUtc.Ticks) $driver"
    $stampFile = Join-Path $pipes "warm-stamp.txt"
    if (-not (Test-Path $stampFile) -or (Get-Content $stampFile -Raw).Trim() -ne $stamp) {
        Write-Host "New build or driver: making the pipelines earlier runs drew with first (victory warm --used)..."
        $began = Get-Date
        & $Exe warm --used 2>&1 | Out-File "$env:TEMP\nezon-warm.log" -Encoding utf8
        if ($LASTEXITCODE -eq 0) { Set-Content $stampFile $stamp -Encoding utf8 }
        Write-Host ("Pipelines made in {0:N0} s (log: $env:TEMP\nezon-warm.log)" -f ((Get-Date) - $began).TotalSeconds)
    }
}
$extra = @(); if ($Console) { $extra = @("--console", $Console) }
& $Exe run $Game --execute @extra 2>&1 | Out-File "$env:TEMP\ztrx.log" -Encoding utf8
Write-Host "Exited with $LASTEXITCODE; log: $env:TEMP\ztrx.log"
