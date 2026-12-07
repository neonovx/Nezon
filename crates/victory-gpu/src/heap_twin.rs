//! The title's graphics heap as private memory with a write-only twin in the
//! card's memory (`VICTORY_HEAP_TWIN`; off by default). Ported from Darner's
//! `heap_twin` (darner-gpu, read only; HEAP_TWIN N15 phase 1, plan in
//! results\heap-twin-phase1-plan.md).
//!
//! Off, nothing here runs: `xmem` reserves and maps the heap as before, and
//! every function below returns at its first line.
//!
//! On (`1`, or `verify`), `xmem` makes the reservation the title asks for
//! with the known layout ([`Layout`], `VICTORY_HEAP_TWIN_LAYOUT` for another
//! build) one block of private memory below 4 GiB that the kernel watches
//! for writes, committed at once. The title's later placeholder splits and
//! page mappings in it are answered without doing anything. Its bytes after
//! the layout's prefix get a twin of the same size in a GPU upload heap (a
//! resizable BAR), made when first needed. Title buffers and windows that lie
//! wholly in it are placed in the twin ([`place`]): the card reads and writes
//! the twin, the CPU keeps the title's memory, and nothing is refreshed or
//! copied back. Before each host submission ([`sync`]) the 4 KiB parts the
//! CPU wrote since the last sync are copied up, one write-only stream; a
//! thread of ours ([`ahead`]) does the same as the title submits, so most
//! submissions find theirs done.
//!
//! The safety rules of the plan, and where they are kept:
//! - S1: every asking goes through `crate::watch`'s journal
//!   ([`crate::watch::writes_fresh`]), never a raw resetting
//!   `GetWriteWatch`, so the records, the submissions' askings and the twin
//!   never take each other's written pages. (`writes_fresh` skips the
//!   submission's standing asking: an answer older than the count a sync
//!   took would let a later sync be left out wrongly.)
//! - S2: a chunk's asking number moves only where the kernel answered, and
//!   chunks are asked together only when all stand at one number
//!   ([`can_join`]).
//! - S3: our own writes in title memory go through at once
//!   ([`wrote_through`]) or make the next sync happen ([`ours`]).
//! - S4: title copies into twin memory are done on the CPU at submission (a
//!   twin shadow is `in_place`, so `host::place` and `card_steps` decline
//!   it, as Darner's do) and reach the twin by the sync, before the lists
//!   run.
//! - S5: the sync comes after the records wait and `make_waiting`, right
//!   before `ExecuteCommandLists`.
//! - S6: if the private heap or the twin is refused, the heap's copies are
//!   made as for any other memory.
//!
//! Known risks (Darner's, unchanged; a run that breaks one shows a wrong
//! picture, not a crash):
//! 1. The title does not rewrite bytes a submitted list still reads.
//! 2. A 4 KiB part the CPU writes holds no bytes shaders wrote and read later.
//! 3. Nothing on the CPU needs what shaders wrote in the heap: it stays in the
//!    twin and is never copied back.
//! 4. The heap's physical pages stay unused; the title must not rely on two
//!    views of the same pages in it (Step 0: 0 aliases).
//! 5. The driver offers GPU upload heaps.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

/// `VICTORY_HEAP_TWIN`: 0 off (unset), 1 on, 2 on with checks (`verify`).
/// Read once: the heap is made once.
fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_HEAP_TWIN").ok().as_deref().map(str::trim) {
        Some("1") => 1,
        Some("verify") | Some("2") => 2,
        _ => 0,
    })
}

fn verifying() -> bool {
    mode() == 2
}

/// `VICTORY_HEAP_TWIN_AHEAD`: how the helper syncs ahead of our submissions.
/// Unset or `off`: never (each submission whose stamp no sync covers asks
/// itself, and one asking covers all the title submitted before it: ~1 a
/// frame, A/B 2026-12-04 -1.9 ms against the helper's ~8); `every` or `0`:
/// at every title submission; a number of ms: at most once per that gap.
/// `verify` keeps the helper at every submission (it looks there).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ahead {
    Every,
    Off,
    Gap(u64),
}

fn parse_ahead(text: Option<&str>) -> Ahead {
    match text.map(str::trim) {
        None | Some("") | Some("off") => Ahead::Off,
        Some("every") | Some("0") => Ahead::Every,
        Some(ms) => ms.parse::<u64>().map_or(Ahead::Off, Ahead::Gap),
    }
}

fn ahead_mode() -> Ahead {
    static AHEAD: OnceLock<Ahead> = OnceLock::new();
    *AHEAD.get_or_init(|| match parse_ahead(std::env::var("VICTORY_HEAP_TWIN_AHEAD").ok().as_deref()) {
        Ahead::Off if verifying() => Ahead::Every,
        a => a,
    })
}

/// The title's graphics heap: the bytes and allocation type it is asked for
/// with, and the bytes of its first parts, which get no twin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    total: usize,
    prefix: usize,
    kind: u32,
}

/// The build Nezon runs (Darner's `GraphicsHeap` for the same build; Step 0
/// checked it: 0xb900000 bytes, kind 0x42000, 32-bit, 11 MB prefix).
const KNOWN: Layout = Layout { total: 0xb90_0000, prefix: 0xb0_0000, kind: 0x4_2000 };

/// [`KNOWN`], or `VICTORY_HEAP_TWIN_LAYOUT=total,prefix,kind` (hex with
/// `0x`, or decimal).
fn layout() -> Layout {
    static LAYOUT: OnceLock<Layout> = OnceLock::new();
    *LAYOUT.get_or_init(|| {
        let Ok(text) = std::env::var("VICTORY_HEAP_TWIN_LAYOUT") else {
            return KNOWN;
        };
        match parse_layout(&text) {
            Some(l) => l,
            None => {
                tracing::warn!(text, "VICTORY_HEAP_TWIN_LAYOUT is not total,prefix,kind: the known layout is used");
                KNOWN
            }
        }
    })
}

