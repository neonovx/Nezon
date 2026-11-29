//! GameBuild texture overlay (Phase 4b) and read probe. Off by default.
//!
//! `SCARLETT_AOT_TEXTURES`:
//! - `1`: observe only (dstorage counts the title's `.ttpf` chunk reads).
//! - `2`: verify. As each `.ttpf` chunk lands, remember which title
//!   addresses show which bytes of the pack. When a title texture is
//!   detiled, find the pack texture starting at its address and compare the
//!   detiled bytes with GameBuild's shard (the same texture detiled offline).
//!   Changes nothing; counts matches and mismatches.
//! - `3`: use. As 2, but a texture whose smallest level matches the shard
//!   takes every level from the shard instead of detiling title memory. On
//!   any doubt (no landing, other size, smallest level differs) the texture
//!   is detiled as before.
//!
//! `SCARLETT_READ_PROBE=1` (measurement only): after a title texture is
//! detiled, its first 4 KiB page gets PAGE_GUARD; the first access to it
//! (read or write) is counted as the title's (instruction in the title's
//! image) or the runtime's, and the guard clears itself. Answers whether the
//! title's CPU reads texture memory, which skipping its host mappings needs.
//!
//! Inputs: `SCARLETT_ASSET_DIR` (default
//! `F:\ProjectModding\GameBuild\out\assets\shards`: index.bin, packs.json,
//! shard_NNNN.bin) and `SCARLETT_GAME_DIR` (default `F:\xboxgame1234`, for
//! the packs' chunk tables and texture records). Formats: GameBuild
//! `crates/scarlett-assets/src/shards.rs` and `ttdb.rs` (a port of
//! CodeWalker6 `Rpf9Ttdb.cs`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::windows::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use victory_formats::texture::{Desc, Dimension};

