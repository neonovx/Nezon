# One-command benchmark: launches the game, measures a short window after the
# heavy scene starts, stops the game, and prints the frame split against the
# best result so far (bench\results.csv).
#
#   powershell -File scripts\bench.ps1 -Label baseline
#   powershell -File scripts\bench.ps1 -Label relay0 -Env "VICTORY_RELAY=0"
#
# The window starts -Warm seconds after the heavy scene's first frame and lasts
# -Window seconds, one sample a second (VICTORY_REPORT_SECONDS=1). Runs on a
# COPY of the saves and holds F:\ProjectModding\GAME_RUN.lock.
param(
    [string]$Label = "run",
    # Extra environment, "NAME=value;NAME=value".
    [string]$Env = "",
    [int]$Warm = 10,
    [int]$Window = 20,
    # Enter presses (seconds after start): dense, so the scene starts ~15 s sooner than the old timers.
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    # victory.exe to run (default: this worktree's diagnostics build).
    [string]$Exe = "",
    [int]$TimeoutSeconds = 300,
    # Extra victory arguments, e.g. "--console series-s".
    [string]$VictoryArgs = "",
    [switch]$NoWait,
    # Switch preset applied before -Env: "coolfox" (cool_fox's Play-VIctory.cmd
    # settings, the default on this branch) or "none".
    [string]$Preset = "coolfox",
    # Saves to run on (a copy is used as is); default the opening's.
    [string]$Data = ""
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $Exe) { $Exe = Join-Path $root "target\diag\victory.exe" }
$game = "F:\xboxgame1234\game_scarlett_master.exe"
$lock = "F:\ProjectModding\GAME_RUN.lock"
$benchDir = Join-Path $root "bench"
New-Item -ItemType Directory -Force $benchDir | Out-Null

