# RenderDoc capture of in-game frames (scripts\rdcap.py, RenderDoc 1.47 python module in
# F:\ProjectModding\tools\renderdoc-py). Runs the diag exe on a COPY of the 70% saves with the Play
# preset (-Preset none for none), holds GAME_RUN.lock (scripts\gamelock.ps1), and writes the .rdc
# files to F:\ProjectModding\captures\rdcap\<stamp>_<label>. Open them with the renderdoc MCP or qrenderdoc.
#   powershell -File scripts\rdcap.ps1 -AfterSeconds 110            # one frame 110 s after launch
#   powershell -File scripts\rdcap.ps1 -Frames 1862,1878 -Data <saves>  # given present numbers
# WARNING: a capture of this title is ~8.5 GB; check free space on F: first.
param(
    [string]$Frames = "",
    [double]$AfterSeconds = -1,
    [int]$Count = 1,
    [string]$Label = "rd",
    [string]$Exe = "F:\ProjectModding\targets\target-diagtools\diag\victory.exe",
    # Saves to run on (used as is: pass a copy); default the 70% save copy shared with bench.ps1.
    [string]$Data = "",
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    [string]$Env = "",
    [string]$Preset = "play",
    [int]$TimeoutSeconds = 600,
    [string]$VictoryArgs = "",
    [switch]$NoWait
)
. (Join-Path $PSScriptRoot "gamelock.ps1")
$savedEnv = Save-RunEnv
if (-not $Frames -and $AfterSeconds -lt 0) { Write-Error "give -Frames or -AfterSeconds"; exit 2 }
if (-not (Test-Path $Exe)) { Write-Error "no exe: $Exe"; exit 2 }
$freeGB = (Get-PSDrive F).Free / 1GB
$need = 9 * [Math]::Max(1, ($Frames -split ',' | Where-Object { $_.Trim() }).Count)
Write-Output ("RenderDoc captures of this title are ~8.5 GB each; F: has {0:N0} GB free" -f $freeGB)
if ($freeGB -lt $need + 20) { Write-Error "not enough free space on F: for $need GB of captures (+20 GB margin)"; exit 2 }

try { Enter-GameLock -Owner "RenderDoc capture (rdcap.ps1 $Label)" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$started = Get-Date
$code = 1
try {
    $saves = Get-SaveCopy
    if ($Data) { $saves.Data = $Data }
    $out = Join-Path "F:\ProjectModding\captures\rdcap" ((Get-Date).ToString("yyyyMMdd_HHmmss") + "_$Label")
    New-Item -ItemType Directory -Force $out | Out-Null
    Set-RunEnv -Data $saves.Data -Cache $saves.Cache -Keys $Keys -Preset $Preset -Env $Env
    $pyArgs = @("-I", (Join-Path $PSScriptRoot "rdcap.py"), "--exe", $Exe, "--game", $script:GameExe, "--out", $out,
        "--count", $Count, "--timeout", $TimeoutSeconds)
    if ($Frames) { $pyArgs += @("--frames", $Frames) } else { $pyArgs += @("--after-seconds", $AfterSeconds) }
    if ($VictoryArgs) { $pyArgs += @("--victory-args", $VictoryArgs) }
    & python @pyArgs 2>&1 | Tee-Object -FilePath (Join-Path $out "rdcap.log") | ForEach-Object { "$_" }
    $code = $LASTEXITCODE
    Start-Sleep 2
    Stop-OwnVictory -Since $started
    Get-ChildItem $out -Filter *.rdc | ForEach-Object { Write-Output ("rdc={0} size={1:N2} GB" -f $_.FullName, ($_.Length / 1GB)) }
}
finally { Exit-GameLock; Restore-RunEnv $savedEnv }
exit $code
