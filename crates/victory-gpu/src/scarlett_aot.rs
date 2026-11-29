//! Scarlett AOT shader pack (GameBuild Phase 4a bridge): translations made
//! offline by `scarlett-shaders` into `aot_shaders.bin`, served instead of
//! translating at run time. Off unless `SCARLETT_AOT_SHADERS=1`.
//!
//! The pack records the translator fingerprint it was built with
//! (`victory_shader::emit::translation_fingerprint`: the translator's source
//! hash, every `VICTORY_*` switch it reads, and the host facts the device
//! gives it). It is used only when that matches this run's fingerprint
//! exactly; otherwise it is ignored with one warning. A container not in the
//! pack is logged once and translated as before.
//!
//! Pack: `SCARLETT_AOT_DIR` (default
//! `F:\ProjectModding\GameBuild\out\shaders`), file `aot_shaders.bin`.
//! Entries are this crate's own shader-cache encoding (`shader_cache::decode`).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use victory_shader::emit::HostShader;

struct Pack {
    map: memmap2::Mmap,
    keys: Vec<[u8; 8]>,
    offsets: Vec<u64>,
    sizes: Vec<u32>,
}

static PACK: OnceLock<Option<Pack>> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static MISSED: Mutex<Option<HashSet<[u8; 8]>>> = Mutex::new(None);

fn on() -> bool {
    std::env::var_os("SCARLETT_AOT_SHADERS").is_some_and(|v| v == "1")
}

fn open() -> Option<Pack> {
    let dir = std::env::var_os("SCARLETT_AOT_DIR").map_or_else(|| r"F:\ProjectModding\GameBuild\out\shaders".into(), std::path::PathBuf::from);
    let path = dir.join("aot_shaders.bin");
    let file = std::fs::File::open(&path)
        .inspect_err(|e| tracing::warn!(path = %path.display(), error = %e, "scarlett aot: no shader pack"))
        .ok()?;
    // SAFETY: read-only mapping; the pack is not written while the game runs.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    let word = |o: usize| map.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    if map.get(..4) != Some(b"SAOT") || word(4)? != 1 {
        tracing::warn!(path = %path.display(), "scarlett aot: not an SAOT v1 pack");
        return None;
    }
    let fl = word(8)? as usize;
    let fingerprint = map.get(12..12 + fl)?;
    // The device is made and its facts handed to the translator before the
    // first shader (shader_cache::build does the same probe).
    crate::descriptor::host::probe_view_limit();
    let ours = victory_shader::emit::translation_fingerprint();
    if fingerprint != ours.as_slice() {
        tracing::warn!(
            pack = %blake3::hash(fingerprint).to_hex(),
            ours = %blake3::hash(&ours).to_hex(),
            "scarlett aot: the pack was translated with another translator or other settings; not used"
        );
        return None;
    }
    let n = word(12 + fl)? as usize;
    let t = 16 + fl;
    let table = map.get(t..t + 24 * n)?;
    let (mut keys, mut offsets, mut sizes) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
    for r in table.chunks_exact(24) {
        keys.push(r[..8].try_into().unwrap());
        offsets.push(u64::from_le_bytes(r[8..16].try_into().unwrap()));
        sizes.push(u32::from_le_bytes(r[16..20].try_into().unwrap()));
    }
    tracing::info!(path = %path.display(), shaders = n, "scarlett aot: shader pack in use");
    Some(Pack { map, keys, offsets, sizes })
}

/// The offline translation of `container`, if the pack is on, matches this
/// run and holds it.
pub(crate) fn lookup(container: &[u8]) -> Option<HostShader> {
    if !on() {
        return None;
    }
    let pack = PACK.get_or_init(open).as_ref()?;
    let key: [u8; 8] = blake3::hash(container).as_bytes()[..8].try_into().unwrap();
    match pack.keys.binary_search(&key) {
        Ok(i) => {
            let o = pack.offsets[i] as usize;
            let shader = pack.map.get(o..o + pack.sizes[i] as usize).and_then(crate::shader_cache::decode_entry);
            if shader.is_some() {
                let n = HITS.fetch_add(1, Ordering::Relaxed) + 1;
                // The caller logs "shader translated" for every shader it
                // gets, from the pack or not; these lines count the pack's.
                if n == 1 || n == 100 || n.is_multiple_of(1000) {
                    tracing::info!(hits = n, misses = MISSES.load(Ordering::Relaxed), "scarlett aot: shaders served from the pack (not translated)");
                }
            }
            shader
        }
        Err(_) => {
            MISSES.fetch_add(1, Ordering::Relaxed);
            let mut seen = MISSED.lock().unwrap_or_else(|e| e.into_inner());
            if seen.get_or_insert_with(HashSet::new).insert(key) {
                let hash: String = key.iter().map(|b| format!("{b:02x}")).collect();
                tracing::info!(hash, "scarlett aot: shader not in the pack; translating at run time");
            }
            None
        }
    }
}

/// Pack hits and misses since the start (for a summary line; unused yet).
#[allow(dead_code)]
pub fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}
