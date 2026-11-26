# Runs Nsight's GPU Trace on a replayed capture (no game) and exports its
# per-event and per-shader timing. GPU Trace reads the GPU's performance
# counters: run this from an administrator PowerShell unless counters are
# open to all users.
param(
    [string]$Capture = "",
    [string]$Out = ""
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $Capture) {
    $Capture = (Get-ChildItem (Join-Path $root "captures\*heavy60\*.ngfx-capture") | Sort-Object LastWriteTime | Select-Object -First 1).FullName
}
$cap = (Resolve-Path $Capture).Path
if (-not $Out) { $Out = Join-Path (Split-Path $cap) ("trace_" + (Get-Date).ToString("yyyyMMdd_HHmmss")) }
New-Item -ItemType Directory -Force $Out | Out-Null
$lock = "F:\ProjectModding\GAME_RUN.lock"
while (Test-Path $lock) { Write-Output "waiting for the GPU: $(Get-Content $lock -Raw)"; Start-Sleep 15 }
Set-Content $lock "Frame capture and replay tool (trace.ps1, $(Get-Date -Format s))" -Encoding utf8
try {
    $bin = "C:\Program Files\NVIDIA Corporation\Nsight Graphics 2026.4.0\host\windows-desktop-nomad-x64"
    Write-Output "tracing $cap into $Out (about 2 minutes)"
    & "$bin\ngfx.exe" --no-timeout --activity "GPU Trace Profiler" --output-dir $Out --replay $cap `
        --start-on-replay-begin --stop-on-replay-end --auto-export *> (Join-Path $Out "trace.log")
    $log = Join-Path $Out "trace.log"
    if (Select-String -Path $log -Pattern "Counters unavailable" -Quiet) { Write-Output "FAILED: GPU performance counters unavailable (run as administrator)" }
    elseif (Select-String -Path $log -Pattern "Succeeded to export" -Quiet) { Write-Output "done: $Out" }
    else { Write-Output "FAILED: see $log" }
}
finally { Remove-Item $lock -ErrorAction SilentlyContinue }
