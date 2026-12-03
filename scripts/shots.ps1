# Screenshot run: launches the game on a copy of the saves (default: the
# Gone Fishing save alone, %LOCALAPPDATA%\nezon-fish\data), presses Enter
# through the menus, saves presented frames (VICTORY_CAPTURE, every power of
# two plus -Frames after the first 3D frame), then stops after -Seconds.
#   powershell -File scripts\shots.ps1 -Label base -Env "VICTORY_X=1"
# Needs a diagnostics exe (VICTORY_CAPTURE is diagnostics-only; assert-capture.ps1 stops a release exe before the
# lock). Holds GAME_RUN.lock (scripts\gamelock.ps1); every VICTORY_* / SCARLETT_* switch is cleared before the run
# (only -Preset and -Env apply) and the caller's are put back afterwards; the run's env goes to <out>\env.txt.
param(
    [string]$Label = "shots",
    [string]$Env = "",
    [int]$Seconds = 150,
    [string]$Frames = "200,400,600,900,1200",
    [string]$Data = "$env:LOCALAPPDATA\nezon-fish\data",
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    [string]$Exe = "",
    [string]$VictoryArgs = "",
    # scripts\play-preset.psd1: "play" (default), "coolfox" (the old bench set) or "none".
    [string]$Preset = "play",
    [switch]$NoWait
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $Exe) { $Exe = Join-Path $root "target\diag\victory.exe" }
# A release exe saves no PNGs (VICTORY_CAPTURE is diagnostics-only): stop before taking the lock.
& (Join-Path $PSScriptRoot "assert-capture.ps1") -Exe $Exe; if ($LASTEXITCODE -eq 3) { exit 3 }
# The exe's build time against the HEAD it was built from (a warning only).
. (Join-Path $PSScriptRoot "exe-age.ps1"); Write-ExeAge -Exe $Exe -Fallback $root
. (Join-Path $PSScriptRoot "gamelock.ps1")
$savedEnv = Save-RunEnv
try { Enter-GameLock -Owner "shots.ps1 $Label" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$out = Join-Path $root "shots\$((Get-Date).ToString('yyyyMMdd_HHmmss'))_$Label"
New-Item -ItemType Directory -Force $out | Out-Null
$p = $null
try {
    Set-RunEnv -Data $Data -Cache "$env:LOCALAPPDATA\nezon-capture\cache" -Keys $Keys -Preset $Preset
    $env:VICTORY_CAPTURE = $out; $env:VICTORY_CAPTURE_WORLD = "1"; $env:VICTORY_CAPTURE_WORLD_ALSO = $Frames
    Add-EnvPairs $Env
    Write-RunEnv "$out\env.txt"
    $p = Start-Process -FilePath $Exe -ArgumentList (@("run", $script:GameExe, "--execute") + ($VictoryArgs -split ' ' | Where-Object { $_ })) -WorkingDirectory (Split-Path $script:GameExe) `
        -PassThru -RedirectStandardOutput "$out\log.out" -RedirectStandardError "$out\log.txt"
    if (-not $p.WaitForExit($Seconds * 1000)) { Stop-OwnTree -RootId $p.Id }
    Start-Sleep 2
}
finally {
    if ($p -and -not $p.HasExited) { Stop-OwnTree -RootId $p.Id }
    Exit-GameLock
    Restore-RunEnv $savedEnv
}
Write-Output "$Label -> $out"
$png = @(Get-ChildItem $out -Filter *.png)
if (-not $png) { Write-Warning "no PNGs in $out (exe without VICTORY_CAPTURE, or the world never drew)" }
$png | Select-Object -ExpandProperty Name