fn number(text: &str) -> Option<u64> {
    let text = text.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

fn parse_layout(text: &str) -> Option<Layout> {
    let mut parts = text.split(',');
    let total = number(parts.next()?)? as usize;
    let prefix = number(parts.next()?)? as usize;
    let kind = u32::try_from(number(parts.next()?)?).ok()?;
    (parts.next().is_none() && prefix < total).then_some(Layout { total, prefix, kind })
}

/// The allocation type and bytes of the reservation to make private, when
/// the switch is on.
pub(crate) fn wanted() -> Option<(u32, usize)> {
    (mode() > 0).then(|| {
        let l = layout();
        (l.kind, l.total)
    })
}

/// The layout's prefix (0: off).
pub(crate) fn prefix() -> usize {
    if mode() > 0 { layout().prefix } else { 0 }
}

/// The memory the twin stands for, `[start, end)` (end 0: the heap is not
/// private), set by [`heap_private`] before the twin is made.
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

/// The title's heap is private memory at `[at, at + len)` (`xmem`): its part
/// after the prefix gets a twin when first needed ([`twin`]).
pub(crate) fn heap_private(at: usize, len: usize) {
    let prefix = prefix();
    if mode() == 0 || len <= prefix {
        return;
    }
    SPAN[0].store(at + prefix, SeqCst);
    SPAN[1].store(at + len, SeqCst);
    tracing::info!(
        target: "victory_gpu::host",
        heap = format_args!("{at:#x}+{len:#x}"),
        twinned = format_args!("{:#x}+{:#x}", at + prefix, len - prefix),
        verify = verifying(),
        "the title's graphics heap is private memory the kernel watches for writes; its part after the prefix gets a twin in the card's memory (VICTORY_HEAP_TWIN)"
    );
}

struct Twin {
    /// Title memory `[start, end)`.
    start: usize,
    end: usize,
    /// The twin mapped for the CPU (written; read only by `verify`).
    mapped: usize,
    heap: ID3D12Heap,
    /// Of each [`CHUNK`]: whether the card reads it (something is placed
    /// there). Only those are asked about and kept up to date.
    used: Vec<AtomicBool>,
    /// Of each chunk: the asking (`crate::watch`) up to which the twin holds
    /// the CPU's writes.
    after: Mutex<Vec<u64>>,
    /// `verify`: of each 4 KiB part, a hash of the title's bytes as last
    /// copied into the twin (0: not yet).
    looked: Vec<AtomicU64>,
    /// `verify`: the next part to look at.
    cursor: AtomicUsize,
    /// The whole buffer, kept with the heap for the twin's life.
    _buffer: ID3D12Resource,
}

// SAFETY: D3D12 objects are free-threaded; `mapped` is an address.
unsafe impl Send for Twin {}
// SAFETY: as above.
unsafe impl Sync for Twin {}

/// The unit the twin keeps up to date.
const CHUNK: usize = 2 << 20;
/// Chunks one asking holds at most (32 MiB): shorter askings hold the
/// address space's lock for less at a time (Darner: 56 of 135 slow submit
/// askings overlapped one call over the whole heap).
const PIECE: usize = 16;
/// The 64 KiB unit heaps and placed buffers are cut on.
const K64: u64 = 64 << 10;
/// The kernel's write-watch unit.
const PART: usize = 4 << 10;

static TWIN: OnceLock<Twin> = OnceLock::new();
/// The twin's `[start, end)` once it is made (end 0: not made).
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the last line ([`log`]).
static STATS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
const SYNCS: usize = 0;
const PARTS: usize = 1;
const SYNC_US: usize = 2;
const REFUSED: usize = 3;
const ASK_US: usize = 4;
const LEFT_OUT: usize = 5;
const THROUGH: usize = 6;
const COVERED_WAITED: usize = 7;
const AHEAD: usize = 8;
const AHEAD_US: usize = 9;
const LOOKED: usize = 10;
const CARD_WRITTEN: usize = 11;
const PENDING: usize = 12;
const MISSES: usize = 13;
const FIRST_USE: usize = 14;
const AHEAD_PARTS: usize = 15;

/// Placed in the twin now: buffers and windows, their bytes; placements
/// refused since the start (by the host, or over a placed descriptor heap
/// with `VICTORY_HEAP_TWIN_EXCLUDE_VIEWS=1`); placed descriptor heaps found
/// overlapping the twinned memory.
static PLACED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Whether the twin is made.
#[inline]
pub(crate) fn active() -> bool {
    RANGE[1].load(Relaxed) != 0
}

/// Whether `[at, at + len)` lies in `[start, end)`.
#[inline]
fn inside(start: u64, end: u64, at: u64, len: u64) -> bool {
    end != 0 && at >= start && at.checked_add(len).is_some_and(|e| e <= end)
}

/// Whether `[at, at + len)` touches `[start, end)`.
#[inline]
fn touches(start: u64, end: u64, at: u64, len: u64) -> bool {
    end != 0 && at < end && at.saturating_add(len.max(1)) > start
}

/// The twin, made at the first call that finds the heap private and the
/// host device there (`None` before, or if it was refused).
fn twin() -> Option<&'static Twin> {
    if let Some(t) = TWIN.get() {
        return Some(t);
    }
    let (start, end) = (SPAN[0].load(SeqCst), SPAN[1].load(SeqCst));
    if end == 0 {
        return None;
    }
    let host = crate::host::host()?;
    // One try: a thread that finds it being made makes a copy meanwhile.
    static TRIED: AtomicBool = AtomicBool::new(false);
    if TRIED.swap(true, SeqCst) {
        return TWIN.get();
    }
    match make(host, start, end) {
        Ok(t) => {
            let gpu = t.mapped;
            if TWIN.set(t).is_ok() {
                RANGE[0].store(start as u64, SeqCst);
                RANGE[1].store(end as u64, SeqCst);
                ahead();
                tracing::info!(
                    target: "victory_gpu::host",
                    start = format_args!("{start:#x}"),
                    mb = (end - start) >> 20,
                    mapped = format_args!("{gpu:#x}"),
                    ahead = ?ahead_mode(),
                    "the twin of the title's graphics heap is made in the card's memory (GPU upload heap, +{} MB of card memory not in any budget); written by the CPU before submissions (VICTORY_HEAP_TWIN)",
                    (end - start) >> 20
                );
            }
        }
        Err(why) => tracing::warn!(
            target: "victory_gpu::host",
            why,
            "no twin of the title's graphics heap: its copies are made as for other memory (VICTORY_HEAP_TWIN)"
        ),
    }
    TWIN.get()
}

