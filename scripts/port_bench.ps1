# Interleaved Series S benches of the 7900XTX port switches.
$old = "VICTORY_SAFE_COPY=0;VICTORY_FAST_CORES=0;VICTORY_FAST_SUBMITTER=0;VICTORY_PROCESS_PRIORITY=normal;VICTORY_EFFICIENCY_MODE=1"
$sets = @(
  @("p_old", $old),
  @("p_new", "VICTORY_PORT_NEW=1"),
  @("p_relaycopy", "VICTORY_RELAY_COPY=1")
)
foreach ($round in 1..3) { foreach ($s in $sets) {
  powershell -NoProfile -File (Join-Path $PSScriptRoot bench.ps1) -Label $s[0] -Env $s[1] -VictoryArgs "--console series-s"
} }
