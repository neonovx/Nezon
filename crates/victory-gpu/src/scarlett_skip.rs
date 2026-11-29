//! GameBuild `SCARLETT_SKIP_TEX_MAP=1`: physical pages the title maps into
//! a texture it reads from (no render target, depth or unordered access
//! flag) are not mapped at the title's address. Off by default.
//!
//! Why: the frame-time spikes come from the title's streaming, which maps
//! and unmaps 64 KiB pages one by one; each host map waits for the
//! process's address-space lock (`xmem::side_by_side`). Round 3 and 5 of
//! the GameBuild live tests found texture memory written by nobody but
//! DirectStorage, and read by the title's own code for 0.6% of textures
//! (the read probe).
//!
//! How (the runtime side is in `victory-hle` `xmem`):
//! - The range stays a placeholder. The section's pages are committed
//!   through the runtime's own view of the whole section, everything the
//!   runtime notes of a mapping is noted as if mapped (who shows which
//!   page, the GPU side's views), and DirectStorage writes the pages
//!   through that same view, as it already does.
//! - The runtime's reads and writes of title memory through
//!   [`crate::host::copy_mapped`] go to the section view for deferred
//!   ranges ([`copy`]), so uploads of these textures see their bytes.
//! - Any other access faults (the title's code, or a read in place by the
//!   runtime): the fault maps the range for real then and goes on
//!   ([`fault`]), counted as the title's or the runtime's.
//!
//! The pieces of `xmem` that do this reach us as [`Hooks`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock, RwLock};

/// 64 KiB, the console's page and what textures are noted by.
const PAGE: usize = 64 << 10;

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("SCARLETT_SKIP_TEX_MAP").is_some_and(|v| v == "1");
        if on {
            tracing::info!("scarlett skip: host maps of texture pages deferred to first access (SCARLETT_SKIP_TEX_MAP=1)");
        }
        on
    })
}

/// `VICTORY_DEFER_ALIASES=1` (off by default; audit mode for now): every page
/// the title's Scatter or the GPU's page-mapping copies map is deferred the
/// same way, textures or not. Each such page is a second view of a page the
/// title's pool shows already (memory-layer Phase 0: 100% of them), so the
/// runtime reads and writes it through the section's own view, and only an
/// access in place maps it, counted as the title's or the runtime's, with
/// the runtime's stacks (target: none of the runtime's). Kernel file reads
/// into it go through the section's view too (`victory_hle` `files`).
pub fn aliases() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_DEFER_ALIASES").is_some_and(|v| v == "1");
        if on {
            tracing::info!("deferred aliases: page maps of the title's Scatter and the GPU's page copies deferred to first access (VICTORY_DEFER_ALIASES=1)");
        }
        on
    })
}

// ------------------------------------------------------------------ textures

/// 64 KiB pages under a texture the title fills, and how many such
/// textures cover each (the title places several over the same memory).
static TEXTURES: LazyLock<RwLock<HashMap<usize, u32>>> = LazyLock::new(Default::default);

fn pages(at: usize, len: usize) -> std::ops::Range<usize> {
    at / PAGE..at.saturating_add(len).div_ceil(PAGE)
}

/// A texture the title fills was made over `[at, at + len)`.
pub(crate) fn texture_made(at: usize, len: usize) {
    if !on() || at == 0 || len == 0 {
        return;
    }
    let mut t = TEXTURES.write().unwrap_or_else(|e| e.into_inner());
    for p in pages(at, len) {
        *t.entry(p).or_default() += 1;
    }
}

/// That texture is gone.
pub(crate) fn texture_gone(at: usize, len: usize) {
    if !on() || at == 0 || len == 0 {
        return;
    }
    let mut t = TEXTURES.write().unwrap_or_else(|e| e.into_inner());
    for p in pages(at, len) {
        if let Some(n) = t.get_mut(&p) {
            *n -= 1;
            if *n == 0 {
                t.remove(&p);
            }
        }
    }
}

