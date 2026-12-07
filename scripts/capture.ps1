# Captures one in-game frame of Nezon with Nsight Graphics (ngfx-capture), to be
# replayed on its own with scripts\replay.ps1 (no game needed).
#
# The game runs as in run_and_collect.ps1 (scripted Enter presses, diagnostics
# build, DRED markers that name every draw and dispatch), on a COPY of the 70%
# save data, with the Play preset (-Preset none for none), and Nsight captures
# the frame after -DelayMs of run time, or -AfterHeavyMs after the heavy scene's
# first frame (VICTORY_NGFX_HEAVY_MS, diagnostics builds). Holds
# F:\ProjectModding\GAME_RUN.lock (scripts\gamelock.ps1). Output:
# F:\ProjectModding\captures\nsight\<stamp>_<label> (captures before 2026-12-02:
# archive\Nezon-capture\captures).
param(
    # Milliseconds after launch before the capture (default: inside the world).
    [int]$DelayMs = 150000,
    # Instead: milliseconds after the heavy scene's first frame (Nezon asks
    # Nsight for the capture itself, VICTORY_NGFX_HEAVY_MS): the same shot run to run.
    [int]$AfterHeavyMs = -1,
    [int]$FrameCount = 1,
    [string]$Label = "frame",
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    # Extra environment, "NAME=value;NAME=value" (applied after the preset).
    [string]$Env = "",
    # "play" (scripts\play-preset.psd1 Play preset) or "none".
    [string]$Preset = "play",
    [string]$Exe = "F:\ProjectModding\targets\target-diagtools\diag\victory.exe",
    [int]$TimeoutSeconds = 900,
    [string]$Owner = "Frame capture and replay tool",
    # Make a C++ capture instead (Nsight "Generate C++ Capture"): a buildable
    # project that replays the frame, whose shaders can be swapped.
    [switch]$Cpp,
    # Extra victory arguments, e.g. "--console series-s".
    [string]$VictoryArgs = "",
    [switch]$NoWait,
    # Nsight diagnostic mode + verbose embedded logging (to find what an incompatibility is).
    [switch]$Diagnostic,
    # Keep the ReBAR windows (D3D12_HEAP_TYPE_GPU_UPLOAD, on by default in the code): Nsight 2026.4 replays of
    # such captures die with "Fatal Exception: 0xebadbeef", so captures turn them off unless this is given.
    [switch]$KeepBar
)
. (Join-Path $PSScriptRoot "gamelock.ps1")
$savedEnv = Save-RunEnv
$ngfx = "C:\Program Files\NVIDIA Corporation\Nsight Graphics 2026.4.0\host\windows-desktop-nomad-x64\ngfx-capture.exe"
$game = $script:GameExe
if (-not (Test-Path $Exe)) { Write-Error "no exe: $Exe"; exit 2 }
if ($AfterHeavyMs -ge 0 -and -not ([Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Exe))).Contains('VICTORY_NGFX_HEAVY_MS')) {
    Write-Error "-AfterHeavyMs needs an exe with VICTORY_NGFX_HEAVY_MS (diagnostics build from diag-tools or later): $Exe"; exit 3
}
if (-not (Test-Path $ngfx)) { Write-Error "Nsight Graphics not found: $ngfx"; exit 4 }

try { Enter-GameLock -Owner "$Owner (capture.ps1 $Label)" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$started = Get-Date
try {
    $saves = Get-SaveCopy
    $stamp = (Get-Date).ToString("yyyyMMdd_HHmmss") + "_$Label"
    $out = Join-Path "F:\ProjectModding\captures\nsight" $stamp
    New-Item -ItemType Directory -Force $out | Out-Null

    Set-RunEnv -Data $saves.Data -Cache $saves.Cache -Keys $Keys -Preset $Preset -Env $Env
    $env:VICTORY_D3D12_DRED = "1"
    if (-not $KeepBar -and $Env -notmatch 'VICTORY_WINDOWS_BAR_MB=') { $env:VICTORY_WINDOWS_BAR_MB = "0"; Write-Output "VICTORY_WINDOWS_BAR_MB=0 (GPU-upload heaps break ngfx-replay; -KeepBar to keep them)" }
    if ($env:VICTORY_LOG -and $Env -notmatch 'VICTORY_LOG=') { $env:VICTORY_LOG += ",victory_gpu::capture=info" }

    $log = Join-Path $out "run.log"
    if ($AfterHeavyMs -ge 0) {
        $env:VICTORY_NGFX_HEAVY_MS = "$AfterHeavyMs"
        $trigger = "--capture-hotkey"
        $when = "$AfterHeavyMs ms after the heavy scene starts"
    } else {
        $trigger = "--capture-countdown-timer $DelayMs"
        $when = "$DelayMs ms after launch"
    }
    $argsList = @("-e", "`"$Exe`"", "--wd", "`"$(Split-Path $game)`"",
        "--output-dir", "`"$out`"", "-n", $FrameCount, $trigger,
        "--no-hud", "--terminate-after-capture", "--no-block-on-interfering-application", "--no-block-on-first-incompatibility", "--args", "`"run $game --execute $VictoryArgs`"")
    if ($Diagnostic) { $argsList = @("--diagnostic-mode", "--embed-logging-verbose") + $argsList }
    if ($Cpp) {
        $ngfx = Join-Path (Split-Path $ngfx) "ngfx.exe"
        $argsList = @("--no-timeout", "--activity", "`"Generate C++ Capture`"", "--output-dir", "`"$out`"",
            "--exe", "`"$Exe`"", "--dir", "`"$(Split-Path $game)`"", "--args", "`"run $game --execute`"",
            "--wait-seconds", [int]($DelayMs / 1000))
    }
    Write-Output "capturing into $out ($when)"
    $p = Start-Process -FilePath $ngfx -ArgumentList $argsList -NoNewWindow -PassThru `
        -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    if (-not $p.WaitForExit($TimeoutSeconds * 1000)) {
        Write-Output "timed out; stopping"
        Stop-OwnTree -RootId $p.Id
    }
    Start-Sleep -Seconds 2
    Stop-OwnVictory -Since $started
    $files = Get-ChildItem $out -Include "*.ngfx-capture", "*.vcxproj", "*.sln", "CMakeLists.txt" -Recurse
    foreach ($f in $files) { Write-Output ("capture={0} size={1:N0} MB" -f $f.FullName, ($f.Length / 1MB)) }
    # Nsight goes on past incompatibilities (no blocking dialog): say so, replays of such captures may fail.
    if ((Get-Content $log -Raw -ErrorAction SilentlyContinue) -match "Incompatibilities \((\d+)\):((?:\s*>.*)+)") { Write-Warning ("Nsight reported {0} incompatibilit(y/ies) during capture:{1}`n  replay may fail; see $log" -f $Matches[1], $Matches[2]) }
    if (-not $files) { Write-Output "no capture written; see $log"; exit 1 }
}
finally {
    Exit-GameLock; Restore-RunEnv $savedEnv
}
