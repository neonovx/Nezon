# Fails fast (exit 3) when an exe cannot save screenshots: VICTORY_CAPTURE lives in capture.rs, compiled only with the
# `diagnostics` feature, so release Play exes run a full shots.ps1 run and save no PNGs.
#   powershell -File scripts\assert-capture.ps1 (copy of captures\notes\assert-capture.ps1) -Exe <path to victory.exe>
param([Parameter(Mandatory)][string]$Exe)
$s = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($Exe))
if (-not $s.Contains('VICTORY_CAPTURE_WORLD')) {
    Write-Output "NO CAPTURE: $Exe has no diagnostics build (no VICTORY_CAPTURE); build with --profile diag --features diagnostics"
    exit 3
}
"capture ok: $Exe"
exit 0   # reset $LASTEXITCODE for in-process callers (shots.ps1 checks it; a stale robocopy 3 made it quit)