pub fn mode() -> u8 {
    static M: OnceLock<u8> = OnceLock::new();
    *M.get_or_init(|| std::env::var("SCARLETT_AOT_TEXTURES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

fn probe_on() -> bool {
    static P: OnceLock<bool> = OnceLock::new();
    *P.get_or_init(|| std::env::var_os("SCARLETT_READ_PROBE").is_some_and(|v| v == "1"))
}

/// Whether anything here wants staging to call in.
pub(crate) fn wants_staging() -> bool {
    mode() >= 2 || probe_on()
}

// ------------------------------------------------------------------ counters

static C: [AtomicU64; 20] = [const { AtomicU64::new(0) }; 20];
const LANDED: usize = 0; // chunk landings recorded
const ASKED: usize = 1; // textures detiled while the overlay was on
const NO_LANDING: usize = 2; // address not shown by any landed chunk
const NO_RECORD: usize = 3; // no pack texture starts there
const OTHER_SIZE: usize = 4; // pack texture of another size or level count
const NOT_IN_SHARD: usize = 5; // fallback_runtime in the index
const SAME: usize = 6; // verify: shard equals the detiled bytes
const DIFFERENT: usize = 7; // verify: they differ
const USED: usize = 8; // mode 3: levels taken from the shard
const PROBES: usize = 9; // probes armed
const TITLE_TOUCH: usize = 10; // first access by title code
const RUNTIME_TOUCH: usize = 11; // first access by the runtime
const DIFF_LEVEL0: usize = 12; // verify: the largest level differs
const DIFF_SMALL_ONLY: usize = 13; // verify: only levels of 16x16 blocks or less differ
const DIFF_TITLE_ZERO: usize = 14; // verify: a differing level is all zero in title memory
const DUMPED: usize = 15;
const NOT_STREAMED: usize = 16; // verify: levels skipped, their pages not landed yet
const PREFETCH_QUEUED: usize = 17; // textures whose shard bytes were asked ahead
const PREFETCH_DROPPED: usize = 18; // not asked: the prefetch budget was full
const PREFETCH_BYTES: usize = 19; // bytes asked ahead

fn add(i: usize) {
    C[i].fetch_add(1, Ordering::Relaxed);
}

/// Called once per presented frame: one line every 120 frames.
pub fn tick() {
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    crate::scarlett_skip::tick();
    if !wants_staging() {
        return;
    }
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if !frame.is_multiple_of(120) {
        return;
    }
    let v: Vec<u64> = C.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    tracing::info!(
        frame,
        landed = v[LANDED],
        asked = v[ASKED],
        no_landing = v[NO_LANDING],
        no_record = v[NO_RECORD],
        other_size = v[OTHER_SIZE],
        not_in_shard = v[NOT_IN_SHARD],
        same = v[SAME],
        different = v[DIFFERENT],
        used = v[USED],
        probes = v[PROBES],
        title_touch = v[TITLE_TOUCH],
        runtime_touch = v[RUNTIME_TOUCH],
        diff_level0 = v[DIFF_LEVEL0],
        diff_small_only = v[DIFF_SMALL_ONLY],
        diff_title_zero = v[DIFF_TITLE_ZERO],
        levels_not_streamed = v[NOT_STREAMED],
        prefetch_queued = v[PREFETCH_QUEUED],
        prefetch_dropped = v[PREFETCH_DROPPED],
        prefetch_mib = v[PREFETCH_BYTES] >> 20,
        "scarlett textures (mode {})",
        mode()
    );
}

// ------------------------------------------------------------------ index and packs

struct Rec {
    status: u8,
    fmt: u32,
    w: u32,
    h: u32,
    mips: u32,
    shard: u32,
    offset: u64,
    size: u64,
}

struct PackInfo {
    /// chunk file offset -> (first page, end page)
    chunks: HashMap<u64, (u64, u64)>,
    /// first page -> (key, w, h, mips, fmt, 64 KiB tiles)
    by_page: HashMap<u64, (u64, u32, u32, u32, u32, bool)>,
    /// The keys of `by_page`, sorted: the textures a chunk's pages start.
    starts: Vec<u64>,
}

struct Overlay {
    dir: PathBuf,
    game: PathBuf,
    packs: Vec<String>,
    index: HashMap<(u16, u64), Rec>,
    infos: Mutex<HashMap<u16, Option<std::sync::Arc<PackInfo>>>>,
    /// title address -> (bytes, pack, byte offset in the pack's virtual pages)
    shown: RwLock<BTreeMap<usize, (usize, u16, u64)>>,
    /// Shards mapped read-only (address space only: no commit charge, and
    /// their pages are the file cache's, which Windows takes back as needed).
    shards: Mutex<HashMap<u32, Option<&'static [u8]>>>,
}

fn overlay() -> Option<&'static Overlay> {
    static O: OnceLock<Option<Overlay>> = OnceLock::new();
    O.get_or_init(|| {
        if mode() < 2 {
            return None;
        }
        let dir = std::env::var_os("SCARLETT_ASSET_DIR").map_or_else(|| r"F:\ProjectModding\GameBuild\out\assets\shards".into(), PathBuf::from);
        let game = std::env::var_os("SCARLETT_GAME_DIR").map_or_else(|| r"F:\xboxgame1234".into(), PathBuf::from);
        let b = std::fs::read(dir.join("index.bin"))
            .inspect_err(|e| tracing::warn!(error = %e, "scarlett textures: no index.bin; overlay off"))
            .ok()?;
        let w = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        if b.len() < 16 || &b[..4] != b"STXI" || w(4) != 1 || w(8) != 48 {
            tracing::warn!("scarlett textures: index.bin is not STXI v1; overlay off");
            return None;
        }
        let n = w(12) as usize;
        let mut index = HashMap::with_capacity(n);
        for i in 0..n {
            let r = &b[16 + 48 * i..16 + 48 * (i + 1)];
            let u = |o: usize| u32::from_le_bytes(r[o..o + 4].try_into().unwrap());
            index.insert(
                (u16::from_le_bytes([r[8], r[9]]), u64::from_le_bytes(r[0..8].try_into().unwrap())),
                Rec {
                    status: r[10],
                    mips: u32::from(r[11]),
                    fmt: u(12),
                    w: u(16),
                    h: u(20),
                    shard: u(24),
                    offset: u64::from_le_bytes(r[32..40].try_into().unwrap()),
                    size: u64::from_le_bytes(r[40..48].try_into().unwrap()),
                },
            );
        }
        let packs: Vec<String> = std::fs::read_to_string(dir.join("packs.json"))
            .ok()
            .and_then(|t| {
                // {"packs":[{"id":0,"path":"data\\ttdb\\...","textures":N},...],...}
                let mut out = Vec::new();
                let mut rest = t.as_str();
                while let Some(p) = rest.find("\"path\": \"") {
                    let s = &rest[p + 9..];
                    let e = s.find('"')?;
                    out.push(s[..e].replace("\\\\", "\\").to_ascii_lowercase());
                    rest = &s[e..];
                }
                Some(out)
            })
            .unwrap_or_default();
        tracing::info!(textures = n, packs = packs.len(), "scarlett textures: shard index loaded (mode {})", mode());
        Some(Overlay { dir, game, packs, index, infos: Mutex::new(HashMap::new()), shown: RwLock::new(BTreeMap::new()), shards: Mutex::new(HashMap::new()) })
    })
    .as_ref()
}

fn read_at(f: &std::fs::File, off: u64, n: usize) -> Option<Vec<u8>> {
    let mut b = vec![0u8; n];
    let mut done = 0;
    while done < n {
        let k = f.seek_read(&mut b[done..], off + done as u64).ok()?;
        if k == 0 {
            return None;
        }
        done += k;
    }
    Some(b)
}

/// The pack's chunk table and texture records (Rpf9Ttdb.cs layout; the
/// ETPF index is read when it lies in stored chunks, as in every pack seen).
fn pack_info(o: &Overlay, pack: u16) -> Option<std::sync::Arc<PackInfo>> {
    let mut g = o.infos.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(v) = g.get(&pack) {
        return v.clone();
    }
    let load = || -> Option<PackInfo> {
        let f = std::fs::File::open(o.game.join(o.packs.get(pack as usize)?)).ok()?;
        let head = read_at(&f, 0, 16)?;
        if &head[..4] != b"RDS5" {
            return None;
        }
        let n = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
        let tab = read_at(&f, 16, 8 * n)?;
        let e: Vec<u64> = (0..n).map(|i| u64::from_le_bytes(tab[8 * i..8 * i + 8].try_into().unwrap())).collect();
        let off = |i: usize| (e[i] & 0x3ff_ffff) << 8;
        let page = |i: usize| (e[i] >> 30) & 0x3f_ffff;
        let codec = |i: usize| ((e[i] >> 26) & 15) as u8;
        let pad = |i: usize| e[i] >> 52;
        let chunks = (0..n - 1).map(|i| (off(i), (page(i), page(i + 1)))).collect();
        // Read virtual bytes [0, len) from stored chunks.
        let read_virtual = |len: usize| -> Option<Vec<u8>> {
            let mut out = Vec::with_capacity(len);
            let mut i = 0;
            while out.len() < len && i < n - 1 {
                if codec(i) != 0 {
                    return None;
                }
                let csize = (off(i + 1) - off(i) - pad(i)) as usize;
                out.extend(read_at(&f, off(i), csize)?);
                i += 1;
            }
            (out.len() >= len).then(|| {
                out.truncate(len);
                out
            })
        };
        let eh = read_virtual(16)?;
        if &eh[..4] != b"ETPF" {
            return None;
        }
        let cnt = u32::from_le_bytes(eh[8..12].try_into().unwrap()) as usize;
        let hdr = read_virtual(16 + 24 * cnt)?;
        let mut by_page = HashMap::with_capacity(cnt);
        for i in 0..cnt {
            let a = u64::from_le_bytes(hdr[16 + 16 * i..24 + 16 * i].try_into().unwrap());
            let q1 = u64::from_le_bytes(hdr[24 + 16 * i..32 + 16 * i].try_into().unwrap());
            let key = u64::from_le_bytes(hdr[16 + 16 * cnt + 8 * i..24 + 16 * cnt + 8 * i].try_into().unwrap());
            let w = (a & 0x3fff) as u32 + 1;
            let h = ((a >> 14) & 0x3fff) as u32 + 1;
            let mips = ((a >> 28) & 15) as u32 + ((a >> 32) & 7) as u32;
            let full = 32 - w.max(h).leading_zeros();
            by_page.insert(q1 & 0x1f_ffff, (key, w, h, mips.min(full).max(1), ((a >> 35) & 0x7f) as u32, (a >> 56) & 7 == 0));
        }
        let mut starts: Vec<u64> = by_page.keys().copied().collect();
        starts.sort_unstable();
        Some(PackInfo { chunks, by_page, starts })
    };
    let v = load().map(std::sync::Arc::new);
    if v.is_none() {
        tracing::warn!(pack, "scarlett textures: pack tables not readable; its textures fall back");
    }
    g.insert(pack, v.clone());
    v
}

/// Which pack a title path names (longest suffix match, so
/// `pack\core_restofworld\data\ttdb\...` beats `data\ttdb\...`).
fn pack_of(o: &Overlay, path: &str) -> Option<u16> {
    let p = path.to_ascii_lowercase().replace('/', "\\").replace("\\.\\", "\\");
    o.packs
        .iter()
        .enumerate()
        .filter(|(_, q)| p.ends_with(&format!("\\{q}")) || p == **q)
        .max_by_key(|(_, q)| q.len())
        .map(|(i, _)| i as u16)
}

/// A `.ttpf` request finished: `file_offset` names the chunk; `pieces` are
/// (byte offset in the request's output, title address, bytes), one per
/// title view of each destination page.
pub fn landed(path: &str, file_offset: u64, pieces: &[(usize, usize, usize)]) {
    let Some(o) = overlay() else { return };
    let Some(pack) = pack_of(o, path) else { return };
    let Some(info) = pack_info(o, pack) else { return };
    let Some(&(first_page, end_page)) = info.chunks.get(&file_offset) else { return };
    let base = first_page * 4096;
    let mut g = o.shown.write().unwrap_or_else(|e| e.into_inner());
    for &(at, va, n) in pieces {
        // Drop older pieces this one covers (the title reuses addresses).
        let stale: Vec<usize> = g.range(va..va + n).map(|(&k, _)| k).collect();
        for k in stale {
            g.remove(&k);
        }
        g.insert(va, (n, pack, base + at as u64));
    }
    drop(g);
    add(LANDED);
    if prefetch_on() {
        prefetch_chunk(o, pack, &info, first_page, end_page);
    }
}

/// Shard `shard`, mapped read-only for the rest of the run.
fn shard_map(o: &Overlay, shard: u32) -> Option<&'static [u8]> {
    let mut g = o.shards.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = g.get(&shard) {
        return *m;
    }
    let m = std::fs::File::open(o.dir.join(format!("shard_{shard:04}.bin")))
        .ok()
        // SAFETY: GameBuild's output, written once and not changed while the
        // runtime runs (a shard is rewritten only by a scarlett-assets run).
        .and_then(|f| unsafe { memmap2::Mmap::map(&f) }.ok())
        .map(|m| &**Box::leak(Box::new(m)));
    if m.is_none() {
        tracing::warn!(shard, "scarlett textures: shard not mapped; its textures fall back");
    }
    g.insert(shard, m);
    m
}

// ------------------------------------------------------------------ prefetch

/// `SCARLETT_TEX_PREFETCH=0` turns off reading ahead (on with modes 2 and 3).
fn prefetch_on() -> bool {
    static P: OnceLock<bool> = OnceLock::new();
    *P.get_or_init(|| std::env::var_os("SCARLETT_TEX_PREFETCH").is_none_or(|v| v != "0"))
}

/// Bytes asked ahead and not yet handed to Windows: at most
/// `SCARLETT_PREFETCH_MB` (256 unless set). A landing over budget is not
/// asked ahead; its texture is read when it is detiled, as before.
static IN_FLIGHT: AtomicU64 = AtomicU64::new(0);

fn budget() -> u64 {
    static B: OnceLock<u64> = OnceLock::new();
    *B.get_or_init(|| std::env::var("SCARLETT_PREFETCH_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(256u64) << 20)
}

/// The prefetch thread's queue (byte ranges of mapped shards).
fn prefetcher() -> &'static std::sync::mpsc::Sender<&'static [u8]> {
    static Q: OnceLock<std::sync::mpsc::Sender<&'static [u8]>> = OnceLock::new();
    Q.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<&'static [u8]>();
        let _ = std::thread::Builder::new().name("scarlett prefetch".into()).spawn(move || {
            use windows_sys::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: a plain call on our own thread.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            while let Ok(first) = rx.recv() {
                let mut batch = vec![first];
                while batch.len() < 64 {
                    match rx.try_recv() {
                        Ok(r) => batch.push(r),
                        Err(_) => break,
                    }
                }
                let ranges: Vec<WIN32_MEMORY_RANGE_ENTRY> = batch
                    .iter()
                    .map(|r| WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: r.as_ptr() as *mut _, NumberOfBytes: r.len() })
                    .collect();
                // SAFETY: ranges of read-only file views that stay mapped for
                // the run. Windows reads them into the file cache (not this
                // process's working set, and no commit charge).
                unsafe { PrefetchVirtualMemory(GetCurrentProcess(), ranges.len(), ranges.as_ptr(), 0) };
                let bytes: u64 = batch.iter().map(|r| r.len() as u64).sum();
                IN_FLIGHT.fetch_sub(bytes, Ordering::Relaxed);
            }
        });
        tx
    })
}

