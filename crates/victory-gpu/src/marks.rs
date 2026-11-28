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

/// Bytes of the table.
const BYTES: u64 = MARK_BITS as u64 / 8;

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
            let buffer = host.uav_buffer(BYTES)?;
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

/// The landing found new bytes in title memory `[from, to)` of `copy`'s
/// host copy: its pieces should be marked.
pub(crate) fn landed(copy: &crate::shadow::Shadow, from: u64, to: u64) {
    if to <= from {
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
         address, or a path the translator does not mark); {marked} of {MARK_BITS} bits set"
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
