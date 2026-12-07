# Started by launcher.ps1: holds F:\ProjectModding\GAME_RUN.lock (so bench.ps1 and
# capture.ps1 wait) for exactly as long as play-nezon.ps1 runs. Other arguments pass through.
# After the run its log is kept in launcher\logs, so a later run cannot overwrite it.
param([string]$LockText = "Neon playing from the launcher",
      [string]$Play = "$PSScriptRoot\..\scripts\play-nezon.ps1")
$lock = "F:\ProjectModding\GAME_RUN.lock"
$own = $false
# pid= lets waiters (bench.ps1) drop the lock if this window is closed before the finally below runs.
if (-not (Test-Path $lock)) { Set-Content $lock "$LockText ($(Get-Date -Format s)) pid=$PID" -Encoding utf8; $own = $true }
$started = Get-Date
try { & $Play @args; $code = $LASTEXITCODE }
finally {
    if ($own) { Remove-Item $lock -ErrorAction SilentlyContinue }
    $log = Join-Path $env:TEMP "ztrx.log"
    if ((Test-Path $log) -and (Get-Item $log).LastWriteTime -ge $started) {
        $logs = Join-Path $PSScriptRoot "logs"
        New-Item -ItemType Directory -Force $logs | Out-Null
        $tag = ($LockText -replace '^Neon playing from the launcher:?\s*', '' -replace '[^A-Za-z0-9]+', '-').Trim('-')
        if ($tag.Length -gt 60) { $tag = $tag.Substring(0, 60) }
        Copy-Item $log (Join-Path $logs ("auto-{0}-{1}.log" -f $started.ToString("yyyyMMdd-HHmmss"), $tag)) -ErrorAction SilentlyContinue
    }
}
exit $code
