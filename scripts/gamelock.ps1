# Shared helpers for the diagnostic runners (capture, replay, trace, rdcap, nsys-trace). Dot-source it:
#   . (Join-Path $PSScriptRoot "gamelock.ps1")
# GAME_RUN.lock rules (F:\ProjectModding\CLAUDE.md, Test Budget): taken atomically (CreateNew), names
# pid=<PID>, waits in 15 s polls, a lock whose pid is gone is cleared, and it is released only when it
# still names this pid.

$script:GameLock = "F:\ProjectModding\GAME_RUN.lock"
$script:GameExe = "F:\xboxgame1234\game_scarlett_master.exe"

function Enter-GameLock {
    param([Parameter(Mandatory)][string]$Owner, [switch]$NoWait)
    while ($true) {
        try {
            $f = [IO.File]::Open($script:GameLock, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
            $b = [Text.Encoding]::UTF8.GetBytes("$Owner $(Get-Date -Format s) pid=$PID")
            $f.Write($b, 0, $b.Length); $f.Close(); return
        } catch {
            $held = Get-Content $script:GameLock -Raw -ErrorAction SilentlyContinue
            if ($held -match 'pid=(\d+)' -and -not (Get-Process -Id $Matches[1] -ErrorAction SilentlyContinue)) {
                Remove-Item $script:GameLock -ErrorAction SilentlyContinue; continue
            }
            if ($NoWait) { throw "GPU busy: $held" }
            Write-Output "waiting for GAME_RUN.lock: $held"; Start-Sleep 15
        }
    }
}

function Exit-GameLock {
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

# The Play preset, read from play-nezon.ps1's $fast table without running that script.
function Get-PlayPreset {
    $file = Join-Path $PSScriptRoot "play-nezon.ps1"
    $ast = [Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$null)
    $assign = $ast.Find({ param($n) $n -is [Management.Automation.Language.AssignmentStatementAst] -and
        $n.Left.Extent.Text -eq '$fast' }, $true)
    if (-not $assign) { throw "no `$fast table in $file" }
    return $assign.Right.Expression.SafeGetValue()
}

# Clears per-run switches, then sets the save copy, cache, asset dirs, preset and -Env pairs.
function Set-RunEnv {
    param([string]$Data, [string]$Cache, [string]$Keys = "", [string]$Preset = "play", [string]$Env = "")
    Get-ChildItem Env: | Where-Object { $_.Name -like 'VICTORY_*' } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
    foreach ($v in 'SCARLETT_SKIP_TEX_MAP', 'SCARLETT_AOT_TEXTURES') { Remove-Item "Env:$v" -ErrorAction SilentlyContinue }
    $env:VICTORY_SHADER_LOOP_LIMIT = "128"; $env:VICTORY_PIPELINE_WAIT_MS = "2000"
    if ($Keys) { $env:VICTORY_KEYS = $Keys }
    $env:VICTORY_CACHE_DIR = $Cache; $env:VICTORY_DATA_DIR = $Data
    if (-not $env:SCARLETT_ASSET_DIR) { $env:SCARLETT_ASSET_DIR = "F:\ProjectModding\tools\GameBuild\out\assets\shards" }
    if (-not $env:SCARLETT_AOT_DIR) { $env:SCARLETT_AOT_DIR = "F:\ProjectModding\tools\GameBuild\out\shaders" }
    if ($Preset -eq "play") { $t = Get-PlayPreset; foreach ($k in $t.Keys) { Set-Item "Env:$k" ([string]$t[$k]) } }
    foreach ($kv in ($Env -split ';')) { if ($kv -match '^\s*([^=]+)=(.*)$') { Set-Item "Env:$($Matches[1].Trim())" $Matches[2] } }
}

# A copy of the 70% open-world saves (never the ones Neon plays with), shared with bench.ps1.
function Get-SaveCopy {
    $base = "$env:LOCALAPPDATA\nezon-capture"
    if (-not (Test-Path "$base\data")) { Copy-Item "$env:LOCALAPPDATA\ztrx\data" "$base\data" -Recurse }
    New-Item -ItemType Directory -Force "$base\cache" | Out-Null
    return @{ Data = "$base\data"; Cache = "$base\cache" }
}

# The newest Nsight capture: captures\nsight first, then the pre-2026-12-02 ones in archive\Nezon-capture\captures.
function Find-NgfxCapture {
    foreach ($dir in "F:\ProjectModding\captures\nsight", "F:\ProjectModding\archive\Nezon-capture\captures") {
        $c = Get-ChildItem $dir -Filter *.ngfx-capture -Recurse -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if ($c) { return $c.FullName }
    }
    throw "no .ngfx-capture in captures\nsight or archive\Nezon-capture\captures: run scripts\capture.ps1 first"
}
