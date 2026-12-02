# Runs Nsight's GPU Trace on a replayed capture (no game) and exports its
# per-event and per-shader timing. GPU Trace reads the GPU's performance
# counters: they must be open to all users (NVIDIA control panel "Allow access
# to the GPU performance counters to all users", registry
# HKLM\SYSTEM\CurrentControlSet\Services\nvlddmkm\Global\NVTweak RmProfilingAdminOnly=0)
# or this must run from an administrator PowerShell.
# Default capture: the newest in captures\nsight, else in archive\Nezon-capture\captures.
param(
    [string]$Capture = "",
    [string]$Out = "",
    [switch]$NoWait
)
. (Join-Path $PSScriptRoot "gamelock.ps1")
if (-not $Capture) { try { $Capture = Find-NgfxCapture } catch { Write-Error $_; exit 2 } }
$cap = (Resolve-Path $Capture).Path
if (-not $Out) { $Out = Join-Path (Split-Path $cap) ("trace_" + (Get-Date).ToString("yyyyMMdd_HHmmss")) }
New-Item -ItemType Directory -Force $Out | Out-Null
try { Enter-GameLock -Owner "Frame capture and replay tool (trace.ps1)" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$ok = $false
try {
    $bin = "C:\Program Files\NVIDIA Corporation\Nsight Graphics 2026.4.0\host\windows-desktop-nomad-x64"
    Write-Output "tracing $cap into $Out (about 2 minutes)"
    & "$bin\ngfx.exe" --no-timeout --activity "GPU Trace Profiler" --output-dir $Out --replay $cap --args "--no-block-on-incompatibility" `
        --start-on-replay-begin --stop-on-replay-end --auto-export *> (Join-Path $Out "trace.log")
    $log = Join-Path $Out "trace.log"
    if (Select-String -Path $log -Pattern "Counters unavailable" -Quiet) { Write-Output "FAILED: GPU performance counters unavailable (run as administrator)" }
    elseif (Select-String -Path $log -Pattern "Succeeded to export" -Quiet) { Write-Output "done: $Out"; $ok = $true }
    else { Write-Output "FAILED: see $log" }
}
finally { Exit-GameLock }
if ($ok) { exit 0 } else { exit 1 }