/// A chunk of `pack` landed: ask Windows ahead for the shard bytes of the
/// textures that start in its pages, so that detiling finds them in memory.
fn prefetch_chunk(o: &Overlay, pack: u16, info: &PackInfo, first_page: u64, end_page: u64) {
    let from = info.starts.partition_point(|&p| p < first_page);
    for &page in info.starts[from..].iter().take_while(|&&p| p < end_page) {
        let Some(&(key, ..)) = info.by_page.get(&page) else { continue };
        let Some(r) = o.index.get(&(pack, key)) else { continue };
        if r.status != 0 || r.size == 0 {
            continue;
        }
        let Some(m) = shard_map(o, r.shard) else { continue };
        let Some(bytes) = m.get(r.offset as usize..(r.offset + r.size) as usize) else { continue };
        if IN_FLIGHT.fetch_add(r.size, Ordering::Relaxed) + r.size > budget() {
            IN_FLIGHT.fetch_sub(r.size, Ordering::Relaxed);
            add(PREFETCH_DROPPED);
            continue;
        }
        if prefetcher().send(bytes).is_err() {
            IN_FLIGHT.fetch_sub(r.size, Ordering::Relaxed);
            continue;
        }
        add(PREFETCH_QUEUED);
        C[PREFETCH_BYTES].fetch_add(r.size, Ordering::Relaxed);
    }
}
/// A pack texture found for a title texture.
pub(crate) struct Hit {
    /// The shard's linear mip chain, mip 0 first (in the mapped shard).
    pub chain: &'static [u8],
    pack: u16,
    virt: u64,
    big: bool,
}

