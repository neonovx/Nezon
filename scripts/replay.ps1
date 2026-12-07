# Replays a frame captured with scripts\capture.ps1 on its own (no game), in a
# loop, and reports its GPU time. With -Trace, also runs Nsight's GPU Trace on
# the replay for per-draw and per-shader timing (see trace.ps1 for the counter
# setting it needs). Default capture: the newest in captures\nsight, else in
# archive\Nezon-capture\captures. Holds GAME_RUN.lock (fair timing needs a free GPU).
param(
    [string]$Capture = "",
    [int]$Loops = 20,
    [switch]$Trace,
    [string]$Out = "",
    [switch]$NoWait
)
. (Join-Path $PSScriptRoot "gamelock.ps1")
$bin = "C:\Program Files\NVIDIA Corporation\Nsight Graphics 2026.4.0\host\windows-desktop-nomad-x64"
if (-not $Capture) { try { $Capture = Find-NgfxCapture } catch { Write-Error $_; exit 2 } }
$cap = (Resolve-Path $Capture).Path
if (-not $Out) { $Out = Join-Path (Split-Path $cap) ("replay_" + (Get-Date).ToString("yyyyMMdd_HHmmss")) }
New-Item -ItemType Directory -Force $Out | Out-Null

try { Enter-GameLock -Owner "Frame capture and replay tool (replay.ps1)" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$code = 0
try {
    Write-Output "replaying $cap ($Loops loops)"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & "$bin\ngfx-replay.exe" --no-block-on-incompatibility --no-present-blit --present-hidden --vsync-off -n $Loops --perf-report-dir $Out $cap *> (Join-Path $Out "replay.log")
    $code = $LASTEXITCODE
    Write-Output ("replay exit={0} seconds={1:N1} report={2}" -f $code, $sw.Elapsed.TotalSeconds, $Out)
    $fatal = Select-String -Path (Join-Path $Out "replay.log") -Pattern "Fatal Exception.*" | Select-Object -First 1
    if ($fatal) { Write-Output "replay FAILED: $($fatal.Matches[0].Value) (see replay.log)"; if ($code -eq 0) { $code = 1 } }

    if ($Trace) {
        $traceOut = Join-Path $Out "trace"
        New-Item -ItemType Directory -Force $traceOut | Out-Null
        $tlog = Join-Path $Out "trace.log"
        & "$bin\ngfx.exe" --no-timeout --activity "GPU Trace Profiler" --output-dir $traceOut --replay $cap --args "--no-block-on-incompatibility" `
            --start-on-replay-begin --stop-on-replay-end --auto-export *> $tlog
        if (Select-String -Path $tlog -Pattern "Counters unavailable" -Quiet) { Write-Output "trace FAILED: GPU performance counters unavailable"; $code = 1 }
        elseif (Select-String -Path $tlog -Pattern "Succeeded to export" -Quiet) { Write-Output "trace done: $traceOut" }
        else { Write-Output "trace FAILED: see $tlog"; $code = 1 }
    }
    # Steady-state frame time: median of the iterations after the first two.
    python -I (Join-Path $PSScriptRoot "replay_summary.py") $Out
}
finally { Exit-GameLock }
exit $code
