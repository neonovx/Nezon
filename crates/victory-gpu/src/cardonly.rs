//! Title buffers that only the GPU uses, kept on the card
//! (`VICTORY_CARD_ONLY_UAV=1`; off by default: an experiment).
//!
//! A committed buffer in a DEFAULT heap with unordered access is the GPU's
//! own scratch: the title made it for shaders to write, and D3D12's DEFAULT
//! heap is not one the CPU maps. Its copy is given the title's bytes once
//! (the seed), and from then on is neither refreshed from title memory nor
//! compared, fetched and merged back into it.
//!
//! Why: FSR's context (`Render_InitFsrContext_p95` -> `ffxCreateContext` ->
//! `amd_fidelityfx_upscaler_xbox.dll`) makes one such buffer of 21,045,760
//! bytes at start (x64dbg, 2026-11-27). Its memory is not write-watched, so
//! it went up whole every frame and came back whole (run 86: 21 MB each way,
//! 2.2 ms of upload, about a third of what was fetched).
//!
//! What it risks: the title's CPU reading or writing the buffer would see or
//! leave older bytes. A tripwire tells: some refreshes after the seed, the
//! buffer's whole pages are guarded, and any touch of them (the title's or
//! ours) is counted, with where it came from, on the log. A guard fires once
//! per page and lets the access go on.
//!
//! shortcut: a copy Victory let go and made again is seeded again from title
//! memory, which then lacks what shaders wrote: said once on the log.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// Whether the experiment is on (`VICTORY_CARD_ONLY_UAV=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ONLY_UAV").is_some_and(|v| v == "1"))
}

/// Admit only Scarlett's observed FSR scratch allocation in this experiment.
pub(crate) fn skip_guards(heap_kind: u32, flags: u32, len: u64) -> bool {
    const DEFAULT: u32 = 1;
    const ALLOW_UNORDERED_ACCESS: u32 = 4;
    const FSR_SCRATCH_BYTES: u64 = 21_045_760;
    static ON: OnceLock<bool> = OnceLock::new();
    heap_kind == DEFAULT
        && flags & ALLOW_UNORDERED_ACCESS != 0
        && len == FSR_SCRATCH_BYTES
        && *ON.get_or_init(|| std::env::var_os("VICTORY_GPU_OWNED_SKIP_GUARDS").is_some_and(|v| v == "1"))
}

/// The smallest buffer kept on the card (`VICTORY_CARD_ONLY_UAV_MIN_KB`,
/// 1024 unset): small results are what a title reads back, if anything.
fn min_bytes() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_CARD_ONLY_UAV_MIN_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1024)
            * 1024
    })
}

/// Refreshes after the seed before the tripwire is armed: by then the seed
/// has been copied (it reads title memory, and would trip it).
const ARM_AFTER: u64 = 64;

struct Kept {
    end: u64,
    /// Copies seeded from title memory: more than one lost shader writes.
    seeds: u64,
}

static KEPT: Mutex<BTreeMap<u64, Kept>> = Mutex::new(BTreeMap::new());

fn kept() -> std::sync::MutexGuard<'static, BTreeMap<u64, Kept>> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of refreshes not done, bytes of shader writes not copied back,
/// seeds, buffers kept now.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A committed buffer was made: kept on the card if it is the GPU's own.
pub(crate) fn made(start: u64, len: u64, heap_kind: u32, flags: u32, dimension: u32) {
    const BUFFER: u32 = 1;
    const DEFAULT: u32 = 1;
    const ALLOW_UNORDERED_ACCESS: u32 = 4;
    if !on() || dimension != BUFFER || heap_kind != DEFAULT || flags & ALLOW_UNORDERED_ACCESS == 0 || len < min_bytes() {
        return;
    }
    kept().insert(start, Kept { end: start + len, seeds: 0 });
    STATS[3].fetch_add(1, Ordering::Relaxed);
    report();
    tracing::info!(
        start = format_args!("{start:#x}"),
        len,
        "card-only: a DEFAULT-heap UAV buffer is kept on the card; seeded once, never refreshed or copied back (VICTORY_CARD_ONLY_UAV)"
    );
}

/// The title released a buffer.
pub(crate) fn released(start: u64) {
    if !on() {
        return;
    }
    let gone = kept().remove(&start);
    if let Some(gone) = gone {
        STATS[3].fetch_sub(1, Ordering::Relaxed);
        disarm(start, gone.end);
    }
}

/// Whether title memory `[start, start + len)` lies in a kept buffer.
pub(crate) fn holds(start: u64, len: u64) -> bool {
    if !on() {
        return false;
    }
    kept()
        .range(..=start)
        .next_back()
        .is_some_and(|(_, k)| start + len <= k.end)
}

/// A copy of a kept buffer is seeded from title memory.
pub(crate) fn seeded(start: u64) {
    STATS[2].fetch_add(1, Ordering::Relaxed);
    let mut kept = kept();
    let Some((&at, k)) = kept.range_mut(..=start).next_back() else {
        return;
    };
    k.seeds += 1;
    if k.seeds == 2 {
        tracing::warn!(
            start = format_args!("{at:#x}"),
            "card-only: a kept buffer's copy was made again and seeded from title memory; what shaders wrote before is lost"
        );
    }
}