/// The shard's linear mip chain (mip 0 first) for the title texture at
/// `address`, when the pack texture that starts there has this size.
pub(crate) fn shard_chain(address: usize, desc: &Desc) -> Option<Hit> {
    let o = overlay()?;
    add(ASKED);
    if desc.dimension != Dimension::Tex2d || desc.depth != 1 {
        add(OTHER_SIZE);
        return None;
    }
    let (pack, virt) = {
        let g = o.shown.read().unwrap_or_else(|e| e.into_inner());
        match g.range(..=address).next_back() {
            Some((&va, &(n, pack, virt))) if address < va + n => (pack, virt + (address - va) as u64),
            _ => {
                add(NO_LANDING);
                return None;
            }
        }
    };
    if !virt.is_multiple_of(4096) {
        add(NO_RECORD);
        return None;
    }
    let info = pack_info(o, pack)?;
    let Some(&(key, w, h, mips, _, big)) = info.by_page.get(&(virt / 4096)) else {
        add(NO_RECORD);
        return None;
    };
    if w != desc.width || h != desc.height || mips != desc.mips {
        add(OTHER_SIZE);
        return None;
    }
    let Some(r) = o.index.get(&(pack, key)) else {
        add(NO_RECORD);
        return None;
    };
    if r.status != 0 || r.w != w || r.h != h || r.mips != mips {
        add(NOT_IN_SHARD);
        return None;
    }
    let _ = r.fmt;
    let m = shard_map(o, r.shard)?;
    Some(Hit { chain: m.get(r.offset as usize..(r.offset + r.size) as usize)?, pack, virt, big })
}