fn make(host: &crate::host::Host, start: usize, end: usize) -> Result<Twin, String> {
    if !host.mapped_card_memory() {
        return Err("the driver has no GPU upload heaps".into());
    }
    let len = end - start;
    // (A heap's memory starts zeroed; each chunk is copied whole when first
    // used, [`first_use`].)
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: len as u64,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    unsafe { host.device.CreateHeap(&desc, &mut heap) }.map_err(|e| format!("no GPU upload heap of {} MB: {e}", len >> 20))?;
    let heap = heap.ok_or("no heap")?;
    let buffer = place_plain(&host.device, &heap, 0, len as u64).map_err(|e| format!("no buffer: {e}"))?;
    let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
    let none = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: a live buffer in a CPU-visible heap.
    unsafe { buffer.Map(0, Some(&none), Some(&mut data)) }.map_err(|e| format!("not mapped: {e}"))?;
    if data.is_null() {
        return Err("mapped at null".into());
    }
    crate::host::name(&buffer, || format!("twin of the title's graphics heap {start:#x}+{len:#x}"));
    let chunks = len.div_ceil(CHUNK);
    let parts = if verifying() { len.div_ceil(PART) } else { 0 };
    Ok(Twin {
        start,
        end,
        mapped: data as usize,
        heap,
        used: (0..chunks).map(|_| AtomicBool::new(false)).collect(),
        after: Mutex::new(vec![0; chunks]),
        looked: (0..parts).map(|_| AtomicU64::new(0)).collect(),
        cursor: AtomicUsize::new(0),
        _buffer: buffer,
    })
}

/// A buffer over `size` bytes of `heap` from `offset`, which shaders may read
/// and write.
fn place_plain(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut placed: Option<ID3D12Resource> = None;
    // SAFETY: plain creation in a live heap.
    unsafe { device.CreatePlacedResource(heap, offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut placed)? };
    placed.ok_or_else(windows::core::Error::empty)
}

/// Title memory `[start, start + len)` as a buffer placed in the twin, if it
/// lies wholly in the twinned memory (`None`: the caller makes a copy, as
/// before). The card reads and writes the twin there.
pub(crate) fn place(start: u64, len: u64) -> Option<crate::inplace::Placed> {
    let span_end = SPAN[1].load(Relaxed) as u64;
    if span_end == 0 || !inside(SPAN[0].load(Relaxed) as u64, span_end, start, len.max(1)) {
        return None;
    }
    let t = twin()?;
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64).min(t.end as u64);
    if !inside(t.start as u64, t.end as u64, at, end - at) {
        return None;
    }
    if exclude_views() && over_views(at, end) {
        PLACED[3].fetch_add(1, Relaxed);
        return None;
    }
    note_used(t, at as usize, (end - at) as usize);
    let host = crate::host::host()?;
    let buffer = match place_plain(&host.device, &t.heap, at - t.start as u64, end - at) {
        Ok(b) => b,
        Err(e) => {
            if PLACED[2].fetch_add(1, Relaxed) < 8 {
                tracing::warn!(target: "victory_gpu::host", start = format_args!("{start:#x}"), len, error = %e, "not placed in the graphics heap's twin: a copy instead");
            }
            return None;
        }
    };
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    PLACED[0].fetch_add(1, Relaxed);
    PLACED[1].fetch_add(len, Relaxed);
    Some(crate::inplace::Placed { buffer, heap: t.heap.clone(), gpu, bias: start - at, twin: true })
}

/// What [`place`] gave is gone.
pub(crate) fn gone(len: u64) {
    PLACED[0].fetch_sub(1, Relaxed);
    PLACED[1].fetch_sub(len, Relaxed);
}

/// `VICTORY_HEAP_TWIN_EXCLUDE_VIEWS=1`: nothing over a placed descriptor heap
/// is placed in the twin (the plan's first rule for the view heap). Off by
/// default: the title's 174 MB buffer starts under the view heap, so the rule
/// would leave the heap's main buffer a copy. The records stay right without
/// it, since they ask the same journal (S1) and read the CPU's side.
fn exclude_views() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TWIN_EXCLUDE_VIEWS").is_some_and(|v| v == "1"))
}

/// Placed descriptor heaps over twinned memory, `[start, end)`.
static VIEWS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

fn over_views(at: u64, end: u64) -> bool {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(s, e)| touches(s, e, at, end - at))
}

/// The title placed a descriptor heap at `[at, at + len)` in its own memory
/// (`crate::descriptor`): noted if it lies over the twinned memory.
pub(crate) fn descriptor_heap(at: u64, len: u64) {
    let span_end = SPAN[1].load(Relaxed) as u64;
    if span_end == 0 || !touches(SPAN[0].load(Relaxed) as u64, span_end, at, len) {
        return;
    }
    VIEWS.lock().unwrap_or_else(|e| e.into_inner()).push((at, at + len));
    PLACED[4].fetch_add(1, Relaxed);
    tracing::info!(
        target: "victory_gpu::host",
        at = format_args!("{at:#x}"),
        len = format_args!("{len:#x}"),
        excluded = exclude_views(),
        "a placed descriptor heap lies over the graphics heap's twinned memory (its records keep reading the CPU's side through the shared journal)"
    );
}

