# Series X on one build (default: Nezon-main's diag) with switch variants,
# interleaved, -Rounds rounds. -Variants: "label=ENV;ENV|label2=ENV".
# The variant "base=" (no switches) is always run first in each round.
param([int]$Rounds = 2, [string]$Variants = "", [string]$Exe = "F:\ProjectModding\Nezon-main\target\diag\victory.exe", [string]$VictoryArgs = "")
$here = $PSScriptRoot
$list = @(,@("base", "")) + @($Variants -split '\|' | Where-Object { $_ } | ForEach-Object { $k, $v = $_ -split '=', 2; ,@($k, $v) })
for ($r = 1; $r -le $Rounds; $r++) {
    foreach ($p in $list) { & "$here\bench.ps1" -Label "$($p[0])-r$r" -Exe $Exe -Preset coolfox -Env $p[1] -VictoryArgs $VictoryArgs }
}