/// Tile bit patterns of the pack's texture layout (GameBuild ttdb.rs, from
/// CodeWalker6 Rpf9Texture.PAT / Rpf9Ttdb.PAT64).
fn pattern(bpe: u32, big: bool) -> Option<&'static str> {
    Some(match (big, bpe) {
        (false, 1) => "xxxxyyyyyxyx",
        (false, 2) => "xxxyyyxyxyx",
        (false, 4) => "xxyyyxyxyx",
        (false, 8) => "xyyxxyxyx",
        (false, 16) => "yyxxyxyx",
        (true, 8) => "xyxxyyxyxyxyx",
        (true, 16) => "xyxyyxyxyxyx",
        _ => return None,
    })
}

/// Whether every 4 KiB page that holds level `mip` in the pack's tiled
/// layout has landed at this texture's addresses (DirectStorage wrote it
/// there). Levels the title has not streamed in yet hold zeros or another
/// texture's bytes, and are not compared.
pub(crate) fn level_streamed(hit: &Hit, address: usize, desc: &Desc, mip: u32) -> bool {
    let Some(o) = overlay() else { return false };
    let Some(p) = pattern(desc.element_bytes, hit.big) else { return false };
    let tile = 1usize << (p.len() + desc.element_bytes.trailing_zeros() as usize);
    let tw = 1usize << p.bytes().filter(|&c| c == b'x').count();
    let th = 1usize << p.bytes().filter(|&c| c == b'y').count();
    let mips = desc.mips as usize;
    let dims = |m: usize| {
        let bw = (desc.width >> m).max(1).div_ceil(desc.block) as usize;
        let bh = (desc.height >> m).max(1).div_ceil(desc.block) as usize;
        (bw, bh)
    };
    let intail = |m: usize| {
        let (bw, bh) = dims(m);
        mips > 1 && bw <= tw / 2 && bh <= th
    };
    let any = (0..mips).any(intail);
    let m = mip as usize;
    let range = if intail(m) {
        (0, tile)
    } else {
        let mut at = if any { tile } else { 0 };
        let mut found = (0, 0);
        for k in (0..mips).rev() {
            if intail(k) {
                continue;
            }
            let (bw, bh) = dims(k);
            let size = bw.div_ceil(tw) * bh.div_ceil(th) * tile;
            if k == m {
                found = (at, at + size);
            }
            at += size;
        }
        found
    };
    if range.1 <= range.0 {
        return false;
    }
    let g = o.shown.read().unwrap_or_else(|e| e.into_inner());
    (range.0..range.1).step_by(4096).all(|off| {
        let a = address + off;
        matches!(g.range(..=a).next_back(), Some((&va, &(n, pack, virt))) if a < va + n && pack == hit.pack && virt + (a - va) as u64 == hit.virt + off as u64)
    })
}

