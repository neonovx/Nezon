# PIX GPU capture of Nezon through pixtool (PIX 2611.19), on the 70% save copy with the Play preset,
# holding GAME_RUN.lock (scripts\gamelock.ps1); saves the .wpix, its event list CSV and screenshot to
# F:\ProjectModding\captures\pix-captures\<stamp>_<label>. Read them with the pix MCP (pix_get_event_list).
# pixtool's take-capture fires as soon as the launched app presents, with no delay option, so this
# captures an EARLY frame (title start / loading screen): use capture.ps1 (Nsight, -AfterHeavyMs) or
# rdcap.ps1 (-AfterSeconds) for in-world frames. Timing captures need an admin session.
param(
    [string]$Label = "pix",
    [int]$Frames = 1,
    [string]$Exe = "F:\ProjectModding\targets\target-diagtools\diag\victory.exe",
    [string]$Env = "",
    [string]$Preset = "play",
    [int]$TimeoutSeconds = 300,
    [switch]$NoWait
)
. (Join-Path $PSScriptRoot "gamelock.ps1")
$savedEnv = Save-RunEnv
$px = "C:\Program Files\Microsoft PIX\2611.19\pixtool.exe"
if (-not (Test-Path $px)) { Write-Output "PIX not installed: $px"; exit 4 }
if (-not (Test-Path $Exe)) { Write-Error "no exe: $Exe"; exit 2 }
try { Enter-GameLock -Owner "PIX capture (pixcap.ps1 $Label)" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$started = Get-Date
$code = 1
try {
    $saves = Get-SaveCopy
    $out = Join-Path "F:\ProjectModding\captures\pix-captures" ((Get-Date).ToString("yyyyMMdd_HHmmss") + "_$Label")
    New-Item -ItemType Directory -Force $out | Out-Null
    Set-RunEnv -Data $saves.Data -Cache $saves.Cache -Preset $Preset -Env $Env
    $wpix = Join-Path $out "capture.wpix"
    $pxArgs = @("--log-file=$out\pixtool.log", "launch", "`"$Exe`"", "--command-line=`"run $($script:GameExe) --execute`"",
        "--working-directory=`"$(Split-Path $script:GameExe)`"", "take-capture", "--frames=$Frames", "save-capture", "`"$wpix`"")
    $p = Start-Process $px -ArgumentList $pxArgs -NoNewWindow -PassThru -RedirectStandardOutput "$out\pixtool.out" -RedirectStandardError "$out\pixtool.err"
    if (-not $p.WaitForExit($TimeoutSeconds * 1000)) { Write-Output "timed out; stopping"; Stop-OwnTree -RootId $p.Id }
    Start-Sleep 2
    Stop-OwnVictory -Since $started
    if (Test-Path $wpix) {
        & $px open-capture "`"$wpix`"" save-event-list "`"$out\events.csv`"" save-screenshot "`"$out\screenshot.png`"" *> "$out\export.log"
        Write-Output ("wpix={0} size={1:N0} MB" -f $wpix, ((Get-Item $wpix).Length / 1MB))
        if (Test-Path "$out\events.csv") { Write-Output ("events={0} rows={1}" -f "$out\events.csv", ((Get-Content "$out\events.csv").Count - 1)) }
        $code = 0
    } else { Write-Output "FAILED: no capture; see $out\pixtool.out" }
}
finally { Exit-GameLock; Restore-RunEnv $savedEnv }
exit $code