/// Whether every page of `[at, at + len)` lies under a texture the title
/// fills: what the runtime may leave unmapped.
pub fn is_texture(at: usize, len: usize) -> bool {
    if !on() || len == 0 {
        return false;
    }
    let t = TEXTURES.read().unwrap_or_else(|e| e.into_inner());
    !t.is_empty() && pages(at, len).all(|p| t.contains_key(&p))
}

// ------------------------------------------------------------------ hooks

/// What `xmem` does for us.
pub struct Hooks {
    /// Copies up to `len` bytes between `buf` and the deferred range
    /// holding title address `at` (`write`: into it), through the section's
    /// view; the bytes copied, 0 if `at` is not deferred.
    pub copy: fn(buf: *mut u8, at: usize, len: usize, write: bool) -> usize,
    /// The first address in `[at, end)` that is deferred.
    pub next: fn(at: usize, end: usize) -> Option<usize>,
    /// Maps the deferred range holding `at` for real; false if none does or
    /// the host refused.
    pub materialize: fn(at: usize) -> bool,
    /// Whether all of `[at, at + len)` is deferred.
    pub all: fn(at: usize, len: usize) -> bool,
    /// Where the section's own view holds all of `[at, at + len)`, if all
    /// of it is deferred and one run there.
    pub window: fn(at: usize, len: usize) -> Option<usize>,
}