/// A refresh of `len` bytes was not done; `skips` so far for the copy.
pub(crate) fn skipped_refresh(start: u64, len: u64, skips: u64) {
    STATS[0].fetch_add(len, Ordering::Relaxed);
    if skips == ARM_AFTER {
        let end = kept().range(..=start).next_back().map(|(_, k)| k.end);
        if let Some(end) = end {
            arm(start, end);
        }
    }
}

/// Shader writes of `len` bytes stay on the card.
pub(crate) fn skipped_back(len: u64) {
    STATS[1].fetch_add(len, Ordering::Relaxed);
}

/// Touches the tripwire caught: (count, then per slot the address touched
/// and the instruction that touched it).
static TOUCHES: AtomicU64 = AtomicU64::new(0);
const SLOTS: usize = 32;
static TOUCHED: [[AtomicU64; 2]; SLOTS] = [const { [const { AtomicU64::new(0) }; 2] }; SLOTS];
/// Guarded ranges, page-aligned, for the handler (no locks in it).
const RANGES: usize = 16;
static ARMED: [[AtomicU64; 2]; RANGES] = [const { [const { AtomicU64::new(0) }; 2] }; RANGES];

fn arm(start: u64, end: u64) {
    use windows_sys::Win32::System::Memory::{PAGE_GUARD, PAGE_READWRITE, VirtualProtect};
    const PAGE: u64 = 4096;
    let (from, to) = (start.div_ceil(PAGE) * PAGE, end / PAGE * PAGE);
    if to <= from {
        return;
    }
    let Some(slot) = ARMED.iter().find(|r| {
        r[0].compare_exchange(0, from, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    }) else {
        tracing::warn!("card-only: no room for another tripwire");
        return;
    };
    slot[1].store(to, Ordering::Release);
    install();
    let mut old = 0;
    // SAFETY: whole pages of a buffer's own memory, which stays committed
    // while the buffer lives (`released` takes the guard off first).
    let ok = unsafe { VirtualProtect(from as *const _, (to - from) as usize, PAGE_READWRITE | PAGE_GUARD, &mut old) };
    tracing::info!(
        from = format_args!("{from:#x}"),
        len = to - from,
        ok = ok != 0,
        was = format_args!("{old:#x}"),
        "card-only: tripwire armed on the kept buffer's pages"
    );
}

fn disarm(start: u64, end: u64) {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    for r in &ARMED {
        let from = r[0].load(Ordering::Acquire);
        if from != 0 && from >= start && from < end {
            let to = r[1].load(Ordering::Acquire);
            let mut old = 0;
            // SAFETY: as in `arm`; the buffer is not freed yet.
            unsafe { VirtualProtect(from as *const _, (to - from) as usize, PAGE_READWRITE, &mut old) };
            r[1].store(0, Ordering::Release);
            r[0].store(0, Ordering::Release);
        }
    }
}

fn install() {
    use windows_sys::Win32::Foundation::{NTSTATUS, STATUS_GUARD_PAGE_VIOLATION};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_guard(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != STATUS_GUARD_PAGE_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = r.ExceptionInformation[1] as u64;
        let ours = ARMED.iter().any(|g| {
            let from = g[0].load(Ordering::Acquire);
            from != 0 && at >= from && at < g[1].load(Ordering::Acquire)
        });
        if !ours {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        // The system took the guard off the page: the access goes on.
        let n = TOUCHES.fetch_add(1, Ordering::Relaxed) as usize;
        if n < SLOTS {
            TOUCHED[n][0].store(at, Ordering::Relaxed);
            TOUCHED[n][1].store(r.ExceptionAddress as u64, Ordering::Relaxed);
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only reads atomics and the exception record.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_guard));
    });
}

/// The module an instruction lies in, and its offset there.
fn where_is(ip: u64) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
        GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: asks which module holds an address; no reference is kept.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            ip as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return format!("{ip:#x} (no module)");
    }
    let mut name = [0u16; 260];
    // SAFETY: room for 260 characters.
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), name.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit('\\').next().unwrap_or(&path).to_owned();
    format!("{file}+{:#x}", ip - module as u64)
}

/// A thread that says, every 10 s while something is kept, what was saved
/// and what the tripwire caught.
fn report() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-card-only".into()).spawn(|| {
            let mut said = 0usize;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(10));
                let mb = |i: usize| STATS[i].load(Ordering::Relaxed) as f64 / 1e6;
                let touches = TOUCHES.load(Ordering::Relaxed);
                tracing::info!(
                    "card-only (VICTORY_CARD_ONLY_UAV): {} buffers kept; {:.0} MB of refreshes and {:.0} MB of copy-backs not done so far; {} seeds; tripwire touches {}",
                    STATS[3].load(Ordering::Relaxed),
                    mb(0),
                    mb(1),
                    STATS[2].load(Ordering::Relaxed),
                    touches,
                );
                let upto = (touches as usize).min(SLOTS);
                for t in &TOUCHED[said.min(upto)..upto] {
                    let (at, ip) = (t[0].load(Ordering::Relaxed), t[1].load(Ordering::Relaxed));
                    tracing::warn!(
                        at = format_args!("{at:#x}"),
                        by = %where_is(ip),
                        "card-only: the CPU touched a kept buffer (tripwire)"
                    );
                }
                said = upto;
            }
        });
    });
}
