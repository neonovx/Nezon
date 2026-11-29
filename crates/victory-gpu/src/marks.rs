//! Written pieces (`VICTORY_WRITE_MARKS=1`, off by default): translated
//! shaders set a bit for every 64 KiB piece of host memory they write
//! through a buffer view (`victory_shader::emit::write_marks`), in one table
//! on the card ([`buffer`]), so that what shaders wrote could be fetched back
//! by the pieces marked instead of every piece a list may write.
//!
//! Nothing fetches by the marks yet. The checker (`VICTORY_WRITE_MARKS_CHECK=1`)
//! looks at what the landing finds: every piece of a host copy that came back
//! with new bytes ([`landed`]) should be marked. The marks stay set (never
//! cleared), and the table is read back with the frame line ([`report`]);
//! a piece still unmarked in a read-back taken after the one it was found
//! with is a write no mark told of. Writes through root views by address
//! are not marked (they are fetched whole, as before): they show up here too,
//! by their copy.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use victory_shader::emit::MARK_BITS;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

// The compare (`crate::host` `CARD_COMPARE`) masks with 2^22 - 1.
const _: () = assert!(MARK_BITS == 1 << 22);

/// Bytes of the table (past them, 16 bytes of counters for [`skip`]).
pub(crate) const BYTES: u64 = MARK_BITS as u64 / 8;

/// Counters past the table, written by the card's compare (`crate::host`
/// `CARD_COMPARE`): pieces found changed though unmarked (verify only),
/// unmarked pieces, marked pieces (verify only).
const COUNTERS: u64 = 16;

/// Whether the card's compare of copies in its memory leaves out the
/// pieces no shader marked written (`VICTORY_WRITE_MARKS_SKIP=1`, with
/// `VICTORY_WRITE_MARKS=1`; off by default): the compare hashes every
/// 64 KiB piece of every range a submission's shaders may write, after the
/// submission, on the card and on the frame's path; a piece no shader wrote
/// cannot have changed. The marks start again after each compare.
///
/// `VICTORY_WRITE_MARKS_SKIP=verify`: every piece is hashed as before, and
/// the card counts the pieces it found changed though unmarked; a write
/// that skipping would lose. Logged with the frame line ([`report`]).
///
/// Left out by its own rule: copies a root view by address has written
/// ([`root_written`]), and what `crate::picked` only looks at. Not with the
/// checker, whose marks stay set. The mode for the compare: 1 skip, 2 verify.
pub(crate) fn skip() -> Option<u32> {
    static MODE: OnceLock<Option<u32>> = OnceLock::new();
    *MODE.get_or_init(|| {
        if !crate::descriptor::host::write_marks() || check_on() {
            return None;
        }
        let mode = match std::env::var("VICTORY_WRITE_MARKS_SKIP").ok()?.trim() {
            "1" => 1,
            "verify" => 2,
            _ => return None,
        };
        tracing::info!(
            mode = if mode == 1 { "skip" } else { "verify" },
            "the card's compare looks at the pieces shaders marked written (VICTORY_WRITE_MARKS_SKIP)"
        );
        Some(mode)
    })
}

/// Copies (`Shadow::id`) a root view by address has written: no mark tells
/// of those writes, so their pieces are always hashed.
static ROOT_WRITTEN: std::sync::RwLock<Option<std::collections::HashSet<u64>>> = std::sync::RwLock::new(None);

/// A root view by address may write copy `id`, from the list being recorded
/// on.
pub(crate) fn root_writes(id: u64) {
    // (Kept for the checker too, which does not count those copies' pieces.)
    if skip().is_none() && !check_on() {
        return;
    }
    if root_written(id) {
        return;
    }
    ROOT_WRITTEN.write().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(id);
}

/// Set once a shader that writes in a way no mark tells of (memory by
/// address, a structured view of unknown stride) has been bound: from then
/// on every piece is hashed again ([unmarked_writes]).
static UNMARKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A pipeline whose shaders write in a way no mark tells of is bound in the
/// list being recorded: [skip] stops for the rest of the run (said once).
pub(crate) fn unmarked_writes() {
    if skip().is_some() && !UNMARKED.swap(true, Ordering::Relaxed) {
        tracing::warn!("a shader writes in a way no mark tells of: every piece is hashed again (VICTORY_WRITE_MARKS_SKIP)");
    }
}

