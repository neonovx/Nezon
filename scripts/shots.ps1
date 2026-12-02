# Screenshot run: launches the game on a copy of the saves (default: the
# Gone Fishing save alone, %LOCALAPPDATA%\nezon-fish\data), presses Enter
# through the menus, saves presented frames (VICTORY_CAPTURE, every power of
# two plus -Frames after the first 3D frame), then stops after -Seconds.
#   powershell -File scripts\shots.ps1 -Label base -Env "VICTORY_X=1"
param(
    [string]$Label = "shots",
    [string]$Env = "",
    [int]$Seconds = 150,
    [string]$Frames = "200,400,600,900,1200",
    [string]$Data = "$env:LOCALAPPDATA\nezon-fish\data",
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    [string]$Exe = "",
    [string]$VictoryArgs = "",
    [string]$Preset = "coolfox"
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $Exe) { $Exe = Join-Path $root "target\diag\victory.exe" }
# A release exe saves no PNGs (VICTORY_CAPTURE is diagnostics-only): stop before taking the lock.
& (Join-Path $PSScriptRoot "assert-capture.ps1") -Exe $Exe; if ($LASTEXITCODE -eq 3) { exit 3 }
$game = "F:\xboxgame1234\game_scarlett_master.exe"
$lock = "F:\ProjectModding\GAME_RUN.lock"
# Taken atomically (CreateNew fails if another script holds it): two scripts that both saw it
# free used to start two games at once.
while ($true) {
    try {
        $f = [IO.File]::Open($lock, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
        $b = [Text.Encoding]::UTF8.GetBytes("shots.ps1 $Label $(Get-Date -Format s) pid=$PID")
        $f.Write($b, 0, $b.Length); $f.Close(); break
    } catch {
        # A lock whose holder wrote pid=N and is gone (its window was closed) is stale.
        $held = Get-Content $lock -Raw -ErrorAction SilentlyContinue
        if ($held -match 'pid=(\d+)' -and -not (Get-Process -Id $Matches[1] -ErrorAction SilentlyContinue)) {
            Remove-Item $lock -ErrorAction SilentlyContinue; continue
        }
        Write-Output "waiting for GAME_RUN.lock: $held"; Start-Sleep 15
    }
}
$out = Join-Path $root "shots\$((Get-Date).ToString('yyyyMMdd_HHmmss'))_$Label"
New-Item -ItemType Directory -Force $out | Out-Null
try {
    foreach ($v in "VICTORY_CAPTURE_FRAMES", "VICTORY_DUMP_TARGETS", "VICTORY_NGFX_HEAVY_MS") { Remove-Item "Env:$v" -ErrorAction SilentlyContinue }
    $env:VICTORY_SHADER_LOOP_LIMIT = "128"; $env:VICTORY_PIPELINE_WAIT_MS = "2000"
    $env:VICTORY_KEYS = $Keys
    $env:VICTORY_CACHE_DIR = "$env:LOCALAPPDATA\nezon-capture\cache"; $env:VICTORY_DATA_DIR = $Data
    if (-not $env:SCARLETT_ASSET_DIR) { $env:SCARLETT_ASSET_DIR = "F:\ProjectModding\tools\GameBuild\out\assets\shards" }; if (-not $env:SCARLETT_AOT_DIR) { $env:SCARLETT_AOT_DIR = "F:\ProjectModding\tools\GameBuild\out\shaders" } # GameBuild moved to tools\ (2026-12-02); the exe's compiled default is the old path
    $env:VICTORY_CAPTURE = $out; $env:VICTORY_CAPTURE_WORLD = "1"; $env:VICTORY_CAPTURE_WORLD_ALSO = $Frames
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
        -PassThru -RedirectStandardOutput "$out\log.out" -RedirectStandardError "$out\log.txt"
    if (-not $p.WaitForExit($Seconds * 1000)) { $p | Stop-Process -Force -Confirm:$false }
    Start-Sleep 2
}
finally { if ((Get-Content $lock -Raw -ErrorAction SilentlyContinue) -match "pid=$PID\b") { Remove-Item $lock -ErrorAction SilentlyContinue } }
Write-Output "$Label -> $out"
Get-ChildItem $out -Filter *.png | Select-Object -ExpandProperty Name
