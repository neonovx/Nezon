# Runs the diagnostics build once (killed after -Seconds if still alive), keeps its log
# under runs\<stamp>.log and decodes any new victory Aftermath dump to runs\<stamp>.dump.json.
param(
    [int]$Seconds = 240,
    [string]$Label = "run",
    # Scripted presses (diagnostics build): seconds after input starts.
    [string]$Keys = "20:Enter,30:Enter,40:Enter,50:Enter,60:Enter,75:Enter,90:Enter,110:Enter",
    # Frames to save as PNG, e.g. "3000,5000"; empty for none.
    [string]$Frames = "",
    # Extra environment, "NAME=value;NAME=value".
    [string]$Env = "",
    # Runtime folder whose target\diagictory.exe runs (default: this one).
    [string]$Runtime = ""
)
$root = Split-Path $PSScriptRoot -Parent
$exeRoot = if ($Runtime) { $Runtime } else { $root }
$runs = Join-Path $root "runs"
New-Item -ItemType Directory -Force $runs | Out-Null
$dumps = "C:\Users\PC\Documents\NVIDIA Corporation\CrashDump"
$start = Get-Date
$stamp = $start.ToString("yyyyMMdd_HHmmss") + "_$Label"

$env:VICTORY_SHADER_LOOP_LIMIT = "128"; $env:VICTORY_D3D12_DRED = "1"; $env:VICTORY_PIPELINE_WAIT_MS = "2000"
$capture = Join-Path $runs "$stamp.frames"
New-Item -ItemType Directory -Force $capture | Out-Null
$job = Start-Job -ScriptBlock {
    param($exeRoot, $keys, $capture, $frames, $extra)
    $env:VICTORY_SHADER_LOOP_LIMIT = "128"; $env:VICTORY_D3D12_DRED = "1"; $env:VICTORY_PIPELINE_WAIT_MS = "2000"
    $env:VICTORY_KEYS = $keys
    $env:VICTORY_CAPTURE = $capture; $env:VICTORY_CAPTURE_WORLD = "1"; $env:VICTORY_CAPTURE_WORLD_ALSO = "300,600,900"
    if ($frames) { $env:VICTORY_CAPTURE_FRAMES = $frames }
    foreach ($kv in ($extra -split ';')) { if ($kv -match '^\s*([^=]+)=(.*)$') { Set-Item "Env:$($Matches[1].Trim())" $Matches[2] } }
    $env:VICTORY_CACHE_DIR = "$env:LOCALAPPDATA\ztrx\cache"; $env:VICTORY_DATA_DIR = "$env:LOCALAPPDATA\ztrx\data"
    if (-not $env:SCARLETT_ASSET_DIR) { $env:SCARLETT_ASSET_DIR = "F:\ProjectModding\tools\GameBuild\out\assets\shards" }; if (-not $env:SCARLETT_AOT_DIR) { $env:SCARLETT_AOT_DIR = "F:\ProjectModding\tools\GameBuild\out\shaders" } # GameBuild moved to tools\ (2026-12-02); the exe's compiled default is the old path
    & "$exeRoot\target\diag\victory.exe" run "F:\xboxgame1234\game_scarlett_master.exe" --execute 2>&1 | Out-File "$env:TEMP\ztrx.log" -Encoding utf8
} -ArgumentList $exeRoot, $Keys, $capture, $Frames, $Env
$done = Wait-Job $job -Timeout $Seconds
$timedOut = $false
if (-not $done) {
    $timedOut = $true
    Get-Process victory -ErrorAction SilentlyContinue | Stop-Process -Force -Confirm:$false
    Wait-Job $job -Timeout 30 | Out-Null
}
Receive-Job $job | Out-Null
Remove-Job $job -Force
Start-Sleep -Seconds 3
Copy-Item "$env:TEMP\ztrx.log" (Join-Path $runs "$stamp.log")
$dump = Get-ChildItem $dumps -Filter "victory-*.nv-gpudmp" -ErrorAction SilentlyContinue |
    Where-Object { $_.LastWriteTime -gt $start } | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($dump) {
    python -I "$root\scripts\decode_aftermath.py" $dump.FullName > (Join-Path $runs "$stamp.dump.json") 2>$null
}
$secs = [int]((Get-Date) - $start).TotalSeconds
Write-Output "stamp=$stamp seconds=$secs timedout=$timedOut dump=$($dump.Name)"
