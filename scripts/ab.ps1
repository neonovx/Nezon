# A/B runner: ONE exe, env-switch arms, interleaved rounds, slices under the 10-minute test budget.
#
#   powershell -File scripts\ab.ps1 -Label relay -Exe F:\ProjectModding\Nezon-perf\target\release\victory.exe `
#       -Arms "base:", "relay0:VICTORY_RELAY=0" -Mode FullRt -Rounds 3 -DryRun
#
# Arms are "name:NAME=value;NAME=value" (the part after the first ':' is bench.ps1 -Env; empty = Play as is).
# Every arm runs on the same exe with the same -Preset (default play). Rounds are interleaved and the arm order
# rotates each round (A B / B A / A B ...). -Mode RtOff = -Warm 32; FullRt = -Warm 140 and adds
# VICTORY_BVH_BUILDER=1;VICTORY_PLACED_ORDER=1 to every arm. -Window 20 by default.
#
# Budget (F:\ProjectModding\CLAUDE.md, Test Budget): runs are grouped into slices whose estimated active time
# (Warm + Window + -LoadSeconds per run) stays under -SliceMinutes (default 9.5). ab.ps1 holds GAME_RUN.lock for
# a slice (bench.ps1 runs in-process and re-enters it), releases it, waits -Gap seconds (default 20, longer than
# the 15 s lock poll so other threads can take it), then queues for the next slice. The first run preloads a new
# exe (-AutoPreload; not counted). -WarmArms "name,..." adds one unmeasured warm run of those arms first (for
# switches that re-key the shader cache, e.g. VICTORY_WAVE_PAIRS_ADD).
#
# Output: bench\ab_<stamp>_<Label>.csv (one row per run: round, arm, ms, prep, gpu_wait, back, p90, note, log) and a
# median summary per arm (INVALID windows left out) with the difference to the first arm. -DryRun prints the plan
# (order, slices, "Est. active run:") without the lock or the game.
param(
    [string]$Label = "ab",
    [Parameter(Mandatory)][string[]]$Arms,
    [string]$Exe = "",
    [ValidateSet("RtOff", "FullRt")][string]$Mode = "RtOff",
    [int]$Warm = 0,
    [int]$Window = 20,
    [int]$Rounds = 3,
    [string]$Preset = "play",
    [string]$Data = "",
    [string]$VictoryArgs = "",
    [double]$SliceMinutes = 9.5,
    [int]$Gap = 20,
    # Seconds from launch to the heavy scene, counted toward the slice estimate.
    [int]$LoadSeconds = 45,
    [string]$WarmArms = "",
    [switch]$NoPreload,
    [switch]$DryRun
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $Exe) { $Exe = Join-Path $root "target\release\victory.exe" }
if (-not $Warm) { $Warm = $(if ($Mode -eq "FullRt") { 140 } else { 32 }) }
$rtEnv = $(if ($Mode -eq "FullRt") { "VICTORY_BVH_BUILDER=1;VICTORY_PLACED_ORDER=1" } else { "" })

$armList = @()
foreach ($a in $Arms) {
    $i = $a.IndexOf(':')
    $name = $(if ($i -ge 0) { $a.Substring(0, $i).Trim() } else { $a.Trim() })
    $env1 = $(if ($i -ge 0) { $a.Substring($i + 1).Trim() } else { "" })
    if (-not $name -or $name -notmatch '^[A-Za-z0-9_.-]+$') { throw "arm '$a': name must be letters, digits, _ . - (format name:NAME=value;...)" }
    $armList += [pscustomobject]@{ Name = $name; Env = (@($rtEnv, $env1) | Where-Object { $_ }) -join ';' }
}
if ($armList.Count -lt 1) { throw "no arms" }
if (@($armList.Name | Select-Object -Unique).Count -ne $armList.Count) { throw "arm names must differ" }

# The run list: optional warm runs, then interleaved rounds with the order rotated each round.
$jobs = @()
foreach ($w in ($WarmArms -split ',' | Where-Object { $_.Trim() })) {
    $arm = $armList | Where-Object { $_.Name -eq $w.Trim() }
    if (-not $arm) { throw "-WarmArms: no arm '$w'" }
    $jobs += [pscustomobject]@{ Round = 0; Arm = $arm.Name; Env = $arm.Env; Warm = 32; Window = 5; Measured = $false }
}
for ($r = 1; $r -le $Rounds; $r++) {
    for ($k = 0; $k -lt $armList.Count; $k++) {
        $arm = $armList[($k + $r - 1) % $armList.Count]
        $jobs += [pscustomobject]@{ Round = $r; Arm = $arm.Name; Env = $arm.Env; Warm = $Warm; Window = $Window; Measured = $true }
    }
}
# Slices under the budget (a single run longer than the budget gets a slice of its own and a warning).
$budget = $SliceMinutes * 60
$slices = @(); $cur = @(); $curSec = 0
foreach ($j in $jobs) {
    $sec = $j.Warm + $j.Window + $LoadSeconds
    if ($cur.Count -and $curSec + $sec -ge $budget) { $slices += , $cur; $cur = @(); $curSec = 0 }
    $cur += $j; $curSec += $sec
}
if ($cur.Count) { $slices += , $cur }
$totalSec = ($jobs | ForEach-Object { $_.Warm + $_.Window + $LoadSeconds } | Measure-Object -Sum).Sum

