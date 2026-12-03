# One-command benchmark: launches the game, measures a short window after the
# heavy scene starts, stops the game, and prints the frame split against the
# best result so far (bench\results.csv).
#
#   powershell -File scripts\bench.ps1 -Label baseline -Exe F:\ProjectModding\Nezon-perf\target\release\victory.exe
#   powershell -File scripts\bench.ps1 -Label relay0 -Env "VICTORY_RELAY=0"
#   full RT: -Warm 140 -Window 20 -Env "VICTORY_BVH_BUILDER=1;VICTORY_PLACED_ORDER=1"; RT off: -Warm 32 -Window 20
#
# The window starts -Warm seconds after the heavy scene's first frame and lasts
# -Window seconds, one sample a second (VICTORY_REPORT_SECONDS=1). Runs on a
# COPY of the saves and holds F:\ProjectModding\GAME_RUN.lock (scripts\gamelock.ps1).
# Every VICTORY_* / SCARLETT_* switch is cleared before the run (only -Preset and -Env apply) and the caller's
# are put back afterwards; the run's env is written next to the log (<stamp>.env.txt).
# A window in which the log still shows pipelines being made (> -MaxMaking) is marked INVALID in the summary
# and in results.csv (note column): a new exe needs a preload first (-AutoPreload does it when the exe changed).
param(
    [string]$Label = "run",
    # Extra environment, "NAME=value;NAME=value" (applied after the preset; NAME= clears one).
    [string]$Env = "",
    [int]$Warm = 10,
    [int]$Window = 20,
    # Enter presses (seconds after start): dense, so the scene starts ~15 s sooner than the old timers.
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    # victory.exe to run (default: this checkout's diagnostics build).
    [string]$Exe = "",
    [int]$TimeoutSeconds = 300,
    # Extra victory arguments, e.g. "--console series-s".
    [string]$VictoryArgs = "",
    [switch]$NoWait,
    # Switch preset applied before -Env (scripts\play-preset.psd1): "play" (the Play build, default),
    # "coolfox" (the old bench set: 13 Play switches missing, LEVELS_ON_DEMAND=1) or "none".
    [string]$Preset = "play",
    # Saves to run on (a copy is used as is); default the 70% open-world save copy (%LOCALAPPDATA%\nezon-capture).
    [string]$Data = "",
    # Preload shaders first when this exe (or the driver) was not preloaded into the bench cache yet.
    [switch]$AutoPreload,
    # Most pipelines "being made" a window sample may show before the window is INVALID.
    [int]$MaxMaking = 50
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $Exe) { $Exe = Join-Path $root "target\diag\victory.exe" }
if (-not (Test-Path $Exe)) { Write-Error "no exe at $Exe"; exit 2 }
# The exe's build time against the HEAD it was built from (a warning only).
. (Join-Path $PSScriptRoot "exe-age.ps1"); Write-ExeAge -Exe $Exe -Fallback $root
. (Join-Path $PSScriptRoot "gamelock.ps1")
$benchDir = Join-Path $root "bench"
New-Item -ItemType Directory -Force $benchDir | Out-Null
$savedEnv = Save-RunEnv

try { Enter-GameLock -Owner "bench.ps1 $Label" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$stamp = (Get-Date).ToString("yyyyMMdd_HHmmss") + "_$Label"
$log = Join-Path $benchDir "$stamp.log"
$start = Get-Date
$p = $null
try {
    $saves = Get-SaveCopy
    Set-RunEnv -Data $(if ($Data) { $Data } else { $saves.Data }) -Cache $saves.Cache -Keys $Keys -Preset $Preset
    $env:VICTORY_REPORT_SECONDS = "1"
    # The card's own timestamps around each submission (two tiny lists each):
    # its working time per frame, in the summary. -Env VICTORY_CARD_SPANS=0 leaves them out.
    $env:VICTORY_CARD_SPANS = "1"
    Add-EnvPairs $Env
    if ($AutoPreload) {
        if (Invoke-PreloadIfNew -Exe $Exe -Cache $saves.Cache -Log "$log.preload") { $start = Get-Date }
    }
    Write-RunEnv "$(Join-Path $benchDir $stamp).env.txt"

    $p = Start-Process -FilePath $Exe -ArgumentList (@("run", $script:GameExe, "--execute") + ($VictoryArgs -split ' ' | Where-Object { $_ })) -WorkingDirectory (Split-Path $script:GameExe) `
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
}
finally {
    if ($p -and -not $p.HasExited) { Stop-OwnTree -RootId $p.Id; Start-Sleep 2 }
    Exit-GameLock
    Restore-RunEnv $savedEnv
}

$commit = (git -C $root rev-parse --short HEAD) 2>$null
python -I (Join-Path $PSScriptRoot "bench_summary.py") $log --label $Label "--env=$Preset;$Env $VictoryArgs" "--commit=$commit" `
    --warm $Warm --window $Window --results (Join-Path $benchDir "results.csv") --seconds ([int]((Get-Date) - $start).TotalSeconds) `
    --max-making $MaxMaking