/// The chunks of a twin from `start` with `chunks` of them that hold
/// `[at, at + len)` (a `len` of 0 counts as one byte), as `first..=last`.
fn chunk_span(start: usize, chunks: usize, at: usize, len: usize) -> (usize, usize) {
    let len = len.max(1);
    let first = (at - start) / CHUNK;
    let last = ((at + len - 1 - start) / CHUNK).min(chunks - 1);
    (first, last)
}

/// The card reads `[at, at + len)` from now on: its chunks are kept up to
/// date, and each one used for the first time is copied whole.
fn note_used(t: &Twin, at: usize, len: usize) {
    let (first, last) = chunk_span(t.start, t.used.len(), at, len);
    for c in first..=last {
        if !t.used[c].load(SeqCst) {
            first_use(t, c);
        }
    }
}

/// Chunk `c` is used for the first time: the kernel is asked about it (the
/// answer is noted in the journal for the others), then all of it is copied
/// up, so the twin holds what the title wrote before (whoever asked about
/// it). Writes after the asking are found by the next sync.
fn first_use(t: &Twin, c: usize) {
    let mut after = t.after.lock().unwrap_or_else(|e| e.into_inner());
    if t.used[c].load(SeqCst) {
        return;
    }
    let from = t.start + c * CHUNK;
    let to = (from + CHUNK).min(t.end);
    let now = crate::watch::writes_fresh(from, to).map_or(0, |(now, _)| now);
    copy_up(t, from, to);
    after[c] = now;
    t.used[c].store(true, SeqCst);
    STATS[FIRST_USE].fetch_add(1, Relaxed);
}

/// The title's submissions, counted ([`title_submits`]), and the count when
/// the last complete sync began: what the title wrote before a submission
/// counted up to it is in the twin.
static SEQ: AtomicU64 = AtomicU64::new(0);
static SYNCED: AtomicU64 = AtomicU64::new(0);

/// The title submits: its count (0: no twin). The caller stamps its host
/// lists with it ([`crate::host::HostList::twin_seq`]).
pub(crate) fn title_submits() -> u64 {
    if !active() {
        return 0;
    }
    let seq = SEQ.fetch_add(1, SeqCst) + 1;
    WAKE.1.notify_one();
    seq
}

/// The count now (0: no twin): at least that of a submission counted just
/// now ([`title_submits`]), for lists that get their host sides later.
pub(crate) fn stamp() -> u64 {
    if active() { SEQ.load(SeqCst) } else { 0 }
}

/// Steps of ours wrote title memory since the last sync, maybe in the twin.
static OURS: AtomicBool = AtomicBool::new(false);

/// A step of ours wrote `len` bytes of title memory at `at` (`len` of
/// `usize::MAX`: somewhere): the next sync is not left out.
pub(crate) fn ours(at: usize, len: usize) {
    if active() && (len == usize::MAX || touches(RANGE[0].load(Relaxed), RANGE[1].load(Relaxed), at as u64, len as u64)) {
        OURS.store(true, SeqCst);
    }
}

/// The count a host submission of `runs` needs covered: the latest of their
/// stamps (0: unknown, a sync is made).
pub(crate) fn needed(runs: &[&crate::host::HostList]) -> u64 {
    if !active() {
        return 0;
    }
    runs.iter().map(|r| r.twin_seq.load(SeqCst)).max().unwrap_or(0)
}

/// Whether a sync can be left out: none of our steps wrote since, the
/// submission's stamp is known and a sync begun after it was complete.
fn covered(ours: bool, needed: u64, synced: u64) -> bool {
    !ours && needed != 0 && synced >= needed
}

/// One sync at a time.
static SYNC_LOCK: Mutex<()> = Mutex::new(());
/// Wakes [`ahead`] when the title submits.
static WAKE: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

/// Before a host submission that needs `needed` ([`needed`]): the 4 KiB
/// parts of twinned memory the CPU wrote since the last sync are copied up,
/// unless a sync begun after the title submitted them covered it.
pub(crate) fn sync(needed: u64) {
    if !active() {
        return;
    }
    let ours = OURS.swap(false, SeqCst);
    if covered(ours, needed, SYNCED.load(SeqCst)) {
        STATS[LEFT_OUT].fetch_add(1, Relaxed);
        return;
    }
    let started = std::time::Instant::now();
    let _span = crate::timeline::span("the graphics heap's twin: a sync");
    // One sync at a time: the one ahead ([`ahead`]) may be covering these.
    let _one = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if covered(ours, needed, SYNCED.load(SeqCst)) {
        STATS[COVERED_WAITED].fetch_add(1, Relaxed);
    } else {
        // Without a stamp or a write of ours, one asking per run of used
        // chunks may do (joined where all stand at one number).
        let most = if !ours && needed == 0 { None } else { Some(PIECE) };
        let parts = sync_all(true, most);
        STATS[SYNCS].fetch_add(1, Relaxed);
        STATS[PARTS].fetch_add(parts.1, Relaxed);
        if !parts.0 {
            // Not all answered: the next submission syncs again.
            OURS.store(true, SeqCst);
        }
    }
    STATS[SYNC_US].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
}

/// The twin brought up to date; `parallel`: on threads of ours. Whether the
/// kernel answered for all of it, and the parts copied.
fn sync_all(parallel: bool, most: Option<usize>) -> (bool, u64) {
    // (Read before the kernel is asked: what the title wrote before these
    // submissions is in its answer.)
    let seq = SEQ.load(SeqCst);
    let Some(t) = TWIN.get() else { return (true, 0) };
    let done = sync_one(t, parallel, most);
    if done.0 {
        SYNCED.fetch_max(seq, SeqCst);
    }
    done
}