Write-Host ("Est. active run: {0:N0}m ({1} arms x {2} rounds{3}, {4} slice(s) under {5} min, {6} s gaps; preload not counted)" -f `
    ($totalSec / 60), $armList.Count, $Rounds, $(if ($WarmArms) { " + warm runs" } else { "" }), $slices.Count, $SliceMinutes, $Gap)
Write-Host "exe $Exe | mode $Mode (Warm $Warm, Window $Window) | preset $Preset"
foreach ($a in $armList) { Write-Host ("  arm {0,-12} env: {1}" -f $a.Name, $(if ($a.Env) { $a.Env } else { "(preset only)" })) }
for ($s = 0; $s -lt $slices.Count; $s++) {
    $sec = ($slices[$s] | ForEach-Object { $_.Warm + $_.Window + $LoadSeconds } | Measure-Object -Sum).Sum
    $names = ($slices[$s] | ForEach-Object { if ($_.Measured) { "r$($_.Round):$($_.Arm)" } else { "warm:$($_.Arm)" } }) -join ', '
    Write-Host ("  slice {0}: ~{1:N1} min  {2}" -f ($s + 1), ($sec / 60), $names)
    if ($sec -gt $budget) { Write-Warning "slice $($s + 1) is one run over the budget: needs approval (CLAUDE.md 10-Minute Pre-Run Gate)" }
}
if ($DryRun) { Write-Host "dry run: nothing started"; exit 0 }
if (-not (Test-Path $Exe)) { throw "no exe at $Exe" }
if (@($slices | Where-Object { (($_ | ForEach-Object { $_.Warm + $_.Window + $LoadSeconds } | Measure-Object -Sum).Sum) -gt $budget }).Count) {
    throw "a single run is over the -SliceMinutes budget: stop with Status: Needs Approval (CLAUDE.md)"
}

. (Join-Path $PSScriptRoot "gamelock.ps1")
$benchDir = Join-Path $root "bench"; New-Item -ItemType Directory -Force $benchDir | Out-Null
$stamp = (Get-Date).ToString("yyyyMMdd_HHmmss")
$csv = Join-Path $benchDir "ab_${stamp}_$Label.csv"
$resultsCsv = Join-Path $benchDir "results.csv"
$rows = @()
$first = -not $NoPreload
for ($s = 0; $s -lt $slices.Count; $s++) {
    if ($s -gt 0) { Write-Host "slice $s done: GAME_RUN.lock free for $Gap s"; Start-Sleep $Gap }
    Enter-GameLock -Owner "ab.ps1 $Label slice $($s + 1)/$($slices.Count)"
    try {
        foreach ($j in $slices[$s]) {
            $runLabel = $(if ($j.Measured) { "$Label-$($j.Arm)-r$($j.Round)" } else { "$Label-$($j.Arm)-warm" })
            Write-Host "--- $runLabel ($(Get-Date -Format HH:mm:ss))"
            $before = Get-Date
            $bargs = @{ Label = $runLabel; Exe = $Exe; Env = $j.Env; Warm = $j.Warm; Window = $j.Window; Preset = $Preset }
            if ($Data) { $bargs.Data = $Data }
            if ($VictoryArgs) { $bargs.VictoryArgs = $VictoryArgs }
            if ($first) { $bargs.AutoPreload = $true; $first = $false }
            & (Join-Path $PSScriptRoot "bench.ps1") @bargs | Out-Host
            if (-not $j.Measured) { continue }
            $res = $null
            if (Test-Path $resultsCsv) { $res = Import-Csv $resultsCsv | Where-Object { $_.label -eq $runLabel } | Select-Object -Last 1 }
            $logf = Get-ChildItem $benchDir -Filter "*_$runLabel.log" | Where-Object { $_.LastWriteTime -ge $before } | Sort-Object LastWriteTime | Select-Object -Last 1
            $row = [pscustomobject]@{ round = $j.Round; arm = $j.Arm; ms = $res.ms; prep = $res.prep; gpu_wait = $res.gpu_wait;
                back = $res.back; p90_ms = $res.p90_ms; draws = $res.draws; note = $(if ($res) { $res.note } else { "NO RESULT" }); log = $logf.FullName }
            $rows += $row
            $row | Export-Csv $csv -Append -NoTypeInformation
        }
    } finally { Exit-GameLock }
}

Write-Host "`n=== $Label summary ($csv) ==="
$baseMs = $null
foreach ($a in $armList) {
    $ok = @($rows | Where-Object { $_.arm -eq $a.Name -and $_.ms -and -not $_.note })
    $bad = @($rows | Where-Object { $_.arm -eq $a.Name }).Count - $ok.Count
    if (-not $ok.Count) { Write-Host ("  {0,-12} no valid rounds ({1} invalid)" -f $a.Name, $bad); continue }
    $med = { param($k) $v = @($ok | ForEach-Object { [double]$_.$k } | Sort-Object); if ($v.Count % 2) { $v[($v.Count - 1) / 2] } else { ($v[$v.Count / 2 - 1] + $v[$v.Count / 2]) / 2 } }
    $ms = & $med 'ms'
    if ($null -eq $baseMs) { $baseMs = $ms }
    Write-Host ("  {0,-12} median {1:N1} ms (prep {2:N1}, GPU wait {3:N1}, copy-back {4:N1}) over {5} rounds [{6}]{7}{8}" -f `
        $a.Name, $ms, (& $med 'prep'), (& $med 'gpu_wait'), (& $med 'back'), $ok.Count, (($ok | ForEach-Object { $_.ms }) -join ' / '),
        $(if ($ms -ne $baseMs) { "; {0:+0.0;-0.0} ms vs {1}" -f ($ms - $baseMs), $armList[0].Name } else { "" }),
        $(if ($bad) { "; $bad invalid/missing left out" } else { "" }))
}
