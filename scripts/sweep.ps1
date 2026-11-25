# Unattended sweep: benchmarks each switch set in -List (default
# scripts\sweep_switches.txt, lines "label  NAME=value;NAME=value") with
# bench.ps1, -Repeats times each, with baseline runs before, between and after,
# then ranks them by median frame time against the baselines' median.
# Takes turns on the GPU through GAME_RUN.lock (bench.ps1 waits for it).
param(
    [string]$List = "",
    [int]$Repeats = 2,
    [string]$Exe = ""
)
$root = Split-Path $PSScriptRoot -Parent
if (-not $List) { $List = Join-Path $PSScriptRoot "sweep_switches.txt" }
$sets = Get-Content $List | Where-Object { $_ -match '^\s*[^#\s]' } | ForEach-Object {
    $label, $envs = ($_.Trim() -split '\s+', 2); [pscustomobject]@{ Label = $label; Env = "$envs" }
}
$tag = (Get-Date).ToString("MMdd_HHmm")
$bench = Join-Path $PSScriptRoot "bench.ps1"
$extra = @(); if ($Exe) { $extra = @("-Exe", $Exe) }
$runs = @()
$order = @([pscustomobject]@{ Label = "base"; Env = "" })
$half = [int]($sets.Count / 2)
for ($i = 0; $i -lt $sets.Count; $i++) {
    $order += $sets[$i]
    if ($i + 1 -eq $half) { $order += [pscustomobject]@{ Label = "base"; Env = "" } }
}
$order += [pscustomobject]@{ Label = "base"; Env = "" }
foreach ($r in 1..$Repeats) {
    foreach ($s in $order) {
        $label = "sweep${tag}_$($s.Label)"
        Write-Output "== $label $($s.Env)"
        $envArg = @(); if ($s.Env) { $envArg = @("-Env", $s.Env) }
        & powershell -ExecutionPolicy Bypass -File $bench -Label $label @envArg @extra
    }
}
python -I (Join-Path $PSScriptRoot "sweep_rank.py") (Join-Path $root "bench\results.csv") "sweep${tag}_"
