//! GameBuild Phase 4 Step 1 (rhi_hook_plan.md): measurement only. Off unless
//! `SCARLETT_MEM_STATS=1`; when on it changes no memory, protection or copy.
//!
//! Every title allocation the runtime serves is put in a class: the API
//! (xmem call or D3D12 resource), its flags / protection / description, and
//! the title function that asked (the first return address inside the
//! title's image, resolved to its function start with the image's own
//! unwind table, as an RVA). Then each guard fault (watch.rs, the first CPU
//! write to a guarded 64 KiB block) and each 4 KiB page the kernel's write
//! watching reports written (watch.rs `kernel_written`) is counted against
//! the class of the allocation holding its address.
//!
//! Output: every 120 presented frames a log line with the classes that saw
//! CPU writes or faults (per-frame averages over the window), and with
//! `SCARLETT_MEM_STATS_FILE=<path>` one TSV line per frame per active class
//! (`frame, class, faults, title_faults, written_4k_pages`) plus `<path>.classes.tsv`
//! (`class, label, allocations, bytes`), rewritten with each log line.
//!
//! Limits: an address belongs to the last allocation recorded at or before
//! it (frees are not tracked, so a reused range takes its new class when it
//! is allocated again); memory the runtime serves without these calls is
//! class 0, "unclassified".

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

const MAX_CLASSES: usize = 4096;
const WINDOW: u64 = 120;

static MAIN: AtomicUsize = AtomicUsize::new(0);
static FRAME: AtomicU64 = AtomicU64::new(0);

struct Counters {
    faults: Vec<AtomicU64>,
    /// Faults whose writing instruction is in the title's image.
    title_faults: Vec<AtomicU64>,
    written: Vec<AtomicU64>,
    allocs: Vec<AtomicU64>,
    bytes: Vec<AtomicU64>,
}

struct State {
    ranges: RwLock<BTreeMap<usize, (usize, u32)>>,
    names: Mutex<(HashMap<String, u32>, Vec<String>)>,
    c: Counters,
    /// (faults, written) per class at the last frame, and at the window start.
    last: Mutex<(Vec<(u64, u64)>, Vec<(u64, u64)>, Vec<u64>)>,
    file: Option<Mutex<std::io::BufWriter<std::fs::File>>>,
    path: Option<std::path::PathBuf>,
}

fn counters() -> Counters {
    let v = || (0..MAX_CLASSES).map(|_| AtomicU64::new(0)).collect();
    Counters { faults: v(), title_faults: v(), written: v(), allocs: v(), bytes: v() }
}

fn state() -> Option<&'static State> {
    static S: OnceLock<Option<State>> = OnceLock::new();
    S.get_or_init(|| {
        if !std::env::var_os("SCARLETT_MEM_STATS").is_some_and(|v| v == "1") {
            return None;
        }
        let path = std::env::var_os("SCARLETT_MEM_STATS_FILE").map(std::path::PathBuf::from);
        let file = path.as_ref().and_then(|p| std::fs::File::create(p).ok()).map(|f| {
            let mut w = std::io::BufWriter::new(f);
            let _ = writeln!(w, "frame\tclass\tfaults\ttitle_faults\twritten_4k_pages");
            Mutex::new(w)
        });
        tracing::info!(file = ?path, "scarlett mem stats: on (measurement only)");
        Some(State {
            ranges: RwLock::new(BTreeMap::new()),
            names: Mutex::new((HashMap::from([("unclassified".to_string(), 0)]), vec!["unclassified".to_string()])),
            c: counters(),
            last: Mutex::new((vec![(0, 0); MAX_CLASSES], vec![(0, 0); MAX_CLASSES], vec![0; MAX_CLASSES])),
            file,
            path,
        })
    })
    .as_ref()
}

pub fn on() -> bool {
    state().is_some()
}

/// Where the title's main image is mapped (the runtime's `set_main_image`).
pub fn set_main_image(base: usize) {
    MAIN.store(base, Ordering::Release);
}