/// [`unmarked_writes`] for a pipeline with the shader `hash`; with the
/// checker on (skip or not), each such shader is named once and counted in
/// its line: its writes are misses by design, and while any binds the skip
/// is off whatever the count says.
pub(crate) fn unmarked_writer(hash: &str) {
    unmarked_writes();
    if !check_on() {
        return;
    }
    FLAGGED_BINDS.fetch_add(1, Ordering::Relaxed);
    let mut seen = FLAGGED.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 64 && seen.insert(hash.to_owned()) {
        tracing::warn!(shader = hash, "a shader whose writes no mark tells of is bound (by address, or a view the marks do not reach)");
    }
}

/// Shaders [`unmarked_writer`] named, and binds of such since the start.
static FLAGGED: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
static FLAGGED_BINDS: AtomicU64 = AtomicU64::new(0);

/// Whether the compare may leave unmarked pieces out now ([skip],
/// [unmarked_writes]).
pub(crate) fn skipping() -> Option<u32> {
    // (Verifying goes on: it loses nothing.)
    skip().filter(|&mode| mode == 2 || !UNMARKED.load(Ordering::Relaxed))
}

/// Whether a root view by address has written copy `id` ([`root_writes`]).
pub(crate) fn root_written(id: u64) -> bool {
    ROOT_WRITTEN.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| s.contains(&id))
}

/// Whether the checker runs (and marks are on).
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::descriptor::host::write_marks()
            && std::env::var_os("VICTORY_WRITE_MARKS_CHECK").is_some_and(|v| v == "1")
    })
}

/// The table of marks on the card and its GPU address: made once, zeroed
/// (a committed buffer is), kept for the process.
pub(crate) fn buffer() -> Option<&'static (ID3D12Resource, u64)> {
    static TABLE: OnceLock<Option<(ID3D12Resource, u64)>> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let host = crate::host::host()?;
            let buffer = host.uav_buffer(BYTES + COUNTERS)?;
            crate::host::name(&buffer, || "written pieces' marks".to_owned());
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            Some((buffer, gpu))
        })
        .as_ref()
}

/// The bit of the piece of host memory at GPU address `gpu`.
fn bit_of(gpu: u64) -> u32 {
    ((gpu >> 16) as u32) & (MARK_BITS - 1)
}

/// The last read-back of the table, and its number.
struct Snapshot {
    words: Vec<u32>,
    number: u64,
}

impl Snapshot {
    fn has(&self, bit: u32) -> bool {
        self.words.get((bit / 32) as usize).is_some_and(|w| w >> (bit % 32) & 1 != 0)
    }
}

static SNAPSHOT: Mutex<Option<Snapshot>> = Mutex::new(None);

/// Pieces found written and not marked in the last read-back, by bit: the
/// number of that read-back, the copy (start, length) and the piece's
/// address.
static CANDIDATES: Mutex<Option<HashMap<u32, (u64, (u64, u64), u64)>>> = Mutex::new(None);

/// Since the start: pieces looked at, found marked at once, marked by the
/// next read-back, never marked.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Landings with new bytes in copies root views by address write ([`root_written`]),
/// which the checker leaves out.
static ROOT_LANDED: AtomicU64 = AtomicU64::new(0);