/// Where the runtime should read or write the title's `[at, at + len)`
/// instead, without mapping it: the section's own view, when all of it is
/// deferred and one run there (`None`: in place, as before). For the
/// runtime's own accesses in place (refresh, copy-back, compare).
pub(crate) fn window(at: usize, len: usize) -> Option<usize> {
    if NOW.load(Ordering::Acquire) == 0 || len == 0 {
        return None;
    }
    (HOOKS.get()?.window)(at, len)
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

pub fn set_hooks(hooks: Hooks) {
    let _ = HOOKS.set(hooks);
}

/// Deferred ranges now (kept by `xmem`): with none, nothing here looks further.
static NOW: AtomicUsize = AtomicUsize::new(0);

// ------------------------------------------------------------------ counters

static C: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
const DEFERRED: usize = 0; // ranges left unmapped
const DEFERRED_PAGES: usize = 1; // their 64 KiB pages
const FALLBACK: usize = 2; // wanted, but mapped (no section view)
const BY_TITLE: usize = 3; // mapped at a fault in the title's code
const BY_RUNTIME: usize = 4; // mapped at a fault in the runtime's
const READ: usize = 5; // bytes the runtime read through the section view
const WRITTEN: usize = 6; // bytes the runtime wrote through it
const DROPPED: usize = 7; // deferred ranges unmapped again without a fault
const KERNEL_VIEW: usize = 8; // kernel file reads sent to the section's view whole
const KERNEL_MAPPED: usize = 9; // deferred ranges mapped for a kernel file read
const COPY_READ: usize = 10; // of READ, bytes read by copy_mapped (copies at submission)

/// A kernel file read into deferred memory: sent to the section's own view
/// (`view`), or the ranges under it were mapped first (`mapped` of them).
pub fn kernel_read(view: bool, mapped: usize) {
    if view {
        C[KERNEL_VIEW].fetch_add(1, Ordering::Relaxed);
    }
    C[KERNEL_MAPPED].fetch_add(mapped as u64, Ordering::Relaxed);
}

/// Whether any range is deferred now (one atomic load: the flags-off cost).
pub fn any() -> bool {
    NOW.load(Ordering::Acquire) != 0
}

/// `xmem` left `len` bytes unmapped.
pub fn deferred(len: usize) {
    NOW.fetch_add(1, Ordering::AcqRel);
    C[DEFERRED].fetch_add(1, Ordering::Relaxed);
    C[DEFERRED_PAGES].fetch_add((len / PAGE) as u64, Ordering::Relaxed);
}

/// A deferred range was unmapped (`faulted`: mapped at a fault before).
pub fn undeferred(faulted: bool) {
    NOW.fetch_sub(1, Ordering::AcqRel);
    if !faulted {
        C[DROPPED].fetch_add(1, Ordering::Relaxed);
    }
}

/// A range `xmem` wanted to leave unmapped was mapped after all.
pub fn fell_back() {
    C[FALLBACK].fetch_add(1, Ordering::Relaxed);
}

/// Called once per presented frame: one line every 120 frames.
pub(crate) fn tick() {
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    if !on() && !aliases() {
        return;
    }
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if !frame.is_multiple_of(120) {
        return;
    }
    let v: Vec<u64> = C.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    tracing::info!(
        frame,
        deferred = v[DEFERRED],
        deferred_pages = v[DEFERRED_PAGES],
        deferred_now = NOW.load(Ordering::Relaxed),
        dropped_unfaulted = v[DROPPED],
        fallback = v[FALLBACK],
        mapped_title_fault = v[BY_TITLE],
        mapped_runtime_fault = v[BY_RUNTIME],
        read_mib = v[READ] >> 20,
        written_mib = v[WRITTEN] >> 20,
        read_by_copies_mib = v[COPY_READ] >> 20,
        kernel_reads_to_view = v[KERNEL_VIEW],
        kernel_reads_mapped = v[KERNEL_MAPPED],
        texture_pages = TEXTURES.read().map_or(0, |t| t.len()),
        aliases = aliases(),
        "scarlett skip (texture maps deferred)"
    );
    tracing::info!("scarlett skip: deferred blocks in the guards since the last line: {}", crate::watch::deferred_stats());
    // Audit: the runtime's mapping faults are what is left to route.
    if frame.is_multiple_of(if aliases() { 600 } else { 1200 }) {
        log_stacks();
    }
}

// ------------------------------------------------------------------ uses

/// [`crate::host::copy_mapped`]'s arguments when some of the title memory
/// is deferred: the deferred parts through the section view, the rest as
/// before. False (nothing done) when none of it is deferred.
pub(crate) fn copy(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) -> bool {
    if NOW.load(Ordering::Acquire) == 0 {
        return false;
    }
    let Some(h) = HOOKS.get() else { return false };
    let (title, buf) = if title_dst { (dst as usize, src as usize) } else { (src as usize, dst as usize) };
    let end = title + len;
    if (h.next)(title, end).is_none() {
        return false;
    }
    let mut at = title;
    while at < end {
        let k = (h.copy)((buf + (at - title)) as *mut u8, at, end - at, title_dst);
        if k > 0 {
            C[if title_dst { WRITTEN } else { READ }].fetch_add(k as u64, Ordering::Relaxed);
            if !title_dst {
                C[COPY_READ].fetch_add(k as u64, Ordering::Relaxed);
            }
            at += k;
            continue;
        }
        let stop = (h.next)(at + 1, end).unwrap_or(end);
        let (d, s) = if title_dst { (at, buf + (at - title)) } else { (buf + (at - title), at) };
        // Not deferred: read or written as before (this finds none of it
        // deferred, unless it was deferred meanwhile; then it reads zeros,
        // as a page unmapped meanwhile does).
        crate::host::copy_mapped(d as *mut u8, s as *const u8, stop - at, title_dst);
        at = stop;
    }
    true
}

/// [`crate::host`]'s read of title memory when some of it is deferred: the
/// deferred parts from the section view, the rest as before. `None` when
/// none of it is deferred; else whether all of it could be read.
pub(crate) fn read(src: *const u8, dst: *mut u8, len: usize) -> Option<bool> {
    if NOW.load(Ordering::Acquire) == 0 || len == 0 {
        return None;
    }
    let h = HOOKS.get()?;
    let (title, end) = (src as usize, src as usize + len);
    (h.next)(title, end)?;
    let mut at = title;
    let mut whole = true;
    while at < end {
        let k = (h.copy)(dst.wrapping_add(at - title), at, end - at, false);
        if k > 0 {
            C[READ].fetch_add(k as u64, Ordering::Relaxed);
            at += k;
            continue;
        }
        let stop = (h.next)(at + 1, end).unwrap_or(end);
        whole &= crate::host::read_plain(at as *const u8, dst.wrapping_add(at - title), stop - at);
        at = stop;
    }
    Some(whole)
}

/// Whether any of `[at, at + len)` is deferred: then it is not to be read
/// in place (that would fault and map it), but through [`copy`].
pub(crate) fn any_deferred(at: usize, len: usize) -> bool {
    NOW.load(Ordering::Acquire) != 0 && len != 0 && HOOKS.get().is_some_and(|h| (h.next)(at, at + len).is_some())
}

/// An access violation at `at` by the instruction at `pc`: if `at` is
/// deferred, it is mapped now and the access can go on.
pub(crate) fn fault(at: usize, pc: usize) -> bool {
    if NOW.load(Ordering::Acquire) == 0 {
        return false;
    }
    let Some(h) = HOOKS.get() else { return false };
    if !(h.materialize)(at) {
        return false;
    }
    let frames = note_stack(pc);
    // The title's own code, or a system routine (its memcpy in the C
    // runtime) it called: the frame after the faulting one is the title's.
    let title = crate::scarlett_mem::in_title_pc(pc)
        || frames
            .iter()
            .position(|&f| f == pc)
            .and_then(|i| frames.get(i + 1))
            .is_some_and(|&f| f != 0 && crate::scarlett_mem::in_title_pc(f));
    C[if title { BY_TITLE } else { BY_RUNTIME }].fetch_add(1, Ordering::Relaxed);
    true
}

// ------------------------------------------------------------------ who faults

const DEPTH: usize = 28;

/// Distinct call stacks of the faults that mapped a deferred range (the
/// faulting instruction first, then the stack as seen from the handler),
/// with how many faults each: which reader undoes the skip. At most 48.
static STACKS: std::sync::Mutex<Vec<(usize, [usize; DEPTH], u64)>> = std::sync::Mutex::new(Vec::new());

fn note_stack(pc: usize) -> [usize; DEPTH] {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    let mut frames = [0usize; DEPTH];
    // SAFETY: an out array of DEPTH pointers.
    unsafe { RtlCaptureStackBackTrace(0, DEPTH as u32, frames.as_mut_ptr().cast(), std::ptr::null_mut()) };
    // In a fault handler: no waiting.
    let Ok(mut s) = STACKS.try_lock() else { return frames };
    if let Some(e) = s.iter_mut().find(|e| e.0 == pc && e.1 == frames) {
        e.2 += 1;
    } else if s.len() < 48 {
        s.push((pc, frames, 1));
    }
    frames
}

/// `module+rva` of a code address.
fn place(at: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: looks up the module holding an address; no reference taken.
    let found = unsafe {
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, at as *const u16, &mut module)
    } != 0;
    if !found {
        return format!("{at:#x}");
    }
    let mut name = [0u16; 260];
    // SAFETY: a buffer of 260 characters.
    let n = unsafe { GetModuleFileNameW(module, name.as_mut_ptr(), 260) } as usize;
    let path = String::from_utf16_lossy(&name[..n]);
    let file = path.rsplit('\\').next().unwrap_or(&path).to_string();
    format!("{file}+{:#x}", at - module as usize)
}

/// The commonest fault stacks, one line each.
fn log_stacks() {
    let mut s = STACKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    s.sort_by(|a, b| b.2.cmp(&a.2));
    for (pc, frames, n) in s.iter().take(8) {
        let stack: Vec<String> = frames.iter().take_while(|&&f| f != 0).map(|&f| place(f)).collect();
        tracing::info!(faults = n, pc = place(*pc), stack = stack.join(" < "), "scarlett skip: a fault that mapped a deferred range");
    }
}

/// Whether all of `[at, at + len)` is deferred: then it can be read whole
/// through [`copy`], though nothing is mapped there.
pub(crate) fn all_deferred(at: usize, len: usize) -> bool {
    NOW.load(Ordering::Acquire) != 0 && HOOKS.get().is_some_and(|h| (h.all)(at, len))
}

#[cfg(test)]
mod tests {
    #[test]
    fn fault_stacks_name_their_module() {
        super::note_stack(super::place as usize);
        let s = super::STACKS.lock().unwrap().clone();
        assert!(!s.is_empty());
        let p = super::place(s[0].0);
        assert!(p.contains(".exe+0x"), "{p}");
    }
}