/// RVA of the title function that called into the runtime, or None.
#[cfg(windows)]
fn caller() -> Option<u32> {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlCaptureStackBackTrace, RtlLookupFunctionEntry};
    let main = MAIN.load(Ordering::Acquire) as u64;
    if main == 0 {
        return None;
    }
    let mut frames = [std::ptr::null_mut(); 16];
    // SAFETY: the buffer holds 16 entries.
    let n = unsafe { RtlCaptureStackBackTrace(1, 16, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    for &pc in &frames[..n] {
        let mut base = 0u64;
        // SAFETY: a lookup in loaded images' unwind tables.
        let f = unsafe { RtlLookupFunctionEntry(pc as u64, &mut base, std::ptr::null_mut()) };
        if base == main {
            return Some(if f.is_null() {
                (pc as u64 - main) as u32
            } else {
                // SAFETY: the system returned a valid entry.
                unsafe { (*f).BeginAddress }
            });
        }
    }
    None
}

#[cfg(not(windows))]
fn caller() -> Option<u32> {
    None
}

fn class_of(s: &State, label: String) -> u32 {
    let mut g = s.names.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = g.0.get(&label) {
        return id;
    }
    let id = g.1.len().min(MAX_CLASSES - 1) as u32;
    if (id as usize) < MAX_CLASSES - 1 {
        g.1.push(label.clone());
        g.0.insert(label, id);
    }
    id
}

/// A title allocation of `[base, base + len)`; `what` names the API and its
/// arguments. The calling title function is added.
pub fn note(base: usize, len: usize, what: std::fmt::Arguments) {
    let Some(s) = state() else { return };
    if len == 0 {
        return;
    }
    let label = match caller() {
        Some(rva) => format!("{what} @fn+{rva:#x}"),
        None => format!("{what} @runtime"),
    };
    note_class(s, base, len, label);
}

fn note_class(s: &State, base: usize, len: usize, label: String) {
    let id = class_of(s, label);
    s.c.allocs[id as usize].fetch_add(1, Ordering::Relaxed);
    s.c.bytes[id as usize].fetch_add(len as u64, Ordering::Relaxed);
    s.ranges.write().unwrap_or_else(|e| e.into_inner()).insert(base, (base + len, id));
}

fn lookup(s: &State, at: usize) -> usize {
    let g = s.ranges.read().unwrap_or_else(|e| e.into_inner());
    match g.range(..=at).next_back() {
        Some((_, &(end, id))) if at < end => id as usize,
        _ => 0,
    }
}

/// A guard fault: the first CPU write to a guarded block at `at`, by the
/// instruction at `pc` (title code, or the runtime's own writes such as
/// DirectStorage filling pages).
pub fn fault(at: usize, pc: usize) {
    if let Some(s) = state() {
        let id = lookup(s, at);
        s.c.faults[id].fetch_add(1, Ordering::Relaxed);
        if in_title(pc) {
            s.c.title_faults[id].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Whether `pc` is in the title's image.
pub(crate) fn in_title_pc(pc: usize) -> bool {
    in_title(pc)
}

#[cfg(windows)]
fn in_title(pc: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
    let main = MAIN.load(Ordering::Acquire) as u64;
    let mut base = 0u64;
    // SAFETY: a lookup in loaded images' unwind tables; no allocation.
    unsafe { RtlLookupFunctionEntry(pc as u64, &mut base, std::ptr::null_mut()) };
    main != 0 && base == main
}

#[cfg(not(windows))]
fn in_title(_: usize) -> bool {
    false
}

/// The kernel reported `pages` 4 KiB pages written in the 64 KiB page at `at`.
pub fn written(at: usize, pages: u32) {
    if let Some(s) = state() {
        let mut id = lookup(s, at);
        if id == 0 {
            id = region_class(s, at);
        }
        s.c.written[id].fetch_add(u64::from(pages), Ordering::Relaxed);
    }
}

/// For a write outside every recorded allocation: a class per host region
/// (its allocation base, type and protection), recorded as a range so the
/// next lookup finds it. Only on the write-watch path, never in the fault
/// handler.
#[cfg(windows)]
fn region_class(s: &State, at: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of our own address space.
    let n = unsafe { VirtualQuery(at as *const _, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
    if n == 0 {
        return 0;
    }
    let label = format!(
        "unclassified region allocation_base={:#x} type={:#x} protect={:#x}",
        mbi.AllocationBase as usize, mbi.Type, mbi.AllocationProtect
    );
    let base = mbi.BaseAddress as usize;
    let id = class_of(s, label);
    s.ranges.write().unwrap_or_else(|e| e.into_inner()).insert(base, (base + mbi.RegionSize, id));
    id as usize
}

#[cfg(not(windows))]
fn region_class(_: &State, _: usize) -> usize {
    0
}

/// A frame was presented.
pub fn frame() {
    let Some(s) = state() else { return };
    let f = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
    let n = s.names.lock().unwrap_or_else(|e| e.into_inner()).1.len();
    let mut last = s.last.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(file) = &s.file {
        let mut w = file.lock().unwrap_or_else(|e| e.into_inner());
        for id in 0..n {
            let now = (s.c.faults[id].load(Ordering::Relaxed), s.c.written[id].load(Ordering::Relaxed));
            let (df, dw) = (now.0 - last.0[id].0, now.1 - last.0[id].1);
            let tf = s.c.title_faults[id].load(Ordering::Relaxed);
            let dt = tf - last.2[id];
            if df != 0 || dw != 0 {
                let _ = writeln!(w, "{f}\t{id}\t{df}\t{dt}\t{dw}");
            }
            last.0[id] = now;
            last.2[id] = tf;
        }
    } else {
        for id in 0..n {
            last.0[id] = (s.c.faults[id].load(Ordering::Relaxed), s.c.written[id].load(Ordering::Relaxed));
        }
    }
    if !f.is_multiple_of(WINDOW) {
        return;
    }
    let names = s.names.lock().unwrap_or_else(|e| e.into_inner()).1.clone();
    let mut rows: Vec<(u64, usize, f64, f64)> = (0..n)
        .map(|id| {
            let (df, dw) = (last.0[id].0 - last.1[id].0, last.0[id].1 - last.1[id].1);
            (df + dw, id, df as f64 / WINDOW as f64, dw as f64 / WINDOW as f64)
        })
        .filter(|r| r.0 > 0)
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let quiet = n - rows.len();
    let top: Vec<String> = rows.iter().take(8).map(|&(_, id, fp, wp)| format!("[{id}] {} faults/frame {fp:.1} pages/frame {wp:.1}", names[id])).collect();
    tracing::info!(frame = f, classes = n, active = rows.len(), quiet, top = %top.join(" | "), "scarlett mem stats (per-frame averages, last 120 frames)");
    let l = &mut *last;
    l.1.clone_from(&l.0);
    if let (Some(p), Some(file)) = (&s.path, &s.file) {
        let _ = file.lock().unwrap_or_else(|e| e.into_inner()).flush();
        let mut t = String::from("class\tlabel\tallocations\tbytes\n");
        for (id, name) in names.iter().enumerate() {
            t.push_str(&format!("{id}\t{name}\t{}\t{}\n", s.c.allocs[id].load(Ordering::Relaxed), s.c.bytes[id].load(Ordering::Relaxed)));
        }
        let mut cp = p.clone().into_os_string();
        cp.push(".classes.tsv");
        let _ = std::fs::write(cp, t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> State {
        State {
            ranges: RwLock::new(BTreeMap::new()),
            names: Mutex::new((HashMap::from([("unclassified".to_string(), 0)]), vec!["unclassified".to_string()])),
            c: counters(),
            last: Mutex::new((vec![(0, 0); MAX_CLASSES], vec![(0, 0); MAX_CLASSES], vec![0; MAX_CLASSES])),
            file: None,
            path: None,
        }
    }

    #[test]
    fn addresses_take_the_class_of_their_allocation() {
        let s = fresh();
        note_class(&s, 0x1000_0000, 0x20_0000, "XMemVirtualAlloc a".into());
        note_class(&s, 0x2000_0000, 0x1_0000, "resource b".into());
        assert_eq!(lookup(&s, 0x1000_0000), 1);
        assert_eq!(lookup(&s, 0x101f_ffff), 1);
        assert_eq!(lookup(&s, 0x1020_0000), 0, "past the end");
        assert_eq!(lookup(&s, 0x2000_8000), 2);
        assert_eq!(lookup(&s, 0x0fff_ffff), 0, "before any");
        note_class(&s, 0x3000_0000, 0x1000, "XMemVirtualAlloc a".into());
        assert_eq!(lookup(&s, 0x3000_0000), 1, "same label, same class");
        assert_eq!(s.c.allocs[1].load(Ordering::Relaxed), 2);
        assert_eq!(s.c.bytes[1].load(Ordering::Relaxed), 0x20_1000);
    }
}
