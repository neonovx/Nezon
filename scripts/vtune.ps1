# Intel VTune Profiler collection on Nezon: runs the diag exe on the 70% save copy with the Play preset
# under `vtune -collect`, holding GAME_RUN.lock (scripts\gamelock.ps1), then writes `-report summary`
# (text) and `-report hotspots` (CSV) into the result folder
# F:\ProjectModding\results\vtune\<stamp>-<analysis>.
#   powershell -File scripts\vtune.ps1 -Analysis hotspots -Delay 120 -Duration 20
# Analyses: hotspots (hardware sampling + stacks), memory-access, threading, uarch-exploration
# (P-core vs E-core split shows per core type).
# Needs:
#   - Rust symbols: the diag profile inherits release's debug = "line-tables-only", and victory.pdb must
#     sit next to victory.exe (cargo leaves it there); -search-dir points VTune at the target dir.
#   - Hardware event sampling (hotspots sampling-mode=hw, memory-access, uarch-exploration) needs the
#     VTune sampling driver, installed with admin by the VTune installer; without it only user-mode
#     sampling hotspots work. Kernel stacks need an admin session.
# Exit 4 when VTune is not installed (installer downloaded to %USERPROFILE%\Downloads\VTune, Neon installs it).
param(
    [ValidateSet("hotspots", "memory-access", "threading", "uarch-exploration")][string]$Analysis = "hotspots",
    # Seconds after launch before collection resumes (the bench scene is in by ~100 s) and how long it collects.
    [int]$Delay = 120,
    [int]$Duration = 20,
    [string]$Exe = "F:\ProjectModding\targets\target-diagtools\diag\victory.exe",
    [string]$Keys = "6:Enter,9:Enter,12:Enter,15:Enter,18:Enter,21:Enter,24:Enter,27:Enter,30:Enter,33:Enter,36:Enter,40:Enter,45:Enter,50:Enter",
    [string]$Env = "",
    [string]$Preset = "play",
    [string]$VictoryArgs = "",
    [switch]$NoWait,
    # hotspots sampling: "auto" = hw in an elevated (admin) shell, else sw (user-mode sampling; VTune refuses
    # hardware event sampling from a normal shell on this PC even with the sampling driver loaded); "hw"; "sw".
    [ValidateSet("auto", "hw", "sw")][string]$SamplingMode = "auto",
    # VTune is set aside (Neon, 2026-12-02: it slowed the PC a lot during a test run). Off unless -Enable.
    [switch]$Enable
)
if (-not $Enable) {
    Write-Output "VTune is set aside by Neon (2026-12-02); pass -Enable to run it"
    exit 0
}
. (Join-Path $PSScriptRoot "gamelock.ps1")
$savedEnv = Save-RunEnv
$vtune = @("C:\Program Files (x86)\Intel\oneAPI\vtune\latest\bin64\vtune.exe", "C:\Program Files\Intel\oneAPI\vtune\latest\bin64\vtune.exe") |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $vtune) {
    $found = Get-ChildItem "C:\Program Files*\Intel\oneAPI\vtune\*\bin64\vtune.exe" -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1
    if ($found) { $vtune = $found.FullName }
}
if (-not $vtune) {
    Write-Output "VTune not installed: no vtune.exe under C:\Program Files (x86)\Intel\oneAPI\vtune\latest\bin64. Run %USERPROFILE%\Downloads\VTune\intel-vtune-2026.7.0.48_offline.exe as administrator (it also installs the sampling driver), then rerun."
    exit 4
}
if (-not (Test-Path $Exe)) { Write-Error "no exe: $Exe"; exit 2 }
if (-not (Test-Path ([IO.Path]::ChangeExtension($Exe, ".pdb")))) { Write-Warning "no .pdb next to ${Exe}: functions will show as addresses" }

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ($SamplingMode -eq "auto") { $SamplingMode = $(if ($admin) { "hw" } else { "sw" }) }
if (-not $admin -and ($Analysis -ne "hotspots" -or $SamplingMode -eq "hw")) {
    Write-Warning "$Analysis$(if ($Analysis -eq 'hotspots') { ' (hw)' }) uses hardware event sampling, which VTune allows only from an elevated (admin) shell: run this from an admin PowerShell, or use -Analysis hotspots -SamplingMode sw"
}
$knobs = switch ($Analysis) {
    "hotspots" { @("-knob", "sampling-mode=$SamplingMode") + $(if ($SamplingMode -eq "hw") { @("-knob", "enable-stack-collection=true") } else { @() }) }
    "memory-access" { @("-knob", "analyze-mem-objects=true") }
    default { @() }
}
try { Enter-GameLock -Owner "VTune $Analysis (vtune.ps1)" -NoWait:$NoWait } catch { Write-Error $_; exit 2 }
$started = Get-Date
$code = 1
try {
    $saves = Get-SaveCopy
    $res = Join-Path "F:\ProjectModding\results\vtune" ((Get-Date).ToString("yyyyMMdd_HHmmss") + "-$Analysis")
    New-Item -ItemType Directory -Force (Split-Path $res) | Out-Null
    Set-RunEnv -Data $saves.Data -Cache $saves.Cache -Keys $Keys -Preset $Preset -Env $Env
    $vargs = @("run", $script:GameExe, "--execute") + ($VictoryArgs -split ' ' | Where-Object { $_ })
    Write-Output "vtune ${Analysis}: collecting $Duration s after $Delay s into $res"
    Push-Location (Split-Path $script:GameExe)
    try {
        & $vtune -collect $Analysis @knobs -r $res -search-dir (Split-Path $Exe) -resume-after $Delay -duration ($Delay + $Duration) `
            -- $Exe @vargs *> "$res.collect.log"
        $code = $LASTEXITCODE
    } finally { Pop-Location }
    Start-Sleep 2
    Stop-OwnVictory -Since $started
    if (Test-Path $res) {
        Move-Item "$res.collect.log" (Join-Path $res "collect.log") -ErrorAction SilentlyContinue
        & $vtune -report summary -r $res -format text -report-output (Join-Path $res "summary.txt") *> $null
        & $vtune -report hotspots -r $res -format csv -csv-delimiter comma -report-output (Join-Path $res "hotspots.csv") *> $null
        Write-Output "result=$res"; Get-ChildItem (Join-Path $res "*") -Include *.txt, *.csv -ErrorAction SilentlyContinue | ForEach-Object { Write-Output "report=$($_.FullName)" }
        Get-Content (Join-Path $res "summary.txt") -TotalCount 30 -ErrorAction SilentlyContinue
        $code = 0
    } else { Write-Output "FAILED: no result; see $res.collect.log" }
}
finally { Exit-GameLock; Restore-RunEnv $savedEnv }
exit $code
