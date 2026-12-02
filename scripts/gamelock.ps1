# Shared helpers for every game-running script (bench, shots, ab, capture, replay, trace, rdcap, pixcap,
# nsys-trace, vtune and custom runners). Dot-source it:
#   . (Join-Path $PSScriptRoot "gamelock.ps1")
# GAME_RUN.lock rules (F:\ProjectModding\CLAUDE.md, Test Budget): taken atomically (CreateNew), names
# pid=<PID>, waits in 15 s polls, a lock whose pid is gone is cleared, and it is released only when it
# still names this pid. The Play preset comes from scripts\play-preset.psd1 (data only, never executed).

$script:GameLock = "F:\ProjectModding\GAME_RUN.lock"
$script:GameExe = "F:\xboxgame1234\game_scarlett_master.exe"
$script:GameDir = "F:\xboxgame1234"
$script:PresetFile = Join-Path $PSScriptRoot "play-preset.psd1"
$script:AssetDirDefault = "F:\ProjectModding\tools\GameBuild\out\assets\shards"
$script:AotDirDefault = "F:\ProjectModding\tools\GameBuild\out\shaders"

# Takes GAME_RUN.lock for this process. -NoWait throws "GPU busy: <holder>" instead of waiting.
# Re-entrant within one process: when the lock already names this pid (ab.ps1 holds it for a slice and runs
# bench.ps1 in-process), it only counts a level, and the matching Exit-GameLock leaves the lock in place.
if ($null -eq $global:NezonGameLockDepth) { $global:NezonGameLockDepth = 0; $global:NezonGameLockHeld = $false }
function Enter-GameLock {
    param([Parameter(Mandatory)][string]$Owner, [switch]$NoWait)
    if ((Get-Content $script:GameLock -Raw -ErrorAction SilentlyContinue) -match "pid=$PID\b") {
        # Ours: an outer Enter-GameLock of this process holds it (count a level), or a run of this shell that
        # was stopped left it behind (take it over).
        if ($global:NezonGameLockHeld) { $global:NezonGameLockDepth++ } else { $global:NezonGameLockHeld = $true; $global:NezonGameLockDepth = 0 }
        return
    }
    $global:NezonGameLockDepth = 0; $global:NezonGameLockHeld = $false
    while ($true) {
        try {
            $f = [IO.File]::Open($script:GameLock, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
            $b = [Text.Encoding]::UTF8.GetBytes("$Owner $(Get-Date -Format s) pid=$PID")
            $f.Write($b, 0, $b.Length); $f.Close(); $global:NezonGameLockHeld = $true; return
        } catch {
            $held = Get-Content $script:GameLock -Raw -ErrorAction SilentlyContinue
            if ($held -match 'pid=(\d+)' -and -not (Get-Process -Id $Matches[1] -ErrorAction SilentlyContinue)) {
                Remove-Item $script:GameLock -ErrorAction SilentlyContinue; continue
            }
            if ($NoWait) { throw "GPU busy: $held" }
            Write-Host "waiting for GAME_RUN.lock: $held"; Start-Sleep 15
        }
    }
}

# Releases GAME_RUN.lock only if it still names this process (and this is the outermost Enter-GameLock).
function Exit-GameLock {
    if ($global:NezonGameLockDepth -gt 0) { $global:NezonGameLockDepth--; return }
    $global:NezonGameLockHeld = $false
    if ((Get-Content $script:GameLock -Raw -ErrorAction SilentlyContinue) -match "pid=$PID\b") {
        Remove-Item $script:GameLock -ErrorAction SilentlyContinue
    }
}

# Stops a process this script started and everything under it (never another thread's game).
function Stop-OwnTree {
    param([Parameter(Mandatory)][int]$RootId)
    $all = Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId -ErrorAction SilentlyContinue
    $ids = [Collections.Generic.List[int]]::new(); $ids.Add($RootId)
    for ($i = 0; $i -lt $ids.Count; $i++) {
        foreach ($p in $all) { if ($p.ParentProcessId -eq $ids[$i] -and -not $ids.Contains([int]$p.ProcessId)) { $ids.Add([int]$p.ProcessId) } }
    }
    [array]::Reverse($ids)
    foreach ($id in $ids) { Stop-Process -Id $id -Force -Confirm:$false -ErrorAction SilentlyContinue }
}

# victory.exe processes started after $Since that no other runner owns (ngfx-capture and RenderDoc
# start the game through a launcher, so the game is not always this script's child).
function Stop-OwnVictory {
    param([Parameter(Mandatory)][datetime]$Since)
    Get-Process victory -ErrorAction SilentlyContinue | Where-Object { $_.StartTime -ge $Since } |
        Stop-Process -Force -Confirm:$false -ErrorAction SilentlyContinue
}

# A named preset from play-preset.psd1: "play" (the Play build), "coolfox" (the old bench set) or "none" (empty).
function Get-Preset {
    param([string]$Name = "play")
    if ($Name -eq "none" -or -not $Name) { return @{} }
    $all = Import-PowerShellDataFile $script:PresetFile
    $key = @($all.Keys | Where-Object { $_ -ieq $Name })
    if (-not $key) { throw "no preset '$Name' in $script:PresetFile (have: $($all.Keys -join ', '), none)" }
    return $all[$key[0]]
}

# The Play preset (kept for runners written against the first gamelock.ps1).
function Get-PlayPreset { Get-Preset "play" }

# The caller's VICTORY_* / SCARLETT_* variables, to put back with Restore-RunEnv in a finally block.
function Save-RunEnv {
    $saved = @{}
    Get-ChildItem Env: | Where-Object { $_.Name -like 'VICTORY_*' -or $_.Name -like 'SCARLETT_*' } |
        ForEach-Object { $saved[$_.Name] = $_.Value }
    return $saved
}

# Removes every VICTORY_* / SCARLETT_* variable this process has, then puts back $Saved (Save-RunEnv), so no
# switch of one run leaks into the next run of the same process.
function Restore-RunEnv {
    param([hashtable]$Saved = @{})
    Get-ChildItem Env: | Where-Object { $_.Name -like 'VICTORY_*' -or $_.Name -like 'SCARLETT_*' } |
        ForEach-Object { Remove-Item "Env:$($_.Name)" -ErrorAction SilentlyContinue }
    foreach ($k in $Saved.Keys) { Set-Item "Env:$k" $Saved[$k] }
}

# Clears every VICTORY_* / SCARLETT_* switch (keeping SCARLETT_ASSET_DIR / SCARLETT_AOT_DIR when set, else the
# GameBuild defaults), then sets the save copy, cache, preset and -Env pairs ("NAME=value;NAME=value").
function Set-RunEnv {
    param([string]$Data, [string]$Cache, [string]$Keys = "", [string]$Preset = "play", [string]$Env = "")
    $asset = $env:SCARLETT_ASSET_DIR; $aot = $env:SCARLETT_AOT_DIR
    Restore-RunEnv @{}
    $env:SCARLETT_ASSET_DIR = $(if ($asset) { $asset } else { $script:AssetDirDefault })
    $env:SCARLETT_AOT_DIR = $(if ($aot) { $aot } else { $script:AotDirDefault })
    $env:VICTORY_SHADER_LOOP_LIMIT = "128"; $env:VICTORY_PIPELINE_WAIT_MS = "2000"
    if ($Keys) { $env:VICTORY_KEYS = $Keys }
    if ($Cache) { $env:VICTORY_CACHE_DIR = $Cache }
    if ($Data) { $env:VICTORY_DATA_DIR = $Data }
    $t = Get-Preset $Preset
    foreach ($k in $t.Keys) { Set-Item "Env:$k" ([string]$t[$k]) }
    Add-EnvPairs $Env
}

# Sets "NAME=value;NAME=value" pairs (an empty value clears that variable).
function Add-EnvPairs {
    param([string]$Env = "")
    foreach ($kv in ($Env -split ';')) {
        if ($kv -match '^\s*([^=]+)=(.*)$') {
            $n = $Matches[1].Trim(); $v = $Matches[2]
            if ($v -eq '') { Remove-Item "Env:$n" -ErrorAction SilentlyContinue } else { Set-Item "Env:$n" $v }
        }
    }
}

# Writes this process's VICTORY_* / SCARLETT_* variables, sorted NAME=value, to $Path (the run's env record).
function Write-RunEnv {
    param([Parameter(Mandatory)][string]$Path)
    Get-ChildItem Env: | Where-Object { $_.Name -like 'VICTORY_*' -or $_.Name -like 'SCARLETT_*' } | Sort-Object Name |
        ForEach-Object { "$($_.Name)=$($_.Value)" } | Set-Content $Path -Encoding utf8
}

# A copy of the 70% open-world saves (never the ones Neon plays with), shared with bench.ps1.
function Get-SaveCopy {
    $base = "$env:LOCALAPPDATA\nezon-capture"
    if (-not (Test-Path "$base\data")) { Copy-Item "$env:LOCALAPPDATA\ztrx\data" "$base\data" -Recurse }
    New-Item -ItemType Directory -Force "$base\cache" | Out-Null
    return @{ Data = "$base\data"; Cache = "$base\cache" }
}

# Build + driver stamp of an exe (what play-nezon.ps1's warm-stamp.txt holds).
function Get-ExeStamp {
    param([Parameter(Mandatory)][string]$Exe)
    $built = Get-Item $Exe
    $driver = (Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Select-Object -ExpandProperty DriverVersion) -join ","
    return "$($built.Length) $($built.LastWriteTimeUtc.Ticks) $driver"
}

# `victory preload` (translate every shader, then make the pipelines earlier runs drew with) when $Exe or the
# driver changed since the last preload into $Cache (stamp: <cache>\pipelines\bench-preload-stamp.txt), or with
# -Force. Uses the current environment (call after Set-RunEnv). Call while holding GAME_RUN.lock; a preload
# does not count toward the 10-minute test budget. Returns $true when it preloaded.
function Invoke-PreloadIfNew {
    param([Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Cache, [string]$Log = "", [switch]$Force)
    $dir = Join-Path $Cache "pipelines"; New-Item -ItemType Directory -Force $dir | Out-Null
    $stampFile = Join-Path $dir "bench-preload-stamp.txt"
    $stamp = "$(Get-ExeStamp $Exe) $([IO.Path]::GetFullPath($Exe))"
    if (-not $Force -and (Test-Path $stampFile) -and (Get-Content $stampFile -Raw).Trim() -eq $stamp) { return $false }
    if (-not $Log) { $Log = Join-Path $env:TEMP "victory-preload.log" }
    Write-Host "new exe or driver: preloading shaders first ($Exe) -> $Log" -ForegroundColor Cyan
    $t0 = Get-Date
    & $Exe preload $script:GameDir *> $Log
    $code = $LASTEXITCODE
    Write-Host ("preload exit {0} after {1:N1} min" -f $code, ((Get-Date) - $t0).TotalMinutes)
    if ($code -eq 0) { Set-Content $stampFile $stamp -Encoding utf8 }
    return $true
}

# The newest Nsight capture: captures\nsight first, then the pre-2026-12-02 ones in archive\Nezon-capture\captures.
function Find-NgfxCapture {
    foreach ($dir in "F:\ProjectModding\captures\nsight", "F:\ProjectModding\archive\Nezon-capture\captures") {
        $c = Get-ChildItem $dir -Filter *.ngfx-capture -Recurse -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if ($c) { return $c.FullName }
    }
    throw "no .ngfx-capture in captures\nsight or archive\Nezon-capture\captures: run scripts\capture.ps1 first"
}
