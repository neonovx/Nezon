# Series X bench of this build: a warm-up, then -Rounds runs, plus one
# Series S run for reference.
param([int]$Rounds = 2)
$here = $PSScriptRoot
$exe = Join-Path (Split-Path $here -Parent) "target\diag\victory.exe"
& "$here\bench.ps1" -Label warmup-x -Exe $exe -Preset coolfox
for ($r = 1; $r -le $Rounds; $r++) {
    & "$here\bench.ps1" -Label "series-x-r$r" -Exe $exe -Preset coolfox
}
& "$here\bench.ps1" -Label "series-s-ref" -Exe $exe -Preset coolfox -VictoryArgs "--console series-s"
