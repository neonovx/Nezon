# Nsight Systems CPU+GPU timeline of Nezon (submit thread, D3D12 calls, OS runtime, context switches,
# CPU samples in an admin shell): runs the diag exe on the 70% save copy with the Play preset under `nsys profile`,
# holding GAME_RUN.lock (scripts\gamelock.ps1), then exports `nsys stats` CSVs next to the report.
# Output: F:\ProjectModding\captures\nsys\<stamp>_<label>\report.nsys-rep (+ stats_*.csv).
#   powershell -File scripts\nsys-trace.ps1 -Delay 120 -Duration 20
# Exit 4 when Nsight Systems is not installed (it is a separate download from Nsight Graphics).
param(
    # Seconds after launch before collection starts (the bench scene is in by ~100 s) and how long it lasts.
    [int]$Delay = 120,
    [int]$Duration = 20,
    [string]$Label = "nsys",
    [string]$Exe = "F:\ProjectModding\targets\target-diagtools\diag\victory.exe",
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    [string]$Env = "",
    [string]$Preset = "play",
    [string]$VictoryArgs = "",
    [switch]$NoWait
)
. (Join-Path $PSScriptRoot "gamelock.ps1")
$savedEnv = Save-RunEnv
$nsys = Get-ChildItem "C:\Program Files\NVIDIA Corporation\Nsight Systems*\target-windows-x64\nsys.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $nsys) {
    Write-Output "Nsight Systems not installed: no C:\Program Files\NVIDIA Corporation\Nsight Systems*\target-windows-x64\nsys.exe. Install it from developer.nvidia.com/nsight-systems (separate from Nsight Graphics), then rerun."
    exit 4
}
if (-not (Test-Path $Exe)) { Write-Error "no exe: $Exe"; exit 2 }

# Windows nsys (2026.6): --trace takes dx12 / dx12-annotations / nvtx / wddm (no d3d12, no osrt). CPU samples and
# context switches (process-tree) need an elevated shell; a normal shell gets the D3D12/NVTX timeline only.
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$cpu = $(if ($admin) { "process-tree" } else { "none" })
$trace = $(if ($admin) { "dx12,dx12-annotations,nvtx,wddm" } else { "dx12,dx12-annotations,nvtx" })
if (-not $admin) { Write-Warning "not elevated: no CPU samples / context switches / WDDM queues (run from an admin PowerShell for those)" }
try { Enter-GameLock -Owner "Nsight Systems trace (nsys-trace.ps1 $Label)" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$started = Get-Date
$code = 1
try {
    $saves = Get-SaveCopy
    $out = Join-Path "F:\ProjectModding\captures\nsys" ((Get-Date).ToString("yyyyMMdd_HHmmss") + "_$Label")
    New-Item -ItemType Directory -Force $out | Out-Null
    Set-RunEnv -Data $saves.Data -Cache $saves.Cache -Keys $Keys -Preset $Preset -Env $Env
    $report = Join-Path $out "report"
    $vargs = @("run", $script:GameExe, "--execute") + ($VictoryArgs -split ' ' | Where-Object { $_ })
    Write-Output "nsys $($nsys.FullName): collecting $Duration s after $Delay s into $out"
    Push-Location (Split-Path $script:GameExe)
    try {
        & $nsys.FullName profile "--trace=$trace" "--sample=$cpu" "--cpuctxsw=$cpu" `
            --delay $Delay --duration $Duration --kill=true --force-overwrite=true -o $report $Exe @vargs *> (Join-Path $out "nsys.log")
        $code = $LASTEXITCODE
    } finally { Pop-Location }
    Start-Sleep 2
    Stop-OwnVictory -Since $started
    $rep = Get-ChildItem $out -Filter "report.nsys-rep" | Select-Object -First 1
    if ($rep) {
        & $nsys.FullName stats --format csv --force-export=true -o (Join-Path $out "stats") $rep.FullName *> (Join-Path $out "stats.log")
        Write-Output ("report={0} size={1:N0} MB" -f $rep.FullName, ($rep.Length / 1MB))
        Get-ChildItem $out -Filter "stats*.csv" | ForEach-Object { Write-Output "stats=$($_.FullName)" }
        $code = 0
    } else { Write-Output "FAILED: no report written; see $out\nsys.log"; $code = 1 }
}
finally { Exit-GameLock; Restore-RunEnv $savedEnv }
exit $code