pub(crate) fn not_streamed() {
    add(NOT_STREAMED);
}

/// Bytes of level `mip` in a linear chain of this texture.
pub(crate) fn level_range(desc: &Desc, mip: u32) -> (usize, usize, usize, usize) {
    let mut at = 0usize;
    let dims = |m: u32| {
        let bw = (desc.width >> m).max(1).div_ceil(desc.block) as usize;
        let bh = (desc.height >> m).max(1).div_ceil(desc.block) as usize;
        (bw, bh)
    };
    for m in 0..mip {
        let (bw, bh) = dims(m);
        at += bw * bh * desc.element_bytes as usize;
    }
    let (bw, bh) = dims(mip);
    let row = bw * desc.element_bytes as usize;
    (at, row, bh, row * bh)
}

pub(crate) fn verified(same: bool) {
    add(if same { SAME } else { DIFFERENT });
}

/// `SCARLETT_TEX_DUMP=<dir>`: the first 40 differing textures are written there.
pub(crate) fn want_dump() -> bool {
    dump_dir().is_some() && C[DUMPED].load(Ordering::Relaxed) < 40
}

fn dump_dir() -> Option<&'static PathBuf> {
    static D: OnceLock<Option<PathBuf>> = OnceLock::new();
    D.get_or_init(|| std::env::var_os("SCARLETT_TEX_DUMP").map(PathBuf::from)).as_ref()
}

