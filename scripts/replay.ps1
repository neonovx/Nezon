# Replays a frame captured with scripts\capture.ps1 on its own (no game), in a
# loop, and reports its GPU time. With -Trace, also runs Nsight's GPU Trace on
# the replay for per-draw and per-shader timing.
param(
    [Parameter(Mandatory = $true)][string]$Capture,
    [int]$Loops = 20,
    [switch]$Trace,
    [string]$Out = ""
)
$bin = "C:\Program Files\NVIDIA Corporation\Nsight Graphics 2026.4.0\host\windows-desktop-nomad-x64"
$cap = (Resolve-Path $Capture).Path
if (-not $Out) { $Out = Join-Path (Split-Path $cap) ("replay_" + (Get-Date).ToString("yyyyMMdd_HHmmss")) }
New-Item -ItemType Directory -Force $Out | Out-Null

# The GPU must be free for fair timing: hold the game-run lock while replaying.
$lock = "F:\ProjectModding\GAME_RUN.lock"
if (Test-Path $lock) { Write-Error "GPU busy: $(Get-Content $lock -Raw)"; exit 2 }
Set-Content $lock "Frame capture and replay tool (replay.ps1, $(Get-Date -Format s))" -Encoding utf8
try {
$sw = [Diagnostics.Stopwatch]::StartNew()
& "$bin\ngfx-replay.exe" --no-present-blit --present-hidden --vsync-off -n $Loops --perf-report-dir $Out $cap *> (Join-Path $Out "replay.log")
Write-Output ("replay exit={0} seconds={1:N1} report={2}" -f $LASTEXITCODE, $sw.Elapsed.TotalSeconds, $Out)

if ($Trace) {
    $traceOut = Join-Path $Out "trace"
    New-Item -ItemType Directory -Force $traceOut | Out-Null
    & "$bin\ngfx.exe" --no-timeout --activity "GPU Trace Profiler" --output-dir $traceOut --replay $cap `
        --start-on-replay-begin --stop-on-replay-end --auto-export *> (Join-Path $Out "trace.log")
    Write-Output "trace exit=$LASTEXITCODE dir=$traceOut"
}
# Steady-state frame time: median of the iterations after the first two.
$csv = Get-ChildItem $Out -Filter iteration_times.csv -Recurse | Select-Object -First 1
if ($csv) {
    $rows = Import-Csv $csv.FullName | ForEach-Object { [double]($_.' msFrameTime') } | Select-Object -Skip 2 | Sort-Object
    if ($rows) { Write-Output ("median frame ms={0:N1} min={1:N1} max={2:N1} (n={3})" -f $rows[[int]($rows.Count / 2)], $rows[0], $rows[-1], $rows.Count) }
}
}
finally { Remove-Item $lock -ErrorAction SilentlyContinue }
