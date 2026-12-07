# Started by launcher.ps1 for a test whose tests.json entry has "renderdoc": true.
# Runs the exe under RenderDoc (rd_f12.py, same injection as scripts\rdcap.py) with NO frame/time trigger and NO
# automatic key presses: Neon loads a save in the game's menu and presses F12 on what should be captured.
# Holds F:\ProjectModding\GAME_RUN.lock (scripts\gamelock.ps1) while the game runs. Env: the test's own VICTORY_*
# variables (set by the launcher) win; the Play preset (scripts\play-preset.psd1) fills in the rest.
# Captures: F:\ProjectModding\captures\rdcap\<stamp>_f12 (~5-8 GB each), with env.txt and the game log rd_f12.log.
param([string]$LockText = "Neon: RenderDoc F12 capture from the launcher",
      [string]$Game = "F:\xboxgame1234\game_scarlett_master.exe",
      [string]$Exe = "F:\ProjectModding\targets\target-diagtools\diag\victory.exe",
      [string]$Data = "",
      [string]$Cache = "$env:LOCALAPPDATA\nezon-capture\cache",
      [string]$Preset = "play",
      [int]$TimeoutMinutes = 60,
      [Parameter(ValueFromRemainingArguments = $true)] $Rest)   # -Console etc. from the launcher: not used here
$scripts = Join-Path (Split-Path $PSScriptRoot -Parent) "scripts"
. (Join-Path $scripts "gamelock.ps1")
$testEnv = Save-RunEnv                       # what the launcher set for this test
$freeGB = (Get-PSDrive F).Free / 1GB
if ($freeGB -lt 40) { Write-Error ("F: has only {0:N0} GB free; RenderDoc captures are 5-8 GB each" -f $freeGB); exit 2 }
try { Enter-GameLock -Owner $LockText -NoWait } catch { Write-Error $_; exit 2 }
$started = Get-Date
$code = 1
try {
    Set-RunEnv -Data $Data -Cache $Cache -Preset $Preset   # no -Keys: no automatic menu presses
    foreach ($k in $testEnv.Keys) { Set-Item "Env:$k" $testEnv[$k] }
    $out = Join-Path "F:\ProjectModding\captures\rdcap" ((Get-Date).ToString("yyyyMMdd_HHmmss") + "_f12")
    New-Item -ItemType Directory -Force $out | Out-Null
    Write-RunEnv (Join-Path $out "env.txt")
    & python -I (Join-Path $PSScriptRoot "rd_f12.py") --exe $Exe --game $Game --out $out --timeout ($TimeoutMinutes * 60) 2>&1 |
        Out-File -FilePath (Join-Path $out "rd_f12.log") -Encoding utf8
    $code = $LASTEXITCODE
    Start-Sleep 2
    Stop-OwnVictory -Since $started
}
finally { Exit-GameLock }
exit $code