/// The landing found new bytes in title memory `[from, to)` of `copy`'s
/// host copy: its pieces should be marked.
pub(crate) fn landed(copy: &crate::shadow::Shadow, from: u64, to: u64) {
    if to <= from {
        return;
    }
    // A copy a root view by address or a copy on the card wrote: hashed
    // whole whatever the marks say ([`root_writes`]), so not a miss.
    if root_written(copy.id()) {
        ROOT_LANDED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let (first, last) = (copy.gpu(from) >> 16, copy.gpu(to - 1) >> 16);
    let snapshot = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    let number = snapshot.as_ref().map_or(0, |s| s.number);
    let mut candidates = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    for piece in first..=last {
        COUNTS[0].fetch_add(1, Ordering::Relaxed);
        let bit = bit_of(piece << 16);
        if snapshot.as_ref().is_some_and(|s| s.has(bit)) {
            COUNTS[1].fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let map = candidates.get_or_insert_with(HashMap::new);
        if map.len() < 1 << 16 {
            map.entry(bit).or_insert((number, copy.span(), piece << 16));
        }
    }
}

/// Reads the table back (a list of its own, waited for) and sorts the
/// candidates out: marked by now, or never marked. One line.
pub(crate) fn report() {
    if skip().is_some() {
        report_skip();
        return;
    }
    if !check_on() {
        return;
    }
    let Some(words) = read_back() else {
        return;
    };
    let number = {
        let mut snapshot = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
        let number = snapshot.as_ref().map_or(0, |s| s.number) + 1;
        *snapshot = Some(Snapshot { words, number });
        number
    };
    let snapshot = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(snapshot) = snapshot.as_ref() else { return };
    let mut unmarked: Vec<((u64, u64), u64)> = Vec::new();
    {
        let mut candidates = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = candidates.as_mut() {
            map.retain(|&bit, &mut (seen, copy, gpu)| {
                if snapshot.has(bit) {
                    COUNTS[2].fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                // Found before the read-back before this one: that one was
                // taken after the write had run, and showed no mark either.
                if seen + 1 < number {
                    COUNTS[3].fetch_add(1, Ordering::Relaxed);
                    unmarked.push((copy, gpu));
                    return false;
                }
                true
            });
        }
    }
    let marked = snapshot.words.iter().map(|w| w.count_ones() as u64).sum::<u64>();
    let [looked, at_once, later, never] = COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed));
    tracing::info!(
        "written pieces, since the start: {looked} pieces landed with new bytes, {at_once} marked by then, \
         {later} marked by the next read-back, {never} never marked (writes no mark told of: root views by \
         address, or a path the translator does not mark); {marked} of {MARK_BITS} bits set; {} landings in copies root views write left out; {} binds of {} \
         shaders the translator flagged as writing unmarked (their misses are by design; any bind keeps the skip off)",
        ROOT_LANDED.load(Ordering::Relaxed),
        FLAGGED_BINDS.load(Ordering::Relaxed),
        FLAGGED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |s| s.len())
    );
    static SAID: AtomicU64 = AtomicU64::new(0);
    for ((start, len), gpu) in unmarked {
        if SAID.fetch_add(1, Ordering::Relaxed) < 40 {
            tracing::warn!(
                copy = format_args!("{start:#x}+{len:#x}"),
                piece = format_args!("{gpu:#x}"),
                "a piece shaders wrote was never marked"
            );
        }
    }
}

/// The compare's counters ([`skip`]) since the last line: one line.
fn report_skip() {
    static LAST: Mutex<[u32; 3]> = Mutex::new([0; 3]);
    let Some(now) = read_counters() else {
        return;
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let [missed, skipped, marked] = [0, 1, 2].map(|i| now[i].wrapping_sub(last[i]));
    *last = now;
    if skip() == Some(2) {
        tracing::info!(
            "written pieces, verify: {skipped} pieces hashed though unmarked, {marked} marked; {missed} of the unmarked had changed \
             (writes skipping would lose; {} since the start)",
            now[0]
        );
        if missed > 0 {
            tracing::warn!(missed, "pieces shaders wrote with no mark: VICTORY_WRITE_MARKS_SKIP=1 would lose them");
        }
    } else {
        tracing::info!("written pieces, skip: {skipped} unmarked pieces not hashed");
    }
}

/// The counters past the table as the card holds them now.
fn read_counters() -> Option<[u32; 3]> {
    let host = crate::host::host()?;
    let (table, _) = buffer()?;
    static BACK: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    let back = BACK.get_or_init(|| host.read_back_buffer(COUNTERS)).as_ref()?;
    let list = host.new_list().ok()?;
    // SAFETY: an open list; both buffers live.
    unsafe { list.list.CopyBufferRegion(back, 0, table, BYTES, COUNTERS) };
    list.close();
    host.execute_sync_internal(&list);
    let mut words = [0u32; 3];
    // SAFETY: a read-back buffer of `COUNTERS` bytes, its copy done.
    unsafe {
        let mut data = std::ptr::null_mut();
        back.Map(0, None, Some(&mut data)).ok()?;
        std::ptr::copy_nonoverlapping(data as *const u32, words.as_mut_ptr(), 3);
        back.Unmap(0, None);
    }
    Some(words)
}

/// The table as the card holds it now.
fn read_back() -> Option<Vec<u32>> {
    let host = crate::host::host()?;
    let (table, _) = buffer()?;
    static BACK: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    let back = BACK.get_or_init(|| host.read_back_buffer(BYTES)).as_ref()?;
    let list = host.new_list().ok()?;
    // SAFETY: an open list; both buffers live (the table in the common
    // state, promoted for the copy).
    unsafe { list.list.CopyBufferRegion(back, 0, table, 0, BYTES) };
    list.close();
    host.execute_sync_internal(&list);
    let mut words = vec![0u32; (BYTES / 4) as usize];
    // SAFETY: a read-back buffer of `BYTES` bytes, its copy done.
    unsafe {
        let mut data = std::ptr::null_mut();
        back.Map(0, None, Some(&mut data)).ok()?;
        std::ptr::copy_nonoverlapping(data as *const u32, words.as_mut_ptr(), words.len());
        back.Unmap(0, None);
    }
    Some(words)
}
