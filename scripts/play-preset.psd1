# The ONE source of truth for the Play preset (the switches Neon plays with) and the older bench preset.
# Read with Import-PowerShellDataFile (data only, never executed) through scripts\gamelock.ps1 Get-Preset:
#   play-nezon.ps1 (-Preset play, the default; "coolfox" is kept as an old name for play),
#   bench.ps1 / shots.ps1 / ab.ps1 (-Preset play, the default; -Preset coolfox = the older bench set below),
#   capture.ps1 / replay.ps1 / trace.ps1 / rdcap.ps1 / pixcap.ps1 / nsys-trace.ps1 / vtune.ps1.
# Change the Play build here and nowhere else; a merge into unified updates BASELINE.md "Active switches".
@{
    Play = @{
        VICTORY_AMBIENT_AIR            = '1.5'
        VICTORY_TEXTURE_NO_WAIT        = '1'
        VICTORY_RELAY                  = '2'
        VICTORY_WIDE_BACK              = '1'
        VICTORY_CARD_REHASH_RUNS       = '1'
        VICTORY_JOIN_COPIES            = '1'
        VICTORY_INDIRECT_WINDOW        = '1'
        VICTORY_RELAY_COPY             = '1'
        VICTORY_CARD_STEPS             = '2'
        VICTORY_INDIRECT_BATCH         = '2'
        VICTORY_MAP_THREADS            = '1'
        VICTORY_CARD_AWAKE             = '1'
        VICTORY_SHOW_AFTER             = '1'
        VICTORY_AMBIENT                = '1.1'
        VICTORY_AMBIENT_SKY            = '3'
        VICTORY_AMBIENT_REFLECT_GLASS  = '1'
        VICTORY_AMBIENT_SPECULAR       = '0.8,0.6,3'
        SCARLETT_SKIP_TEX_MAP          = '1'
        SCARLETT_AOT_TEXTURES          = '3'
        VICTORY_THIN                   = '1'
        VICTORY_JOIN_PARTS             = '8'
        VICTORY_UPLOAD_AHEAD           = '1'
        VICTORY_LEVELS_ON_DEMAND       = '0'
        VICTORY_CARD_BUFFERS_MIN_KB    = '64'
        VICTORY_LOG                    = 'warn,victory_gpu::host=info'
        VICTORY_PIPELINE_BOOK          = '1'
        VICTORY_TEXTURE_ROOM_PERCENT   = '95'
        VICTORY_TEXTURE_STAGE_MS       = '40'
        VICTORY_TEXTURE_CATCHUP        = '0'
        VICTORY_PLACED_NORMAL          = '1'
        VICTORY_TAKE_BLOCKS            = '1'
        VICTORY_WC_NO_BACK             = '1'
        VICTORY_GPU_RO_SKIP            = '1'
        VICTORY_REFRESH_MEMO           = '2'
        VICTORY_MEMO_FINE              = '1'
        VICTORY_UPLOAD_GUARD           = '1'
        VICTORY_PLACED_COPIED          = '1'
        VICTORY_LOADING_WINDOW         = '1'
    }
    # bench.ps1 / shots.ps1's preset before 2026-12-02 (cool_fox's Play-VIctory.cmd set). It lacks 13 Play switches and
    # has LEVELS_ON_DEMAND=1: only for comparing with old bench\results.csv rows. Not the Play build.
    CoolFox = @{
        VICTORY_AMBIENT_AIR            = '1.5'
        VICTORY_TEXTURE_NO_WAIT        = '1'
        VICTORY_RELAY                  = '2'
        VICTORY_WIDE_BACK              = '1'
        VICTORY_CARD_REHASH_RUNS       = '1'
        VICTORY_JOIN_COPIES            = '1'
        VICTORY_INDIRECT_WINDOW        = '1'
        VICTORY_RELAY_COPY             = '1'
        VICTORY_CARD_STEPS             = '2'
        VICTORY_INDIRECT_BATCH         = '2'
        VICTORY_MAP_THREADS            = '1'
        VICTORY_CARD_AWAKE             = '1'
        VICTORY_SHOW_AFTER             = '1'
        VICTORY_AMBIENT                = '1.1'
        VICTORY_AMBIENT_SKY            = '3'
        VICTORY_AMBIENT_REFLECT_GLASS  = '1'
        VICTORY_AMBIENT_SPECULAR       = '0.8,0.6,3'
        VICTORY_THIN                   = '1'
        VICTORY_JOIN_PARTS             = '8'
        VICTORY_UPLOAD_AHEAD           = '1'
        VICTORY_LEVELS_ON_DEMAND       = '1'
        VICTORY_CARD_BUFFERS_MIN_KB    = '64'
    }
}
