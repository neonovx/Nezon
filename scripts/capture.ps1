# Captures one in-game frame of Nezon with Nsight Graphics (ngfx-capture), to be
# replayed on its own with scripts\replay.ps1 (no game needed).
#
# The game runs as in run_and_collect.ps1 (scripted Enter presses, diagnostics
# build, DRED markers that name every draw and dispatch), on a COPY of the save
# data, and Nsight captures the frame after -DelayMs of run time. Only one game
# runs at a time: F:\ProjectModding\GAME_RUN.lock names the thread running one.
param(
    # Milliseconds after launch before the capture (default: inside the world).
    [int]$DelayMs = 150000,
    # Instead: milliseconds after the heavy scene's first frame (Nezon presses
    # Nsight's capture key itself, VICTORY_NGFX_HEAVY_MS): the same shot run to run.
    [int]$AfterHeavyMs = -1,
    [int]$FrameCount = 1,
    [string]$Label = "frame",
    [string]$Keys = "20:Enter,30:Enter,40:Enter,50:Enter,60:Enter,75:Enter,90:Enter,110:Enter",
    # Extra environment, "NAME=value;NAME=value".
    [string]$Env = "",
    [string]$Exe = "",
    [int]$TimeoutSeconds = 900,
    [string]$Owner = "Frame capture and replay tool",
    # Make a C++ capture instead (Nsight "Generate C++ Capture"): a buildable
    # project that replays the frame, whose shaders can be swapped.
    [switch]$Cpp,
    # Extra victory arguments, e.g. "--console series-s".
    [string]$VictoryArgs = ""
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $Exe) { $Exe = Join-Path $root "target\diag\victory.exe" }
$ngfx = "C:\Program Files\NVIDIA Corporation\Nsight Graphics 2026.4.0\host\windows-desktop-nomad-x64\ngfx-capture.exe"
$game = "F:\xboxgame1234\game_scarlett_master.exe"
$lock = "F:\ProjectModding\GAME_RUN.lock"

if (Test-Path $lock) { Write-Error "A game is running: $(Get-Content $lock -Raw)"; exit 2 }
if (Get-Process victory -ErrorAction SilentlyContinue) { Write-Error "victory.exe is already running"; exit 2 }
Set-Content $lock "$Owner (capture.ps1, $(Get-Date -Format s))" -Encoding utf8
try {
    # A copy of the saves and cache, never the ones Neon plays with.
    $base = "$env:LOCALAPPDATA\nezon-capture"
    if (-not (Test-Path "$base\data")) { Copy-Item "$env:LOCALAPPDATA\ztrx\data" "$base\data" -Recurse }
    New-Item -ItemType Directory -Force "$base\cache" | Out-Null

    $stamp = (Get-Date).ToString("yyyyMMdd_HHmmss") + "_$Label"
    $out = Join-Path $root "captures\$stamp"
    New-Item -ItemType Directory -Force $out | Out-Null

    foreach ($v in "VICTORY_CAPTURE", "VICTORY_CAPTURE_FRAMES", "VICTORY_DUMP_TARGETS") { Remove-Item "Env:$v" -ErrorAction SilentlyContinue }
    $env:VICTORY_SHADER_LOOP_LIMIT = "128"; $env:VICTORY_D3D12_DRED = "1"; $env:VICTORY_PIPELINE_WAIT_MS = "2000"
    $env:VICTORY_KEYS = $Keys
    $env:VICTORY_CACHE_DIR = "$base\cache"; $env:VICTORY_DATA_DIR = "$base\data"
    if (-not $env:SCARLETT_ASSET_DIR) { $env:SCARLETT_ASSET_DIR = "F:\ProjectModding\tools\GameBuild\out\assets\shards" }; if (-not $env:SCARLETT_AOT_DIR) { $env:SCARLETT_AOT_DIR = "F:\ProjectModding\tools\GameBuild\out\shaders" } # GameBuild moved to tools\ (2026-12-02); the exe's compiled default is the old path
    foreach ($kv in ($Env -split ';')) { if ($kv -match '^\s*([^=]+)=(.*)$') { Set-Item "Env:$($Matches[1].Trim())" $Matches[2] } }

    $log = Join-Path $out "run.log"
    if ($AfterHeavyMs -ge 0) {
        $env:VICTORY_NGFX_HEAVY_MS = "$AfterHeavyMs"
        $trigger = "--capture-hotkey"
    } else {
        Remove-Item Env:VICTORY_NGFX_HEAVY_MS -ErrorAction SilentlyContinue
        $trigger = "--capture-countdown-timer $DelayMs"
    }
    $argsList = @("-e", "`"$Exe`"", "--wd", "`"$(Split-Path $game)`"",
        "--output-dir", "`"$out`"", "-n", $FrameCount, $trigger,
        "--no-hud", "--terminate-after-capture", "--no-block-on-interfering-application", "--args", "`"run $game --execute $VictoryArgs`"")
    if ($Cpp) {
        $ngfx = Join-Path (Split-Path $ngfx) "ngfx.exe"
        $argsList = @("--no-timeout", "--activity", "`"Generate C++ Capture`"", "--output-dir", "`"$out`"",
            "--exe", "`"$Exe`"", "--dir", "`"$(Split-Path $game)`"", "--args", "`"run $game --execute`"",
            "--wait-seconds", [int]($DelayMs / 1000))
    }
    Write-Output "capturing into $out (after $DelayMs ms)"
    $p = Start-Process -FilePath $ngfx -ArgumentList $argsList -NoNewWindow -PassThru `
        -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    if (-not $p.WaitForExit($TimeoutSeconds * 1000)) {
        Write-Output "timed out; stopping"
        Get-Process victory -ErrorAction SilentlyContinue | Stop-Process -Force -Confirm:$false
        $p | Stop-Process -Force -Confirm:$false -ErrorAction SilentlyContinue
    }
    Start-Sleep -Seconds 2
    Get-Process victory -ErrorAction SilentlyContinue | Stop-Process -Force -Confirm:$false
    $files = Get-ChildItem $out -Include "*.ngfx-capture", "*.vcxproj", "*.sln", "CMakeLists.txt" -Recurse
    foreach ($f in $files) { Write-Output ("capture={0} size={1:N0} MB" -f $f.FullName, ($f.Length / 1MB)) }
    if (-not $files) { Write-Output "no capture written; see $log" }
}
finally {
    Remove-Item $lock -ErrorAction SilentlyContinue
}
