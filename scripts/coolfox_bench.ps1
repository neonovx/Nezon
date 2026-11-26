# Three-way Series S bench: Nezon master, cool_fox settings (Nezon's visual
# fixes off), Nezon-on-cool_fox. A warm-up run first (shader cache), then
# -Rounds interleaved rounds.
param([int]$Rounds = 2)
$here = $PSScriptRoot
$master = "F:\ProjectModding\Nezon-main\target\diag\victory.exe"
$branch = Join-Path (Split-Path $here -Parent) "target\diag\victory.exe"
$va = "--console series-s"
& "$here\bench.ps1" -Label warmup-nezon-coolfox -Exe $branch -VictoryArgs $va -Preset coolfox
for ($r = 1; $r -le $Rounds; $r++) {
    & "$here\bench.ps1" -Label "master-r$r" -Exe $master -VictoryArgs $va -Preset none
    & "$here\bench.ps1" -Label "coolfox-plain-r$r" -Exe $branch -VictoryArgs $va -Preset coolfox `
        -Env "VICTORY_WAVE_WIDE=0;VICTORY_SPLIT_GROUPS=0;VICTORY_BVH_PASSES=1"
    & "$here\bench.ps1" -Label "nezon-coolfox-r$r" -Exe $branch -VictoryArgs $va -Preset coolfox
}