/// A thread of ours syncing the twin as the title submits, ahead of our
/// submissions: those then find theirs covered ([`sync`]).
fn ahead() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let gap = match ahead_mode() {
        Ahead::Off => return,
        Ahead::Every => None,
        Ahead::Gap(ms) => Some(std::time::Duration::from_millis(ms)),
    };
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("victory-heap-twin".into()).spawn(move || {
            crate::cores::keep_helper_on_fast_cores("victory-heap-twin");
            let mut last: Option<std::time::Instant> = None;
            loop {
                if let (Some(gap), Some(last)) = (gap, last) {
                    // At most once per gap: the submissions meanwhile ask
                    // themselves where nothing covers them.
                    if let Some(left) = gap.checked_sub(last.elapsed()) {
                        std::thread::sleep(left);
                    }
                }
                {
                    let mut g = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
                    while SEQ.load(SeqCst) <= SYNCED.load(SeqCst) {
                        g = WAKE.1.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                }
                let started = std::time::Instant::now();
                last = Some(started);
                let (all, parts) = {
                    let _one = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    let done = sync_all(false, Some(PIECE));
                    if done.0
                        && verifying()
                        && let Some(t) = TWIN.get()
                    {
                        verify_some(t);
                    }
                    done
                };
                STATS[AHEAD].fetch_add(1, Relaxed);
                STATS[AHEAD_PARTS].fetch_add(parts, Relaxed);
                STATS[AHEAD_US].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
                // (The kernel did not answer: not again at once; the
                // submissions' own syncs ask meanwhile.)
                if !all {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(target: "victory_gpu::host", error = %e, "no thread to sync the graphics heap's twin ahead: submissions sync it themselves");
        }
    });
}

/// The runs of used chunks among `n` (`used(c)`), cut at `most` chunks each
/// (`None`: not cut), as `(first, end)`.
fn pieces(n: usize, used: impl Fn(usize) -> bool, most: Option<usize>) -> Vec<(usize, usize)> {
    let mut pieces = Vec::new();
    let mut c = 0;
    while c < n {
        if !used(c) {
            c += 1;
            continue;
        }
        let first = c;
        while c < n && most.is_none_or(|m| c - first < m) && used(c) {
            c += 1;
        }
        pieces.push((first, c));
    }
    pieces
}

/// Notes in `after` the askings the pieces were brought up to (0: the kernel
/// did not answer, left as it was); whether all were.
fn advance(after: &mut [u64], pieces: &[(usize, usize)], done: &[u64]) -> bool {
    let mut all = true;
    for (&(first, end), &now) in pieces.iter().zip(done) {
        match now {
            0 => all = false,
            now => after[first..end].iter_mut().for_each(|a| *a = now),
        }
    }
    all
}

/// A joined range uses one prior asking: mixing them could copy an old CPU
/// write over what shaders wrote since (S2).
fn can_join(after: &[u64]) -> bool {
    after.len() > PIECE && after.windows(2).all(|pair| pair[0] == pair[1])
}

/// [`sync_all`] of the twin, run by run of used chunks: whether the kernel
/// answered for all of it, and the parts copied.
fn sync_one(t: &Twin, parallel: bool, most: Option<usize>) -> (bool, u64) {
    let mut after = t.after.lock().unwrap_or_else(|e| e.into_inner());
    let joined = parallel && most.is_none() && can_join(&after);
    let most = if parallel && !joined { Some(PIECE) } else { most };
    let pieces = pieces(t.used.len(), |c| t.used[c].load(SeqCst), most);
    let done: Vec<AtomicU64> = pieces.iter().map(|_| AtomicU64::new(0)).collect();
    let copied = AtomicU64::new(0);
    let seen: &[u64] = &after;
    let one = |k: usize| {
        let (first, end) = pieces[k];
        let since = seen[first..end].iter().copied().min().unwrap_or(0);
        let (from, to) = (t.start + first * CHUNK, (t.start + end * CHUNK).min(t.end));
        if let Some((now, parts)) = sync_run(t, from, to, since) {
            let now = if joined { now.max(since) } else { now };
            done[k].store(now, SeqCst);
            copied.fetch_add(parts, Relaxed);
        }
    };
    if parallel && pieces.len() > 1 {
        crate::land::each_view(false, pieces.len(), &one);
    } else {
        (0..pieces.len()).for_each(one);
    }
    let done: Vec<u64> = done.iter().map(|d| d.load(SeqCst)).collect();
    let all = advance(&mut after, &pieces, &done);
    let copied = copied.load(Relaxed);
    if joined && !all {
        // A wide asking may be refused where smaller ones can go on.
        drop(after);
        let again = sync_one(t, parallel, Some(PIECE));
        return (again.0, copied + again.1);
    }
    (all, copied)
}

/// The byte ranges to copy for written `pages` (64 KiB page numbers, each
/// with its written 4 KiB parts in `parts`, a bit each), joined where they
/// follow one another and cut to `[from, to)`.
fn copy_runs(pages: &[usize], parts: &[u16], from: usize, to: usize) -> Vec<(usize, usize)> {
    let page = crate::watch::PAGE;
    let part = page / 16;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (&p, &mask) in pages.iter().zip(parts) {
        for k in (0..16).filter(|k| mask >> k & 1 != 0) {
            let at = p * page + k * part;
            match runs.last_mut() {
                Some((_, e)) if *e == at => *e = at + part,
                _ => runs.push((at, at + part)),
            }
        }
    }
    runs.into_iter().map(|(a, b)| (a.max(from), b.min(to))).filter(|(a, b)| b > a).collect()
}

/// The pages of a journal answer written after asking `since`, each with
/// `since` (for `crate::watch::parts_written`).
fn written_after(pages: &[(usize, u64)], since: u64) -> Vec<(usize, u64)> {
    pages.iter().filter(|&&(_, asking)| asking > since).map(|&(page, _)| (page, since)).collect()
}

/// Copies up what the CPU wrote in `[from, to)` since asking `since`: the
/// asking it stands under now and the 4 KiB parts copied (`None`: the kernel
/// could not answer).
fn sync_run(t: &Twin, from: usize, to: usize, since: u64) -> Option<(u64, u64)> {
    let asking = std::time::Instant::now();
    let Some((now, pages)) = crate::watch::writes_fresh(from, to) else {
        STATS[REFUSED].fetch_add(1, Relaxed);
        return None;
    };
    let pages = written_after(&pages, since);
    // Of each page, the 4 KiB parts written since (the kernel's unit).
    let parts = crate::watch::parts_written(&pages);
    STATS[ASK_US].fetch_add(asking.elapsed().as_micros() as u64, Relaxed);
    let pages: Vec<usize> = pages.iter().map(|&(p, _)| p).collect();
    let mut copied = 0u64;
    for (a, b) in copy_runs(&pages, &parts, from, to) {
        copy_up(t, a, b);
        copied += (b - a).div_ceil(PART) as u64;
    }
    Some((now, copied))
}

/// Copies title memory `[a, b)` (in `[t.start, t.end)`, cut on 4 KiB parts)
/// into the twin. `verify`: through a buffer of ours, each part's hash noted
/// as copied (title writes meanwhile are in the kernel's next answer).
fn copy_up(t: &Twin, a: usize, b: usize) {
    if t.looked.is_empty() {
        // SAFETY: the title's committed private memory and the twin, mapped,
        // at the same offset; `[a, b)` lies in `[t.start, t.end)`.
        unsafe { std::ptr::copy_nonoverlapping(a as *const u8, (t.mapped + (a - t.start)) as *mut u8, b - a) };
        return;
    }
    let mut part = vec![0u8; PART];
    let mut at = a;
    while at < b {
        let n = PART.min(b - at);
        // SAFETY: as above, `n` bytes from `at`.
        unsafe {
            std::ptr::copy_nonoverlapping(at as *const u8, part.as_mut_ptr(), n);
            std::ptr::copy_nonoverlapping(part.as_ptr(), (t.mapped + (at - t.start)) as *mut u8, n);
        }
        if n == PART && (at - t.start) % PART == 0 {
            t.looked[(at - t.start) / PART].store(hash(&part), Relaxed);
        }
        at += n;
    }
}

/// A step of ours copied `len` bytes into title memory at `at`: the same
/// bytes go into the twin now, where it has them.
pub(crate) fn wrote_through(at: usize, len: usize) {
    if !active() || len == 0 {
        return;
    }
    let Some(t) = TWIN.get() else { return };
    let (from, to) = (at.max(t.start), at.saturating_add(len).min(t.end));
    if from >= to {
        return;
    }
    // SAFETY: the title's memory just written and the twin at the same
    // offset; `[from, to)` lies in `[t.start, t.end)`.
    unsafe { std::ptr::copy_nonoverlapping(from as *const u8, (t.mapped + (from - t.start)) as *mut u8, to - from) };
    STATS[THROUGH].fetch_add((to - from) as u64, Relaxed);
    if !t.looked.is_empty() {
        // `verify`: the parts wholly written through stand as copied now
        // (a part only partly covered keeps its hash: it may hold unsynced
        // CPU writes beside the copy).
        for p in (from - t.start).div_ceil(PART)..(to - t.start) / PART {
            let at = t.start + p * PART;
            if at + PART <= t.end {
                // SAFETY: committed private title memory, 4 KiB.
                t.looked[p].store(hash(unsafe { std::slice::from_raw_parts(at as *const u8, PART) }), Relaxed);
            }
        }
    }
}

/// `verify`: bytes of used chunks looked at after each sync ahead (only the
/// title's memory is read, unless a part looks lost).
const VERIFY_BYTES: usize = 1 << 20;

fn hash(bytes: &[u8]) -> u64 {
    // FNV-1a over 8-byte words; never 0 (0 is "not looked at").
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for word in bytes.chunks_exact(8) {
        h ^= u64::from_le_bytes(word.try_into().unwrap_or([0; 8]));
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h | 1
}

/// Whether the kernel holds `part` (a 4 KiB part's address) as written now,
/// without resetting anything.
fn kernel_holds(part: usize) -> bool {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    let mut found = [std::ptr::null_mut::<std::ffi::c_void>(); 1];
    let mut count = 1usize;
    let mut granularity = 0u32;
    // SAFETY: the answer buffer holds one entry; flags 0 resets nothing.
    let failed = unsafe { GetWriteWatch(0, part as *const _, PART, found.as_mut_ptr(), &mut count, &mut granularity) } != 0;
    failed || count > 0
}

/// `verify` (after a complete sync, with the sync lock held): the next
/// [`VERIFY_BYTES`] of used chunks, part by part. A part whose title bytes
/// hash as last copied into the twin is up to date (the twin may differ
/// there by the card's writes, as expected). One whose bytes changed since,
/// with no write the kernel or the journal still holds, and that differs
/// from the twin, is a miss: a CPU write the twin lost (an S1 or S3 bug).
fn verify_some(t: &Twin) {
    let parts = t.looked.len();
    if parts == 0 {
        return;
    }
    // At most every 20 ms: reading the twin (write-combined memory) is slow.
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20 {
        return;
    }
    LAST.store(now, Relaxed);
    let after = t.after.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut theirs = vec![0u8; PART];
    let mut left = VERIFY_BYTES / PART;
    let mut steps = 0;
    while left > 0 && steps < parts {
        steps += 1;
        let p = t.cursor.fetch_add(1, Relaxed) % parts;
        let at = t.start + p * PART;
        let c = (at - t.start) / CHUNK;
        if !t.used[c].load(SeqCst) || at + PART > t.end {
            continue;
        }
        left -= 1;
        STATS[LOOKED].fetch_add(1, Relaxed);
        // SAFETY: committed private title memory and the mapped twin, 4 KiB
        // each at the same offset.
        let ours = unsafe { std::slice::from_raw_parts(at as *const u8, PART) };
        let copied = t.looked[p].load(Relaxed);
        if copied == 0 || hash(ours) == copied {
            // As copied (`CARD_WRITTEN` counts these: the card's writes, if
            // any, are the twin's to keep).
            STATS[CARD_WRITTEN].fetch_add(1, Relaxed);
            continue;
        }
        let page = at / crate::watch::PAGE;
        let bit = (at % crate::watch::PAGE) / PART;
        let noted = crate::watch::parts_written(&[(page, after[c])]).first().is_some_and(|m| m >> bit & 1 != 0);
        if noted || kernel_holds(at) {
            STATS[PENDING].fetch_add(1, Relaxed);
            continue;
        }
        // SAFETY: the mapped twin, 4 KiB at the part's offset.
        unsafe { std::ptr::copy_nonoverlapping((t.mapped + (at - t.start)) as *const u8, theirs.as_mut_ptr(), PART) };
        if ours == &theirs[..] {
            // Changed to what the twin holds (a landing of ours): up to date.
            t.looked[p].store(hash(ours), Relaxed);
            continue;
        }
        let n = STATS[MISSES].fetch_add(1, Relaxed);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if n == 0 || SAID.fetch_add(1, Relaxed) < 16 {
            tracing::warn!(
                target: "victory_gpu::host",
                part = format_args!("{at:#x}"),
                chunk = c,
                asked = after[c],
                "VICTORY_HEAP_TWIN=verify: a part whose title bytes changed since they were copied up differs from the twin with no write pending (a lost CPU write)"
            );
        }
    }
}

/// For the frame-rate line.
pub(crate) fn log(frames: f64) {
    if !active() {
        return;
    }
    let s = STATS.each_ref().map(|s| s.swap(0, Relaxed) as f64 / frames);
    let mb = |parts: f64| parts * PART as f64 / (1 << 20) as f64;
    tracing::info!(
        target: "victory_gpu::host",
        "heap twin (VICTORY_HEAP_TWIN), per frame: submit syncs {:.1} ({:.1} left out covered, {:.1} covered once waited), {:.0} parts {:.1} MB, {:.2} ms; \
         ahead {:.1} syncs, {:.0} parts {:.1} MB, {:.2} ms; asking {:.2} ms, {:.1} refused; written through {:.2} MB; chunks first used {:.1}; \
         placed now {} ({} MB), refused {} host / {} views, {} view heaps over it; verify: {:.0} parts looked, {:.0} as copied, {:.1} pending, {:.2} misses",
        s[SYNCS],
        s[LEFT_OUT],
        s[COVERED_WAITED],
        s[PARTS],
        mb(s[PARTS]),
        s[SYNC_US] / 1000.0,
        s[AHEAD],
        s[AHEAD_PARTS],
        mb(s[AHEAD_PARTS]),
        s[AHEAD_US] / 1000.0,
        s[ASK_US] / 1000.0,
        s[REFUSED],
        s[THROUGH] / (1 << 20) as f64,
        s[FIRST_USE],
        PLACED[0].load(Relaxed),
        PLACED[1].load(Relaxed) >> 20,
        PLACED[2].load(Relaxed),
        PLACED[3].load(Relaxed),
        PLACED[4].load(Relaxed),
        s[LOOKED],
        s[CARD_WRITTEN],
        s[PENDING],
        s[MISSES],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ahead_modes_parse() {
        assert_eq!(parse_ahead(None), Ahead::Off);
        assert_eq!(parse_ahead(Some(" off ")), Ahead::Off);
        assert_eq!(parse_ahead(Some("0")), Ahead::Every);
        assert_eq!(parse_ahead(Some("every")), Ahead::Every);
        assert_eq!(parse_ahead(Some("12")), Ahead::Gap(12));
        assert_eq!(parse_ahead(Some("junk")), Ahead::Off);
    }

    #[test]
    fn off_unless_asked() {
        // Nothing is made in a test: every hot path's look says so.
        assert!(!active());
        assert_eq!(stamp(), 0);
        assert_eq!(title_submits(), 0);
        assert_eq!(needed(&[]), 0);
        assert!(place(0x1000_0000, 0x100).is_none());
        ours(0, usize::MAX);
        assert!(!OURS.load(SeqCst));
        wrote_through(0x1000_0000, 16);
    }

    #[test]
    fn layouts_parse() {
        assert_eq!(parse_layout("0xb900000,0xb00000,0x42000"), Some(KNOWN));
        assert_eq!(parse_layout(" 193986560 , 11534336 , 270336 "), Some(KNOWN));
        assert_eq!(parse_layout("0x100,0x200,1"), None, "prefix past the end");
        assert_eq!(parse_layout("1,2"), None);
        assert_eq!(parse_layout("4,1,2,3"), None);
        assert_eq!(parse_layout("4,1,0x1_0000_0000"), None);
    }

    #[test]
    fn joining_a_large_range_requires_one_prior_asking() {
        assert!(!can_join(&[41; PIECE]));
        let mut epochs = [41; PIECE + 1];
        assert!(can_join(&epochs));
        epochs[PIECE] = 42;
        assert!(!can_join(&epochs));
        epochs[PIECE] = 0;
        assert!(!can_join(&epochs));
    }

    #[test]
    fn ranges_inside_and_touching() {
        assert!(inside(0x1000, 0x3000, 0x1000, 0x2000));
        assert!(inside(0x1000, 0x3000, 0x2fff, 1));
        assert!(!inside(0x1000, 0x3000, 0x2fff, 2));
        assert!(!inside(0x1000, 0x3000, 0xfff, 1));
        assert!(!inside(0, 0, 0, 0));
        assert!(!inside(0x1000, u64::MAX, u64::MAX - 1, 4));
        assert!(touches(0x1000, 0x3000, 0xfff, 2));
        assert!(touches(0x1000, 0x3000, 0x2fff, 0));
        assert!(!touches(0x1000, 0x3000, 0x3000, 8));
        assert!(!touches(0x1000, 0x3000, 0x800, 0x800));
        assert!(!touches(0, 0, 0, 8));
    }

    #[test]
    fn chunks_of_a_range() {
        let start = 0x1000_0000;
        assert_eq!(chunk_span(start, 8, start, 0), (0, 0));
        assert_eq!(chunk_span(start, 8, start, CHUNK), (0, 0));
        assert_eq!(chunk_span(start, 8, start, CHUNK + 1), (0, 1));
        assert_eq!(chunk_span(start, 8, start + CHUNK - 1, 2), (0, 1));
        assert_eq!(chunk_span(start, 2, start + CHUNK, 4 * CHUNK), (1, 1));
    }

    #[test]
    fn runs_of_used_chunks() {
        let used = [false, true, true, true, false, true, false, false, true, true];
        let at = |c: usize| used[c];
        assert_eq!(pieces(used.len(), at, None), vec![(1, 4), (5, 6), (8, 10)]);
        assert_eq!(pieces(used.len(), at, Some(2)), vec![(1, 3), (3, 4), (5, 6), (8, 10)]);
        assert!(pieces(4, |_| false, None).is_empty());
        assert_eq!(pieces(3, |_| true, Some(1)), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn askings_advance_only_where_answered() {
        let mut after = vec![3; 6];
        assert!(!advance(&mut after, &[(0, 2), (3, 5)], &[9, 0]));
        assert_eq!(after, vec![9, 9, 3, 3, 3, 3]);
        assert!(advance(&mut after, &[(2, 6)], &[11]));
        assert_eq!(after, vec![9, 9, 11, 11, 11, 11]);
    }

    #[test]
    fn written_parts_become_joined_copies() {
        let page = crate::watch::PAGE;
        let part = page / 16;
        let runs = copy_runs(&[2, 3], &[0b1000_0000_0000_0011, 1], 0, usize::MAX);
        assert_eq!(runs, vec![(2 * page, 2 * page + 2 * part), (2 * page + 15 * part, 3 * page + part)]);
        let runs = copy_runs(&[2], &[u16::MAX], 2 * page + part / 2, 2 * page + part);
        assert_eq!(runs, vec![(2 * page + part / 2, 2 * page + part)]);
        assert!(copy_runs(&[2], &[1], 3 * page, 4 * page).is_empty());
        assert!(copy_runs(&[2], &[0], 0, usize::MAX).is_empty());
    }

    #[test]
    fn a_sync_is_left_out_only_when_covered() {
        assert!(covered(false, 5, 5));
        assert!(covered(false, 5, 7));
        assert!(!covered(false, 5, 4));
        assert!(!covered(true, 5, 9), "a step of ours wrote");
        assert!(!covered(false, 0, 9), "stamp unknown");
    }

    #[test]
    fn only_pages_written_after_the_asking_count() {
        let pages = [(1, 3), (2, 7), (3, 5), (4, 9)];
        assert_eq!(written_after(&pages, 5), vec![(2, 5), (4, 5)]);
        assert_eq!(written_after(&pages, 0).len(), 4);
        assert!(written_after(&pages, 9).is_empty());
    }

    #[test]
    fn hashes_are_never_zero() {
        assert_ne!(hash(&[0; PART]), 0);
        assert_ne!(hash(&[0; PART]), hash(&[1; PART]));
    }

    /// Private memory the kernel watches for writes, as `xmem` makes the heap.
    fn watched(len: usize) -> usize {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: a new allocation of ours.
        let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        at
    }

    fn free(at: usize) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        // SAFETY: our own allocation.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    fn found(answer: &Option<(u64, Vec<(usize, u64)>)>, page: usize, since: u64) -> bool {
        answer.as_ref().is_some_and(|(_, pages)| pages.iter().any(|&(p, a)| p == page && a > since))
    }

    /// S1: the twin's asking resets the kernel's bits, yet another asker
    /// (the records, a submission) still finds the write through the journal,
    /// and the twin finds what the other asker reset.
    #[test]
    fn askers_share_the_journal() {
        let len = 4 * crate::watch::PAGE;
        let at = watched(len);
        let page = at / crate::watch::PAGE + 1;
        // Both askers start: what was there is noted.
        let records = crate::watch::writes(at, at + len, false).map_or(0, |a| a.0);
        let twin = crate::watch::writes_fresh(at, at + len).map_or(0, |a| a.0);
        // SAFETY: our own committed memory.
        unsafe { ((page * crate::watch::PAGE + 3 * PART) as *mut u8).write_volatile(7) };
        // The twin asks first: it finds the write, and only part 3.
        let answer = crate::watch::writes_fresh(at, at + len);
        assert!(found(&answer, page, twin));
        assert_eq!(crate::watch::parts_written(&[(page, twin)]), vec![1 << 3]);
        let twin = answer.map_or(0, |a| a.0);
        // The records ask after it: the kernel's bit is gone, the journal has it.
        let answer = crate::watch::writes(at, at + len, false);
        assert!(found(&answer, page, records));
        let records = answer.map_or(0, |a| a.0);
        // Now the other way round.
        // SAFETY: as above.
        unsafe { ((page * crate::watch::PAGE) as *mut u8).write_volatile(9) };
        assert!(found(&crate::watch::writes(at, at + len, false), page, records));
        assert!(found(&crate::watch::writes_fresh(at, at + len), page, twin));
        free(at);
    }

    /// Section 3: a placed descriptor heap in private write-watched memory is
    /// tracked as the records track it (`watch::track(.., true)`, `take`), and
    /// the twin's askings over it take nothing from them.
    #[test]
    fn records_over_private_memory_keep_their_writes() {
        let len = 4 * crate::watch::PAGE;
        let at = watched(len);
        let tracked = crate::watch::track(at, len, true).expect("private write-watched memory is tracked");
        let _ = tracked.take(at, at + len);
        // SAFETY: our own committed memory.
        unsafe { ((at + 2 * crate::watch::PAGE + 64) as *mut u8).write_volatile(1) };
        // The twin asks first and resets the kernel's bit.
        assert!(crate::watch::writes_fresh(at, at + len).is_some());
        let taken = tracked.take(at, at + len);
        assert!(
            taken.iter().any(|&(a, b)| a <= at + 2 * crate::watch::PAGE + 64 && b > at + 2 * crate::watch::PAGE + 64),
            "the records still see the slot written: {taken:x?}"
        );
        // Nothing new: nothing taken.
        assert!(tracked.take(at, at + len).is_empty());
        free(at);
    }
}
