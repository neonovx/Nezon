# Started by launcher.ps1: holds F:\ProjectModding\GAME_RUN.lock (so bench.ps1 and
# capture.ps1 wait) for exactly as long as play-nezon.ps1 runs. Other arguments pass through.
param([string]$LockText = "Neon playing from the launcher",
      [string]$Play = "$PSScriptRoot\..\scripts\play-nezon.ps1")
$lock = "F:\ProjectModding\GAME_RUN.lock"
$own = $false
if (-not (Test-Path $lock)) { Set-Content $lock "$LockText ($(Get-Date -Format s))" -Encoding utf8; $own = $true }
try { & $Play @args; $code = $LASTEXITCODE }
finally { if ($own) { Remove-Item $lock -ErrorAction SilentlyContinue } }
exit $code
