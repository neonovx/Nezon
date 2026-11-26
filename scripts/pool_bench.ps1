# Texture pool on/off, interleaved, Series S. bench.ps1 waits for GAME_RUN.lock.
foreach ($round in 1..2) {
  powershell -NoProfile -File (Join-Path $PSScriptRoot bench.ps1) -Label p_pool -Env "VICTORY_PORT_NEW=1" -VictoryArgs "--console series-s"
  powershell -NoProfile -File (Join-Path $PSScriptRoot bench.ps1) -Label p_nopool -Env "VICTORY_TEXTURE_POOL=0" -VictoryArgs "--console series-s"
}