# Taken atomically (CreateNew fails while another script holds it): two scripts that both saw
# the lock free used to start two games at once.
while ($true) {
    try {
        $f = [IO.File]::Open($lock, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
        $b = [Text.Encoding]::UTF8.GetBytes("Frame capture and replay tool (bench.ps1 $Label, $(Get-Date -Format s)) pid=$PID")
        $f.Write($b, 0, $b.Length); $f.Close(); break
    } catch {
        # A lock whose holder wrote pid=N and is gone (its window was closed) is stale.
        $held = Get-Content $lock -Raw -ErrorAction SilentlyContinue
        if ($held -match 'pid=(\d+)' -and -not (Get-Process -Id $Matches[1] -ErrorAction SilentlyContinue)) {
            Remove-Item $lock -ErrorAction SilentlyContinue; continue
        }
        if ($NoWait) { Write-Error "GPU busy: $held"; exit 2 }
        Write-Output "waiting for GAME_RUN.lock: $held"; Start-Sleep 15
    }
}
$stamp = (Get-Date).ToString("yyyyMMdd_HHmmss") + "_$Label"
$log = Join-Path $benchDir "$stamp.log"
$start = Get-Date
try {
    $base = "$env:LOCALAPPDATA\nezon-capture"
    if (-not (Test-Path "$base\data")) { Copy-Item "$env:LOCALAPPDATA\ztrx\data" "$base\data" -Recurse }
    New-Item -ItemType Directory -Force "$base\cache" | Out-Null
    foreach ($v in "VICTORY_CAPTURE", "VICTORY_CAPTURE_FRAMES", "VICTORY_DUMP_TARGETS", "VICTORY_NGFX_HEAVY_MS") { Remove-Item "Env:$v" -ErrorAction SilentlyContinue }
    $env:VICTORY_SHADER_LOOP_LIMIT = "128"; $env:VICTORY_PIPELINE_WAIT_MS = "2000"
    $env:VICTORY_REPORT_SECONDS = "1"
    # The card's own timestamps around each submission (two tiny lists each):
    # its working time per frame, in the summary. -Env VICTORY_CARD_SPANS=0 leaves them out.
    $env:VICTORY_CARD_SPANS = "1"
    $env:VICTORY_KEYS = $Keys
    $env:VICTORY_CACHE_DIR = "$base\cache"; $env:VICTORY_DATA_DIR = $(if ($Data) { $Data } else { "$base\data" })
    if (-not $env:SCARLETT_ASSET_DIR) { $env:SCARLETT_ASSET_DIR = "F:\ProjectModding\tools\GameBuild\out\assets\shards" }; if (-not $env:SCARLETT_AOT_DIR) { $env:SCARLETT_AOT_DIR = "F:\ProjectModding\tools\GameBuild\out\shaders" } # GameBuild moved to tools\ (2026-12-02); the exe's compiled default is the old path
    if ($Preset -eq "coolfox") {
        $fast = @{ VICTORY_AMBIENT_AIR='1.5'; VICTORY_TEXTURE_NO_WAIT='1'; VICTORY_RELAY='2'; VICTORY_WIDE_BACK='1'
            VICTORY_CARD_REHASH_RUNS='1'; VICTORY_JOIN_COPIES='1'; VICTORY_INDIRECT_WINDOW='1'; VICTORY_RELAY_COPY='1'
            VICTORY_CARD_STEPS='2'; VICTORY_INDIRECT_BATCH='2'; VICTORY_MAP_THREADS='1'; VICTORY_CARD_AWAKE='1'
            VICTORY_SHOW_AFTER='1'; VICTORY_AMBIENT='1.1'; VICTORY_AMBIENT_SKY='3'; VICTORY_AMBIENT_REFLECT_GLASS='1'; VICTORY_AMBIENT_SPECULAR='0.8,0.6,3'; VICTORY_THIN='1'; VICTORY_JOIN_PARTS='8'
            VICTORY_UPLOAD_AHEAD='1'; VICTORY_LEVELS_ON_DEMAND='1'; VICTORY_CARD_BUFFERS_MIN_KB='64' }
        foreach ($k in $fast.Keys) { Set-Item "Env:$k" $fast[$k] }
    }
    foreach ($kv in ($Env -split ';')) { if ($kv -match '^\s*([^=]+)=(.*)$') { Set-Item "Env:$($Matches[1].Trim())" $Matches[2] } }

    $p = Start-Process -FilePath $Exe -ArgumentList (@("run", $game, "--execute") + ($VictoryArgs -split ' ' | Where-Object { $_ })) -WorkingDirectory (Split-Path $game) `
        -PassThru -RedirectStandardOutput "$log.out" -RedirectStandardError $log
    $heavyAt = $null
    while (-not $p.HasExited) {
        Start-Sleep -Milliseconds 500
        $elapsed = ((Get-Date) - $start).TotalSeconds
        if ($elapsed -gt $TimeoutSeconds) { Write-Output "timed out after $TimeoutSeconds s"; break }
        if (-not $heavyAt) {
            if (Select-String -Path $log -Pattern "heavy scene started" -Quiet) { $heavyAt = Get-Date }
        } elseif (((Get-Date) - $heavyAt).TotalSeconds -ge $Warm + $Window + 1) { break }
    }
    if (-not $p.HasExited) { $p | Stop-Process -Force -Confirm:$false }
    Get-Process victory -ErrorAction SilentlyContinue | Where-Object { $_.Id -eq $p.Id } | Stop-Process -Force -Confirm:$false
    Start-Sleep 2
}
finally { if ((Get-Content $lock -Raw -ErrorAction SilentlyContinue) -match "pid=$PID\b") { Remove-Item $lock -ErrorAction SilentlyContinue } }

$commit = (git -C $root rev-parse --short HEAD) 2>$null
python -I (Join-Path $PSScriptRoot "bench_summary.py") $log --label $Label "--env=$Env $VictoryArgs" --commit "$commit" `
    --warm $Warm --window $Window --results (Join-Path $benchDir "results.csv") --seconds ([int]((Get-Date) - $start).TotalSeconds)