/// Verify detail for a texture whose levels differ (bit = level).
pub(crate) fn diff_detail(address: usize, desc: &Desc, diff: u64, zero: u64, shard: Option<&[u8]>, title: Option<&[u8]>) {
    if diff & 1 != 0 {
        add(DIFF_LEVEL0);
    }
    let small = (0..desc.mips.min(64)).filter(|&m| diff & (1 << m) != 0).all(|m| {
        let (_, row, rows, _) = level_range(desc, m);
        row / desc.element_bytes as usize <= 16 && rows <= 16
    });
    if small {
        add(DIFF_SMALL_ONLY);
    }
    if zero != 0 {
        add(DIFF_TITLE_ZERO);
    }
    let (Some(dir), Some(s), Some(t)) = (dump_dir(), shard, title) else { return };
    let n = C[DUMPED].fetch_add(1, Ordering::Relaxed);
    if n >= 40 {
        return;
    }
    let _ = std::fs::create_dir_all(dir);
    let stem = dir.join(format!("{n:02}_{address:x}"));
    let _ = std::fs::write(stem.with_extension("shard.bin"), s);
    let _ = std::fs::write(stem.with_extension("title.bin"), t);
    let _ = std::fs::write(
        stem.with_extension("json"),
        format!(
            "{{\"address\":\"{address:#x}\",\"width\":{},\"height\":{},\"mips\":{},\"element_bytes\":{},\"block\":{},\"swizzle\":{},\"diff_mask\":\"{diff:#x}\",\"zero_mask\":\"{zero:#x}\"}}",
            desc.width, desc.height, desc.mips, desc.element_bytes, desc.block, desc.swizzle.0
        ),
    );
    add(DUMPED);
}

pub(crate) fn used() {
    add(USED);
}

// ------------------------------------------------------------------ read probe

static ARMED: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();

fn armed() -> &'static Mutex<HashSet<usize>> {
    ARMED.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Arms the probe on the texture memory's first 4 KiB page (once at a time).
pub(crate) fn probe(address: usize) {
    if !probe_on() || address == 0 {
        return;
    }
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, PAGE_GUARD, VirtualProtect, VirtualQuery};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: registers our handler first; it only looks at guard-page
        // exceptions on pages we armed.
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(1, Some(on_guard)) };
    });
    let page = address & !0xfff;
    let mut set = armed().lock().unwrap_or_else(|e| e.into_inner());
    if set.contains(&page) || set.len() >= 8192 {
        return;
    }
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query and a protection change of title memory we know.
    unsafe {
        if VirtualQuery(page as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) == 0 || mbi.Protect == 0 || mbi.Protect & PAGE_GUARD != 0 {
            return;
        }
        let mut old = 0;
        if VirtualProtect(page as *const _, 4096, mbi.Protect | PAGE_GUARD, &mut old) == 0 {
            return;
        }
    }
    set.insert(page);
    add(PROBES);
}

unsafe extern "system" fn on_guard(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    const STATUS_GUARD_PAGE_VIOLATION: i32 = 0x8000_0001_u32 as i32;
    const CONTINUE_EXECUTION: i32 = -1;
    const CONTINUE_SEARCH: i32 = 0;
    // SAFETY: the system passes a valid record.
    let r = unsafe { &*(*info).ExceptionRecord };
    if r.ExceptionCode != STATUS_GUARD_PAGE_VIOLATION || r.NumberParameters < 2 {
        return CONTINUE_SEARCH;
    }
    let page = r.ExceptionInformation[1] & !0xfff;
    // (Never held across anything that touches an armed page.)
    let mut set = armed().lock().unwrap_or_else(|e| e.into_inner());
    if !set.remove(&page) {
        return CONTINUE_SEARCH;
    }
    drop(set);
    // The guard cleared itself; the access runs again.
    add(if crate::scarlett_mem::in_title_pc(r.ExceptionAddress as usize) { TITLE_TOUCH } else { RUNTIME_TOUCH });
    CONTINUE_EXECUTION
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_formats::texture::Swizzle;

    #[test]
    fn levels_are_packed_mip_0_first() {
        // 256x256 BC1: 8-byte blocks of 4x4 texels.
        let desc = Desc { dimension: Dimension::Tex2d, width: 256, height: 256, depth: 1, mips: 9, element_bytes: 8, block: 4, samples: 1, swizzle: Swizzle(0) };
        assert_eq!(level_range(&desc, 0), (0, 64 * 8, 64, 64 * 64 * 8));
        assert_eq!(level_range(&desc, 1), (32768, 32 * 8, 32, 32 * 32 * 8));
        // the 1x1 level is one block
        let (_, row, rows, len) = level_range(&desc, 8);
        assert_eq!((row, rows, len), (8, 1, 8));
    }
}