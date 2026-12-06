# Nezon-on-cool_fox launcher: runs the game for normal play (no scripted presses, no capture).
param(
    [Parameter(Mandatory = $true)][string]$Game,
    [string]$Cache = "$env:LOCALAPPDATA\nezon-coolfox\cache",
    [string]$Data = "$env:LOCALAPPDATA\ztrx\data",
    [string]$Exe = "$PSScriptRoot\..\target\release\victory.exe",
    # empty: Series X (sharp, 1440p inside); series-s: Series S
    [string]$Console = "",
    # "play" (default): the Play preset from scripts\play-preset.psd1 (the one source of truth; "coolfox" is the
    # old name for the same set); "none". A VICTORY_* / SCARLETT_* variable already set in this shell wins.
    [string]$Preset = "play",
    # Log filter (VICTORY_LOG), e.g. "info" or "warn,victory_gpu::host=debug". Empty: the preset's.
    [string]$Log = "",
    # Print the VICTORY_* / SCARLETT_* environment this run would get and stop (no game, no preload).
    [switch]$DumpEnv,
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
if ($Preset -eq "coolfox") { $Preset = "play" }   # old name: play-nezon's "coolfox" always meant the Play set
if ($Preset -ne "none") {
    $fast = Import-PowerShellDataFile (Join-Path $PSScriptRoot "play-preset.psd1")
    $key = @($fast.Keys | Where-Object { $_ -ieq $Preset })
    if (-not $key) { throw "no preset '$Preset' in scripts\play-preset.psd1 (have: $($fast.Keys -join ', '), none)" }
    $fast = $fast[$key[0]]
    foreach ($k in $fast.Keys) { if (-not (Test-Path "Env:$k")) { Set-Item "Env:$k" $fast[$k] } }
}
if ($Log) { $env:VICTORY_LOG = $Log }
foreach ($v in "VICTORY_KEYS", "VICTORY_CAPTURE", "VICTORY_CAPTURE_FRAMES", "VICTORY_DUMP_TARGETS") {
    Remove-Item "Env:$v" -ErrorAction SilentlyContinue
}
New-Item -ItemType Directory -Force $Cache, $Data | Out-Null
$env:VICTORY_CACHE_DIR = $Cache
$env:VICTORY_DATA_DIR = $Data
if (-not $env:SCARLETT_ASSET_DIR) { $env:SCARLETT_ASSET_DIR = "F:\ProjectModding\tools\GameBuild\out\assets\shards" }; if (-not $env:SCARLETT_AOT_DIR) { $env:SCARLETT_AOT_DIR = "F:\ProjectModding\tools\GameBuild\out\shaders" } # GameBuild moved to tools\ (2026-12-02); the exe's compiled default is the old path
if ($DumpEnv) {
    Get-ChildItem Env: | Where-Object { $_.Name -like 'VICTORY_*' -or $_.Name -like 'SCARLETT_*' } | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }
    return
}
# Shader preload (after Whiplash's "Warm up & Launch"): the first run of a new build or driver,
# or any run with -Preload, first translates every shader into the cache and then makes the
# pipelines earlier runs drew with (victory preload = `shaders` + `warm --used`, the pipelines in
# child processes), so the game does not stop for them while you play. The game's own process
# does it before the title starts (VICTORY_PRELOAD=1), with this run's switches, which the
# translations depend on: in this window when it shows, else (the launcher starts its runs
# without one) in a window of its own. Translations already cached are skipped, so it takes about
# half a minute when the translator did not change. Pipelines need the pipeline book
# (VICTORY_PIPELINE_BOOK=1, in the preset) of at least one earlier run. warm-stamp.txt: one line per
# build + driver + switch set preloaded for, so full RT (launcher checkbox: Play preset + BVH_BUILDER,
# PLACED_ORDER, ADAPTIVE), DLSS FG and RT off each get their own first-run preload of a new build,
# not only whichever of them starts first (2026-12-06: a full-RT run on an RT-off-preloaded build
# made ~1,900 pipelines in game, 113 of them slow, mostly CS_RaytracingResolve).
# early-seed.txt (beside this script): title pipelines other Play and full-RT runs drew with
# (their keys only), merged into the cache's early list, so the preload makes ray-tracing
# pipelines (246 CS_RaytracingResolve, never drawn with RT off) before the first full-RT run
# meets them; new keys trigger a preload too. -NoWarm skips both.
$pipes = Join-Path $Cache "pipelines"
if (-not $NoWarm -and (Test-Path $Exe)) {
    New-Item -ItemType Directory -Force $pipes | Out-Null
    $seeded = 0
    $seedFile = Join-Path $PSScriptRoot "early-seed.txt"
    $earlyFile = Join-Path $pipes "early-pipelines.txt"
    if (Test-Path $seedFile) {
        $early = [Collections.Generic.List[string]]::new()
        $have = [Collections.Generic.HashSet[string]]::new()
        if (Test-Path $earlyFile) { foreach ($k in [IO.File]::ReadAllLines($earlyFile)) { if ($k -and $have.Add($k)) { $early.Add($k) } } }
        foreach ($k in [IO.File]::ReadAllLines($seedFile)) { $k = $k.Trim(); if ($k -match '^[0-9a-f]{32}$' -and $have.Add($k)) { $early.Add($k); $seeded++ } }
        if ($seeded) {
            # (as the runs write it: one key a line, no newline at the end; through a temporary file)
            $tmp = "$earlyFile.seed-$PID"
            [IO.File]::WriteAllText($tmp, ($early -join "`n"))
            Move-Item -Force $tmp $earlyFile
        }
    }
    $built = Get-Item $Exe
    $driver = (Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Select-Object -ExpandProperty DriverVersion) -join ","
    $build = "$($built.Length) $($built.LastWriteTimeUtc.Ticks) $driver"
    # The switch set: every VICTORY_* / SCARLETT_* variable this run has but those that only name
    # folders, the log, the per-second report or the preload itself.
    $skip = '^(VICTORY_(LOG|CACHE_DIR|DATA_DIR|PRELOAD.*|PANEL.*|STREAMLINE_DIR|REPORT.*)|SCARLETT_(GAME_DIR|ASSET_DIR))$'
    $set = (Get-ChildItem Env: | Where-Object { ($_.Name -like 'VICTORY_*' -or $_.Name -like 'SCARLETT_*') -and $_.Name -notmatch $skip } |
        Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join "`n"
    $sha = [Security.Cryptography.SHA256]::Create()
    $setHash = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($set))[0..7] | ForEach-Object { $_.ToString("x2") })
    $stamp = "$build switches=$setHash"
    $stampFile = Join-Path $pipes "warm-stamp.txt"
    # (lines of other builds or drivers go; a line of the old form, without switches=, never matches)
    $lines = @(if (Test-Path $stampFile) { Get-Content $stampFile | Where-Object { $_.StartsWith("$build switches=") } })
    $newBuild = $lines.Count -eq 0
    $newSet = $lines -notcontains $stamp
    if ($Preload -or $newSet -or $seeded) {
        $why = if ($newBuild) { "New build or driver" } elseif ($newSet) { "First run with these switches on this build (ray tracing, DLSS or a test)" } elseif ($seeded) { "$seeded more pipelines known from earlier runs" } else { "" }
        Write-Host $(if ($why) { "${why}: shaders are preloaded before the game starts." } else { "Shaders are preloaded before the game starts." }) -ForegroundColor Cyan
        $env:VICTORY_PRELOAD = "1"
        # (What is done is kept, and a later -Preload goes on from there.)
        Set-Content $stampFile (@($lines | Where-Object { $_ -ne $stamp }) + $stamp) -Encoding utf8
    }
}
$extra = @(); if ($Console) { $extra = @("--console", $Console) }
& $Exe run $Game --execute @extra 2>&1 | Out-File "$env:TEMP\ztrx.log" -Encoding utf8
Write-Host "Exited with $LASTEXITCODE; log: $env:TEMP\ztrx.log"
