//! `xmem.dll`: console memory, served from host memory. The GPU side works
//! from CPU addresses (unified memory), so memory types and bandwidth
//! classes change nothing here; what constrains addresses (alignment,
//! 2 MiB pages, address-bit limits) is honoured.
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::alloc::{Layout, alloc, dealloc};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_COMMITMENT_LIMIT, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, PAGE_NOACCESS, PAGE_READWRITE, SEC_COMMIT,
    SEC_RESERVE, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2, VirtualFree, VirtualQueryEx,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::BOOL;

use crate::{HleModule, hle_export};

const MIB: usize = 1 << 20;

/// Whether we run under Wine (its ntdll exports `wine_get_version`).
pub(crate) fn on_wine() -> bool {
    static WINE: LazyLock<bool> = LazyLock::new(|| {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
        // SAFETY: plain lookups in ntdll, always loaded.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    });
    *WINE
}

/// Standard memory the title has handed to the system.
static TRANSFERRED: AtomicUsize = AtomicUsize::new(0);

// Console additions to the host's flags.
/// 2 MiB pages; the host reads this bit as large pages, which need a
/// privilege.
const PAGES_2M: u32 = 0x2000_0000;
/// With `PAGES_2M`: 64 KiB pages; the host reads it as AWE memory.
const PAGES_64K_BIT: u32 = 0x40_0000;
const PAGES_64K: u32 = PAGES_2M | PAGES_64K_BIT;
/// The host's protection constants and `PAGE_GUARD`. Above them the console
/// adds GPU access bits (0x800-0x40000). Write-combining and uncached are
/// dropped too: our GPU side reads this memory through the CPU.
const HOST_PROTECTION: u32 = 0x1ff;
/// The console's GPU page protections (`PAGE_GRAPHICS_*`) in the `protect` of
/// `XMemVirtualAlloc` and `VirtualProtect`. Memory with a read-only one
/// (`READONLY`, `EXECUTE`, `EXECUTE_READ`) and no writable one (`READWRITE`,
/// `EXECUTE_READWRITE`) is memory shaders cannot write on the console.
/// (`PAGE_GRAPHICS_NOACCESS`, 0x800, is left out: titles ask for
/// `PAGE_NOACCESS | PAGE_GRAPHICS_NOACCESS` on empty placeholders before they
/// replace parts of them.) From the victory-changes build.
const PAGE_GRAPHICS_READONLY: u32 = 0x0000_1000;
const PAGE_GRAPHICS_READWRITE: u32 = 0x0000_2000;
const PAGE_GRAPHICS_EXECUTE: u32 = 0x0000_4000;
const PAGE_GRAPHICS_EXECUTE_READ: u32 = 0x0000_8000;
const PAGE_GRAPHICS_EXECUTE_READWRITE: u32 = 0x0001_0000;
const PAGE_GRAPHICS_RO_MASK: u32 = PAGE_GRAPHICS_READONLY | PAGE_GRAPHICS_EXECUTE | PAGE_GRAPHICS_EXECUTE_READ;
const PAGE_GRAPHICS_RW_MASK: u32 = PAGE_GRAPHICS_READWRITE | PAGE_GRAPHICS_EXECUTE_READWRITE;

/// Tells the GPU side whether `[at, at + size)` is read-only or writable to
/// the GPU, by the console protection `asked` (only with
/// `VICTORY_GPU_RO_SKIP=1`, which uses it).
fn note_gpu_protection(at: usize, size: usize, asked: u32) {
    if at == 0 || size == 0 || !victory_gpu::gpu_ro_skip() {
        return;
    }
    if asked & PAGE_GRAPHICS_RO_MASK != 0 && asked & PAGE_GRAPHICS_RW_MASK == 0 {
        victory_gpu::title_memory_gpu_readonly(at, size);
    } else if asked & PAGE_GRAPHICS_RW_MASK != 0 {
        victory_gpu::title_memory_gpu_writable(at, size);
    }
}
/// XMem flags of memory both processors reach: all of ours.
const GRAPHICS: u64 = 3;
/// XMem flag bit of 32-bit graphics memory.
const ADDRESS_32BIT: u64 = 4;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// The addresses XMem `flags` allow, first and last: the low 4 GiB for
/// 32-bit memory; else from 4 GiB (kept for 32-bit requests, which the
/// title's big pools would otherwise crowd out) up to 46 down to 40 bits
/// from the field at bit 12, or 40 bits without one: the console keeps
/// title memory there, and its ray-tracing structures must be (
/// the title's BVH builder refuses one above; the title asks for its GPU heap
/// with no field). Decision 0001.
fn address_range(flags: u64) -> (usize, usize) {
    let bits = match (flags & ADDRESS_32BIT, flags >> 12 & 7) {
        (0, 0) => 40,
        (0, field) => 47 - field,
        _ => return (0, u32::MAX as usize),
    };
    (1 << 32, (1 << bits) - 1)
}

pub extern "system" fn XMemVirtualAlloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    let p = virtual_alloc(base, size, kind, flags, protect);
    // GameBuild Step 1 (SCARLETT_MEM_STATS=1): measurement only.
    if !p.is_null() && victory_gpu::scarlett_mem::on() {
        victory_gpu::scarlett_mem::note(
            p as usize,
            size,
            format_args!("XMemVirtualAlloc kind={kind:#x} flags={flags:#x} protect={protect:#x}"),
        );
    }
    p
}

/// `VICTORY_HEAP_TWIN` (off by default; `victory_gpu::heap_twin_wanted`):
/// the title's graphics heap (one 32-bit reservation of the known size and
/// allocation type, later split into parts that are given physical pages) is
/// plain private memory below 4 GiB that the kernel watches for writes,
/// committed at once. The title's splits, joins and page mappings in it are
/// answered without doing anything, and the physical pages it gives for it
/// stay unused (Step 0 found none of them shown anywhere else). Ported from
/// Darner's xmem (read only). Without the switch nothing here runs.
///
/// The heap's range, `[start, end)` (end 0: none).
static PRIVATE_HEAP: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// Calls in the private heap answered without doing anything: placeholder
/// parts made, page maps, scatter maps, splits and joins.
static PRIVATE_HEAP_CALLS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Whether `[at, at + len)` lies in the private heap ([`PRIVATE_HEAP`]).
fn in_private_heap(at: usize, len: usize) -> bool {
    let end = PRIVATE_HEAP[1].load(Ordering::Relaxed);
    end != 0 && at >= PRIVATE_HEAP[0].load(Ordering::Relaxed) && at.saturating_add(len) <= end
}

/// Counts a call answered in the private heap, said the 1st, 2nd, 4th.. time.
fn private_heap_call(which: usize, at: usize, len: usize) {
    const WHAT: [&str; 4] = ["placeholder part", "page map", "scatter map", "split or join"];
    let n = PRIVATE_HEAP_CALLS[which].fetch_add(1, Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(
            what = WHAT[which],
            times = n,
            last = format_args!("{at:#x}+{len:#x}"),
            "a call in the private graphics heap answered without doing anything (VICTORY_HEAP_TWIN)"
        );
    }
}

/// [`PRIVATE_HEAP`]: the heap, `size` bytes below 4 GiB (`None`: refused, the
/// heap is reserved as always).
fn private_heap(size: usize) -> Option<usize> {
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: 0x1_0000 as *mut c_void,
        HighestEndingAddress: u32::MAX as usize as *mut c_void,
        Alignment: 0,
    };
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // SAFETY: a new allocation; the parameter points at `requirements`, which
    // outlives the call.
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            size,
            MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
            PAGE_READWRITE,
            &mut parameter,
            1,
        )
    } as usize;
    if at == 0 {
        tracing::warn!(
            size,
            error = %std::io::Error::last_os_error(),
            "the title's graphics heap as private memory refused: reserved as always (VICTORY_HEAP_TWIN)"
        );
        return None;
    }
    PRIVATE_HEAP[0].store(at, Ordering::Relaxed);
    PRIVATE_HEAP[1].store(at + size, Ordering::Relaxed);
    victory_gpu::title_memory_allocated(at, size);
    // A write-watched reservation of our choosing, as any other.
    victory_gpu::title_memory_reserved(at, size);
    if victory_gpu::gpu_ro_skip() {
        victory_gpu::title_memory_gpu_writable(at, size);
    }
    victory_gpu::title_heap_private(at, size);
    Some(at)
}

fn virtual_alloc(
    base: *mut c_void,
    size: usize,
    kind: u32,
    flags: u64,
    protect: u32,
) -> *mut c_void {
    // The title's graphics heap as private memory ([`private_heap`]; only
    // with `VICTORY_HEAP_TWIN`).
    if base.is_null()
        && flags & ADDRESS_32BIT != 0
        && let Some((heap_kind, heap_size)) = victory_gpu::heap_twin_wanted()
    {
        if kind == heap_kind && size == heap_size {
            if let Some(at) = private_heap(size) {
                if protect & 0x400 != 0 {
                    victory_gpu::title_memory_write_combined(at, size);
                }
                note_gpu_protection(at, size, protect);
                note_protection(protect, kind, flags, at, size);
                return at as *mut c_void;
            }
        } else if size == heap_size || kind == heap_kind {
            // Near the layout but not it: another build? Said once.
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!(
                    size = format_args!("{size:#x}"),
                    kind = format_args!("{kind:#x}"),
                    "a 32-bit reservation close to the graphics heap's layout but not it: reserved as always (VICTORY_HEAP_TWIN, VICTORY_HEAP_TWIN_LAYOUT)"
                )
            });
        }
    }
    // One of its parts made: already there (its protection is noted).
    if !base.is_null() && kind & MEM_REPLACE_PLACEHOLDER != 0 && in_private_heap(base as usize, size) {
        if protect & 0x400 != 0 {
            victory_gpu::title_memory_write_combined(base as usize, size);
        }
        note_gpu_protection(base as usize, size, protect);
        private_heap_call(0, base as usize, size);
        return base;
    }
    let (lowest, highest) = address_range(flags);
    let mut requirements = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: lowest as *mut c_void,
        HighestEndingAddress: highest as *mut c_void,
        Alignment: if kind & (PAGES_2M | PAGES_64K_BIT) == PAGES_2M {
            2 * MIB
        } else {
            0
        },
    };
    let asked = protect;
    let mut protect = match protect & HOST_PROTECTION {
        0 => PAGE_NOACCESS,
        p => p,
    };
    // A reservation of 64 KiB pages takes physical pages later
    // (`XMemMapPhysicalPages`); on the host only a placeholder can.
    // shortcut: committing part of such a reservation later would fail
    // (the title's 23 calls never do); replace that part of the
    // placeholder then.
    let placeholder = kind & PAGES_64K == PAGES_64K && kind & MEM_COMMIT == 0;
    if placeholder {
        if kind & MEM_REPLACE_PLACEHOLDER != 0 {
            // Part of a placeholder the title split: it stays one. Whether the
            // part is write-combined is noted all the same (`VICTORY_WC_NO_BACK`).
            if !base.is_null() && asked & 0x400 != 0 {
                victory_gpu::title_memory_write_combined(base as usize, size);
            }
            // Part of a placeholder the title split: it stays one. Its GPU
            // protection is noted all the same: the parts of one placed
            // buffer may differ (a constant ring `PAGE_GRAPHICS_EXECUTE_READ`,
            // pools `PAGE_GRAPHICS_READWRITE`).
            if !base.is_null() {
                note_gpu_protection(base as usize, size, asked);
            }
            return base;
        }
        protect = PAGE_NOACCESS;
    }
    let mut kind = kind & !(PAGES_2M | PAGES_64K_BIT);
    if placeholder {
        kind |= MEM_RESERVE | MEM_RESERVE_PLACEHOLDER;
    }
    let mut parameter = MEM_EXTENDED_PARAMETER::default();
    parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
    // Address requirements apply to reservations at an address of our choice.
    let constrained = base.is_null();
    if constrained {
        kind |= MEM_RESERVE;
        // The GPU side copies only the pages the title wrote since its last
        // copy (`victory_gpu`, decision 0007); placeholders cannot be
        // watched (their physical-page views are copied whole).
        if kind & MEM_RESERVE_PLACEHOLDER == 0 {
            kind |= MEM_WRITE_WATCH;
        }
    }
    // SAFETY: the title's own arguments, cleaned of console bits; the
    // parameter points at `requirements`, which outlives the call.
    let at = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            base,
            size,
            kind,
            protect,
            if constrained {
                &mut parameter
            } else {
                std::ptr::null_mut()
            },
            constrained.into(),
        )
    };
    if at.is_null() {
        let error = std::io::Error::last_os_error();
        if kind & MEM_COMMIT != 0 {
            commit_refused(size, "virtual memory", error);
        } else {
            tracing::warn!(
                size,
                kind = format_args!("{kind:#x}"),
                flags = format_args!("{flags:#x}"),
                %error,
                "XMemVirtualAlloc refused"
            );
        }
    }
    if base.is_null() {
        tracing::debug!(
            size,
            kind = format_args!("{kind:#x}"),
            flags = format_args!("{flags:#x}"),
            at = format_args!("{at:p}"),
            "XMemVirtualAlloc"
        );
    }
    if !at.is_null() && !placeholder {
        victory_gpu::title_memory_allocated(at as usize, size);
    }
    // A write-watched reservation of our choosing: where its kernel askings
    // must end (`VICTORY_ASK_SPANS=2`; noted whatever the switch, which only
    // reads it).
    if !at.is_null() && constrained && kind & MEM_WRITE_WATCH != 0 {
        victory_gpu::title_memory_reserved(at as usize, size);
    }
    // Write-combined (the console's 0x400): memory the title's CPU writes and
    // does not read (`VICTORY_WC_NO_BACK`).
    if !at.is_null() && asked & 0x400 != 0 {
        victory_gpu::title_memory_write_combined(at as usize, size);
    }
    if !at.is_null() {
        // A new reservation: nothing noted of what was at its address before
        // (a split reservation let go whole) holds.
        if constrained && victory_gpu::gpu_ro_skip() {
            victory_gpu::title_memory_gpu_writable(at as usize, size);
        }
        note_gpu_protection(at as usize, size, asked);
    }
    note_protection(asked, kind, flags, at as usize, size);
    at
}

/// What the title asks its memory to be (the console's protection, with the
/// bits that say how each processor reaches it: 0x200 uncached, 0x400
/// write-combined, 0x800 and on the GPU's): said for the 1st, 2nd, 4th.. time of
/// each, with how much so far. (For placing it: memory the CPU reaches
/// uncached or write-combined is memory it does not read.)
fn note_protection(protect: u32, kind: u32, flags: u64, at: usize, size: usize) {
    type Seen = std::collections::HashMap<(u32, u32, u64), (u64, usize)>;
    static SEEN: std::sync::Mutex<Option<Seen>> = std::sync::Mutex::new(None);
    let (n, bytes) = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let e = seen.get_or_insert_with(Default::default).entry((protect, kind, flags)).or_default();
        *e = (e.0 + 1, e.1 + size);
        *e
    };
    if n.is_power_of_two() {
        tracing::info!(
            "title memory asked for as protection {protect:#x}, kind {kind:#x}, flags {flags:#x}: {n} times, {} MB, last {at:#x}+{size:#x}",
            bytes >> 20
        );
    }
}

/// `MEMORY_BASIC_INFORMATION` (the console's first 0x30 bytes are the
/// same), then the XMem flags and tag.
#[repr(C)]
pub struct BasicInformation {
    host: MEMORY_BASIC_INFORMATION,
    flags: u64,
    tag_code: u32,
    tag: [u8; 4],
}

// shortcut: every committed page reports graphics memory and no tag, since
// all of it is GPU-reachable here (the title's BVH builder, the
// only caller, wants graphics memory); remember the flags of
// `XMemVirtualAlloc` regions if a title tells CPU-only memory apart.
pub extern "system" fn XMemVirtualQuery(
    process: HANDLE,
    address: *const c_void,
    out: *mut BasicInformation,
) -> BOOL {
    let size = size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: the title passes room for the whole structure; the host
    // fails on a null one.
    unsafe {
        if VirtualQueryEx(process, address, out.cast(), size) == 0 {
            return 0;
        }
        let info = &mut *out;
        info.flags = if info.host.State == MEM_COMMIT {
            GRAPHICS
        } else {
            0
        };
        info.tag_code = 0;
        info.tag = [0; 4];
    }
    1
}

// `XMemAlloc` attributes: alignment as log2 (5 bits at 24, 4 bytes and up
// from 2), then the memory type, then bit 33: a 32-bit address.
const ALIGNMENT_SHIFT: u64 = 24;
const ALLOC_32BIT: u64 = 1 << 33;
/// Our block header: the block's size and alignment, just below the
/// pointer handed out.
const HEADER: usize = 2 * size_of::<usize>();

fn layout(size: usize, attributes: u64) -> Option<Layout> {
    // An alignment of at least 16 leaves room for the header.
    let align = 1usize << (attributes >> ALIGNMENT_SHIFT & 0x1f).max(4);
    Layout::from_size_align(size.checked_add(align)?, align).ok()
}

type AllocRoutine = extern "system" fn(usize, u64) -> *mut c_void;
type FreeRoutine = extern "system" fn(*mut c_void, u64);

/// The allocation and free routines the title's exe exports as
/// `__XMemAllocationHooks__` (the title does): `XMemAlloc` and
/// `XMemFree` call them, for the title's own calls and its middleware's;
/// the `â€¦Default` exports do not.
fn hooks() -> [usize; 2] {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let at = match AT.get() {
        Some(&at) => at,
        // Looked up once the title is mapped, which is before it runs.
        None => match crate::runtime::main_image() {
            Some(base) => *AT.get_or_init(|| {
                use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
                // SAFETY: a mapped image and a NUL-terminated name.
                let at = unsafe {
                    GetProcAddress(base as _, c"__XMemAllocationHooks__".as_ptr().cast())
                }
                .map_or(0, |f| f as usize);
                tracing::info!(found = at != 0, "xmem allocation hooks");
                at
            }),
            None => 0,
        },
    };
    if at == 0 {
        return [0; 2];
    }
    // SAFETY: the export is two routine pointers.
    unsafe { (at as *const [usize; 2]).read() }
}

/// The title's general allocator, for middleware too: its hook if it has
/// one, else [`XMemAllocDefault`].
pub extern "system" fn XMemAlloc(size: usize, attributes: u64) -> *mut c_void {
    let p = xmem_alloc(size, attributes);
    // GameBuild Step 1 (SCARLETT_MEM_STATS=1): XALLOC_ATTRIBUTES MemoryType
    // is bits 29-32, AllocatorId bits 16-23 (GDK xmem.h).
    if !p.is_null() && victory_gpu::scarlett_mem::on() {
        victory_gpu::scarlett_mem::note(
            p as usize,
            size,
            format_args!("XMemAlloc memtype={} allocator={:#x}", attributes >> 29 & 0xf, attributes >> 16 & 0xff),
        );
    }
    p
}

fn xmem_alloc(size: usize, attributes: u64) -> *mut c_void {
    match hooks()[0] {
        0 => XMemAllocDefault(size, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let alloc: AllocRoutine = unsafe { std::mem::transmute(hook) };
            alloc(size, attributes)
        }
    }
}

/// See [`XMemAlloc`].
pub extern "system" fn XMemFree(address: *mut c_void, attributes: u64) {
    match hooks()[1] {
        0 => XMemFreeDefault(address, attributes),
        hook => {
            // SAFETY: the title's own routine of this type.
            let free: FreeRoutine = unsafe { std::mem::transmute(hook) };
            free(address, attributes)
        }
    }
}

/// The system allocator behind [`XMemAlloc`].
pub extern "system" fn XMemAllocDefault(size: usize, attributes: u64) -> *mut c_void {
    if attributes & ALLOC_32BIT != 0 {
        return XMemVirtualAlloc(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | ADDRESS_32BIT,
            PAGE_READWRITE,
        );
    }
    let Some(layout) = layout(size, attributes) else {
        return std::ptr::null_mut();
    };
    // shortcut: the host heap's addresses lie above 2^40, unlike the
    // console's; nothing seen builds ray-tracing structures in this memory
    // (the title uses its GPU heap). Sub-allocate from a
    // reservation below 2^40 if one does.
    // SAFETY: the layout has a non-zero size.
    let block = unsafe { alloc(layout) };
    if block.is_null() {
        tracing::warn!(size, "XMemAllocDefault: the host heap is out of memory");
        return block.cast();
    }
    // SAFETY: the block holds the alignment (at least the header) and then
    // `size` bytes.
    unsafe {
        let user = block.add(layout.align());
        user.sub(HEADER)
            .cast::<[usize; 2]>()
            .write([layout.size(), layout.align()]);
        user.cast()
    }
}

/// Frees what [`XMemAllocDefault`] returned, given the same attributes.
pub extern "system" fn XMemFreeDefault(address: *mut c_void, attributes: u64) {
    if address.is_null() {
        return;
    }
    // SAFETY: the address came from `XMemAlloc` with these attributes: a
    // whole reservation, or a header-prefixed block.
    unsafe {
        if attributes & ALLOC_32BIT != 0 {
            VirtualFree(address, 0, MEM_RELEASE);
            return;
        }
        let user = address.cast::<u8>();
        let [size, align] = user.sub(HEADER).cast::<[usize; 2]>().read();
        dealloc(
            user.sub(align),
            Layout::from_size_align_unchecked(size, align),
        );
    }
}

/// A retail console has no tools memory.
pub extern "system" fn XMemIsToolsMemAvailable() -> BOOL {
    0
}

// Physical pages: on the console, 64 KiB frames a title maps into its own
// reservations, at more than one address if it likes. Here each allocation
// is a pagefile-backed section, its pages are 64 KiB slices of it, and a
// mapping is a view of consecutive slices in place of a host placeholder.

const PAGE: usize = 64 << 10;

struct Section {
    handle: HANDLE,
    pages: usize,
    /// A view of the whole section, kept ([`Section::window`]); 0 if the
    /// host gave none.
    window: std::sync::OnceLock<usize>,
    /// A bit per page: committed, as far as [`Section::window`] asked.
    committed: Box<[std::sync::atomic::AtomicU64]>,
}

impl Section {
    /// Where bytes of `n` pages from page `index` on can be written,
    /// whether or not the pages are mapped anywhere, committed.
    ///
    /// Every DirectStorage write mapped a view of its pages, committed it,
    /// faulted each of its 4 KiB pages in and unmapped it again, all of it
    /// under the process's one address-space lock, with 24 workers, the
    /// title's own mapping calls (about 100,000 views of one page) and our
    /// guards asking for the same lock. One view of the section, kept,
    /// costs that once per page.
    /// `VICTORY_SECTION_WINDOW=0`: a view for each write, as before.
    fn window(&self, index: usize, n: usize) -> Option<usize> {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile};
        static ON: LazyLock<bool> =
            LazyLock::new(|| std::env::var_os("VICTORY_SECTION_WINDOW").is_none_or(|v| v != "0"));
        if !*ON || index + n > self.pages {
            return None;
        }
        let base = *self.window.get_or_init(|| {
            // SAFETY: the whole of a section we own.
            unsafe { MapViewOfFile(self.handle, FILE_MAP_WRITE, 0, 0, self.pages * PAGE) }.Value as usize
        });
        if base == 0 {
            return None;
        }
        let missing = |page: usize| self.committed[page / 64].load(Ordering::Acquire) >> (page % 64) & 1 == 0;
        let mut page = index;
        while page < index + n {
            if !missing(page) {
                page += 1;
                continue;
            }
            let run = (page..index + n).take_while(|&p| missing(p)).count();
            if run == 0 {
                continue; // another worker committed it meanwhile
            }
            if !commit(base + page * PAGE, run * PAGE) {
                return None;
            }
            for p in page..page + run {
                self.committed[p / 64].fetch_or(1 << (p % 64), Ordering::AcqRel);
            }
            page += run;
        }
        Some(base + index * PAGE)
    }
}

impl Section {
    /// Commits the pages from `index` on that a view at `base` shows, unless
    /// all of them are ([`lean`]): committed for one view is for all.
    fn commit_shown(&self, index: usize, base: usize, len: usize) -> bool {
        use std::sync::atomic::Ordering;
        let pages = index..(index + len / PAGE).min(self.pages);
        let bit = |p: usize| (&self.committed[p / 64], 1 << (p % 64));
        let done = || {
            pages.clone().all(|p| {
                let (word, bit) = bit(p);
                word.load(Ordering::Acquire) & bit != 0
            })
        };
        if lean() && done() {
            return true;
        }
        if !counted(Call::Commit, || commit(base, len)) {
            return false;
        }
        for p in pages {
            let (word, bit) = bit(p);
            word.fetch_or(bit, Ordering::AcqRel);
        }
        true
    }
}

// SAFETY: a section handle may be used from any thread.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

impl Drop for Section {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        if let Some(&base) = self.window.get()
            && base != 0
        {
            // SAFETY: our view; whoever writes through it holds the section.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut c_void,
                })
            };
        }
        victory_gpu::title_memory_section_gone(self.handle as usize);
        // SAFETY: our handle; views keep the section alive on their own.
        unsafe { CloseHandle(self.handle) };
    }
}

/// Where a page lives, or what a view starts with: a section and a page
/// index in it.
#[derive(Clone)]
struct Slice {
    section: Arc<Section>,
    index: usize,
}

#[derive(Default)]
struct Physical {
    /// Mapped views by address: their length and what they show.
    views: BTreeMap<usize, (usize, Slice)>,
    /// Placeholders that are some view's own, left by its unmapping: address
    /// and length. The title may have joined one with others since.
    holes: HashMap<usize, usize>,
}

impl Physical {
    /// `[base, base + len)` widened to the whole of each view it touches: a
    /// view cut there is taken away whole and what stays of it mapped again
    /// ([`unmap`]), so a read anywhere in it must wait.
    fn extent(&self, base: usize, len: usize) -> (usize, usize) {
        let end = base.saturating_add(len);
        let (mut lo, mut hi) = (base, end);
        if let Some((at, (size, _))) = self.views.range(..=base).next_back()
            && at + size > base
        {
            lo = lo.min(*at);
            hi = hi.max(at + size);
        }
        if base < end {
            for (at, (size, _)) in self.views.range(base + 1..end) {
                hi = hi.max(at + size);
            }
        }
        (lo, hi - lo)
    }

    /// What a change of mapping of `ranges` holds while it is under way
    /// (`victory_gpu::title_memory_remapping`): with
    /// `VICTORY_REMAP_RANGES=1` only the shards of the views it touches
    /// ([`Physical::extent`]); every shard otherwise, or with none given.
    fn remapping(&self, ranges: &[(usize, usize)]) -> victory_gpu::Remapping {
        let wide: Vec<(usize, usize)> = if victory_gpu::remap_ranges() {
            ranges.iter().filter(|r| r.1 > 0).map(|&(base, len)| self.extent(base, len)).collect()
        } else {
            Vec::new()
        };
        if wide.is_empty() {
            return victory_gpu::title_memory_remapping();
        }
        victory_gpu::title_memory_remapping_ranges(&wide)
    }

    /// What the page at `at` shows.
    fn slice_at(&self, at: usize) -> Option<Slice> {
        self.views
            .range(..=at)
            .next_back()
            .filter(|(base, (size, _))| at < *base + size)
            .map(|(base, (_, s))| Slice {
                index: s.index + (at - base) / PAGE,
                section: s.section.clone(),
            })
    }
}

/// The title's pages by number.
struct Pages {
    next_page: usize,
    pages: HashMap<usize, Slice>,
}

/// Where the title sees its pages: [`Physical::views`] the other way.
/// Locked apart from them, and only for a moment ([`PAGES`]).
#[derive(Default)]
struct Shown {
    /// The addresses that show a page, by the page's section and index.
    /// Views of more than [`SHORT`] pages are in `long`.
    pages: HashMap<(usize, usize), Vec<usize>>,
    /// Address, bytes, section, first page.
    long: Vec<(usize, usize, usize, usize)>,
}

/// Pages of a view noted page by page in [`Shown::pages`].
const SHORT: usize = 64;

/// Taken after [`PHYSICAL`] where both are.
static SHOWN: LazyLock<RwLock<Shown>> = LazyLock::new(Default::default);

fn shown_mut() -> RwLockWriteGuard<'static, Shown> {
    SHOWN.write().unwrap_or_else(|e| e.into_inner())
}

impl Shown {
    fn note(&mut self, base: usize, len: usize, slice: &Slice) {
        let section = Arc::as_ptr(&slice.section) as usize;
        if map_stats::on() {
            let aliased = (0..len / PAGE).filter(|&k| self.shown(section, slice.index + k)).count();
            map_stats::noted(len / PAGE, aliased);
        }
        if len / PAGE > SHORT {
            self.long.push((base, len, section, slice.index));
            return;
        }
        for k in 0..len / PAGE {
            self.pages.entry((section, slice.index + k)).or_default().push(base + k * PAGE);
        }
    }

    fn forget(&mut self, base: usize, len: usize, slice: &Slice) {
        let section = Arc::as_ptr(&slice.section) as usize;
        if len / PAGE > SHORT {
            self.long.retain(|view| view.0 != base);
            if map_stats::on() {
                map_stats::freed((0..len / PAGE).filter(|&k| !self.shown(section, slice.index + k)).count());
            }
            return;
        }
        let mut freed = 0;
        for k in 0..len / PAGE {
            let key = (section, slice.index + k);
            if let Some(at) = self.pages.get_mut(&key) {
                at.retain(|&at| at != base + k * PAGE);
                if at.is_empty() {
                    self.pages.remove(&key);
                    freed += 1;
                }
            }
        }
        if freed > 0 && map_stats::on() {
            map_stats::freed(freed);
        }
    }

    /// [`map_stats`]: whether any address shows page `index` of `section`.
    fn shown(&self, section: usize, index: usize) -> bool {
        self.pages.contains_key(&(section, index))
            || self.long.iter().any(|&(_, len, of, first)| of == section && (first..first + len / PAGE).contains(&index))
    }

    /// Where the title sees the page at `slice`: addresses and bytes.
    fn at(&self, slice: &Slice) -> Vec<(usize, usize)> {
        let section = Arc::as_ptr(&slice.section) as usize;
        let mut out: Vec<(usize, usize)> =
            self.pages.get(&(section, slice.index)).into_iter().flatten().map(|&at| (at, PAGE)).collect();
        for &(base, len, of, index) in &self.long {
            if of == section && (index..index + len / PAGE).contains(&slice.index) {
                out.push((base + (slice.index - index) * PAGE, PAGE));
            }
        }
        out
    }
}

/// See [`pages_written`].
pub(crate) fn stream_notice() -> bool {
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("VICTORY_STREAM_NOTICE").is_none_or(|v| v != "0"));
    *ON
}

/// The views, changed by the title's mapping calls; held for as long as
/// those take (the host maps, commits and unmaps under it).
static PHYSICAL: LazyLock<Mutex<Physical>> = LazyLock::new(Default::default);

fn physical() -> MutexGuard<'static, Physical> {
    PHYSICAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's pages. Apart from the views: DirectStorage looks pages up at
/// every request, from 24 workers, and used to wait there for the title's
/// mapping calls (12,000 waits of 1 to 170 ms in a load of 90 s). Written
/// only where the title allocates or frees pages. Taken after [`PHYSICAL`]
/// where both are.
static PAGES: LazyLock<RwLock<Pages>> = LazyLock::new(|| {
    RwLock::new(Pages {
        // Page numbers are opaque to titles; 0 stays unused.
        next_page: 0x10_0000,
        pages: HashMap::new(),
    })
});

fn page_table() -> RwLockReadGuard<'static, Pages> {
    PAGES.read().unwrap_or_else(|e| e.into_inner())
}

fn page_table_mut() -> RwLockWriteGuard<'static, Pages> {
    PAGES.write().unwrap_or_else(|e| e.into_inner())
}

/// `count` is in and out (pages wanted, pages given); all or nothing here.
pub extern "system" fn XMemAllocatePhysicalPages(
    flags: u64,
    count: *mut usize,
    pages: *mut usize,
) -> BOOL {
    if count.is_null() || pages.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let n = unsafe { *count };
    let Some(size) = n.checked_mul(PAGE).filter(|&s| s > 0) else {
        return 0;
    };
    // A pagefile-backed section of `size` bytes, its pages committed when
    // first mapped or written (`commit`): the title asks for 6.1
    // GiB at once, which a busy host often cannot commit (error 1450).
    // SAFETY: plain section creation.
    let handle = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            // Under Wine a committed section is a sparse file, free until
            // touched, and committing a reserved one page by page costs a
            // wineserver request each that scans every range committed so
            // far: commit it whole there.
            PAGE_READWRITE | if on_wine() { SEC_COMMIT } else { SEC_RESERVE },
            (size as u64 >> 32) as u32,
            size as u32,
            std::ptr::null(),
        )
    };
    if handle.is_null() {
        let error = std::io::Error::last_os_error();
        tracing::warn!(n, %error, "XMemAllocatePhysicalPages failed");
        // SAFETY: checked non-null.
        unsafe { count.write(0) };
        return 0;
    }
    tracing::debug!(
        n,
        flags = format_args!("{flags:#x}"),
        "XMemAllocatePhysicalPages"
    );
    // For the GPU side's in-place census: only a committed section can be
    // opened as a host heap.
    victory_gpu::title_memory_section(handle as usize, size as u64, on_wine());
    let section = Arc::new(Section {
        handle,
        pages: n,
        window: std::sync::OnceLock::new(),
        committed: (0..n.div_ceil(64)).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
    });
    let mut table = page_table_mut();
    let first = table.next_page;
    table.next_page += n * FRAMES;
    for index in 0..n {
        let slice = Slice {
            section: section.clone(),
            index,
        };
        table.pages.insert(first + index * FRAMES, slice);
    }
    // Title memory is touched without our locks: a fault there may wait for
    // a mapping call, which takes them.
    drop(table);
    for index in 0..n {
        // SAFETY: the title passes room for `n` page numbers.
        unsafe { pages.add(index).write(first + index * FRAMES) };
    }
    1
}

/// Page numbers count 4 KiB frames, so a 64 KiB page's is a multiple of
/// 16: the title keeps them as 21-bit `number >> 4` and rebuilds
/// them with `<< 4` (128 GiB of pages at most).
const FRAMES: usize = PAGE >> 12;

/// Pages still mapped stay readable through their views until unmapped.
pub extern "system" fn XMemFreePhysicalPages(n: usize, pages: *const usize) -> BOOL {
    if pages.is_null() {
        return 0;
    }
    // SAFETY: the title passes `n` page numbers.
    let numbers = unsafe { std::slice::from_raw_parts(pages, n) }.to_vec();
    let mut table = page_table_mut();
    // Dropped without the lock: the last page of a section unmaps its window.
    let gone: Vec<Slice> = numbers.iter().filter_map(|number| table.pages.remove(number)).collect();
    drop(table);
    drop(gone);
    1
}

/// A view of our own on consecutive slices of one section, committed and
/// writable, unmapped when dropped.
struct View {
    at: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl View {
    /// Maps `n` slices from `slice` on.
    fn map(slice: &Slice, n: usize) -> Option<View> {
        use windows_sys::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile};
        let (offset, len) = ((slice.index * PAGE) as u64, n * PAGE);
        // SAFETY: slices of a section we own; the view is ours until dropped.
        let at = unsafe {
            MapViewOfFile(
                slice.section.handle,
                FILE_MAP_WRITE,
                (offset >> 32) as u32,
                offset as u32,
                len,
            )
        };
        if at.Value.is_null() {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not mapped for a write");
            return None;
        }
        let view = View { at, len };
        if !commit(at.Value as usize, len) {
            tracing::warn!(error = %std::io::Error::last_os_error(), n, "physical pages not committed for a write");
            return None;
        }
        Some(view)
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the view holds `len` committed read-write bytes, ours
        // alone while `self` lives (other views of the slices only alias
        // them, as the console's do).
        unsafe { std::slice::from_raw_parts_mut(self.at.Value.cast(), self.len) }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::UnmapViewOfFile;
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(self.at) };
    }
}

/// The pages behind bytes `[offset, offset + len)` of `pages` (64 KiB
/// each), as runs of consecutive slices of one section: each run's first
/// slice and its length in pages. One look at the page table. `None`
/// if a page is unknown or `pages` ends early.
fn runs(pages: &[usize], offset: usize, len: usize) -> Option<Vec<(Slice, usize)>> {
    let end = offset.checked_add(len)?;
    let pages = pages.get(offset / PAGE..end.div_ceil(PAGE))?;
    let table = page_table();
    let mut runs: Vec<(Slice, usize)> = Vec::new();
    for page in pages {
        let Some(slice) = table.pages.get(page) else {
            tracing::warn!(page, offset, len, "a physical page the title does not own (any more)");
            return None;
        };
        match runs.last_mut() {
            Some((first, n))
                if Arc::ptr_eq(&first.section, &slice.section)
                    && slice.index == first.index + *n =>
            {
                *n += 1;
            }
            _ => runs.push((slice.clone(), 1)),
        }
    }
    Some(runs)
}

/// Whether the title owns every page under bytes `[offset, offset + len)`.
pub(crate) fn pages_known(pages: &[usize], offset: usize, len: usize) -> bool {
    let table = page_table();
    pages
        .get(offset / PAGE..(offset + len).div_ceil(PAGE))
        .is_some_and(|pages| pages.iter().all(|page| table.pages.contains_key(page)))
}

/// Where the title sees the pages under bytes `[offset, offset + len)` now,
/// in order (for the streaming trace: whether that changed while a request
/// wrote them).
pub(crate) fn pages_shown(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let numbers = pages.get(offset / PAGE..(offset + len).div_ceil(PAGE)).unwrap_or_default();
    let slices: Vec<Slice> = {
        let table = page_table();
        numbers.iter().filter_map(|n| table.pages.get(n)).cloned().collect()
    };
    let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
    let mut at: Vec<(usize, usize)> = slices.iter().flat_map(|slice| shown.at(slice)).collect();
    at.sort_unstable();
    at
}

/// Copies `data` into physical pages, from `offset` bytes into the first,
/// whether or not they are mapped anywhere (DirectStorage destinations).
/// One view per run of consecutive pages, not one per page: each view
/// costs a map, a commit and an unmap (which flushes every core's TLB).
/// False if a page is unknown or the host fails.
pub(crate) fn write_physical(pages: &[usize], offset: usize, data: &[u8]) -> bool {
    let Some(runs) = runs(pages, offset, data.len()) else {
        return false;
    };
    let (mut within, mut done) = (offset % PAGE, 0);
    for (slice, n) in &runs {
        let k = (n * PAGE - within).min(data.len() - done);
        if let Some(at) = slice.section.window(slice.index, *n) {
            // SAFETY: committed bytes of the section's view, which `runs`
            // holds; the title's other uses of them race as on the console.
            unsafe { std::ptr::copy_nonoverlapping(data[done..].as_ptr(), (at + within) as *mut u8, k) };
        } else {
            let Some(mut view) = View::map(slice, *n) else {
                return false;
            };
            view.bytes()[within..within + k].copy_from_slice(&data[done..done + k]);
        }
        (within, done) = (0, done + k);
    }
    true
}

/// Bytes `[offset, offset + len)` of physical pages, writable in place
/// until dropped: DirectStorage decodes into it instead of a buffer it
/// would then copy.
pub(crate) struct PageWindow {
    view: Window,
    within: usize,
    len: usize,
}

enum Window {
    /// In the section's own view, which the section holds.
    Kept(usize, #[expect(dead_code, reason = "held for the view")] Arc<Section>),
    Own(View),
}

impl PageWindow {
    pub(crate) fn bytes(&mut self) -> &mut [u8] {
        let (within, len) = (self.within, self.len);
        match &mut self.view {
            // SAFETY: committed bytes of the section's view, ours alone as
            // far as the runtime goes (other views alias them, as the
            // console's do).
            Window::Kept(at, _) => unsafe { std::slice::from_raw_parts_mut((*at + within) as *mut u8, len) },
            Window::Own(view) => &mut view.bytes()[within..within + len],
        }
    }
}

/// A window on bytes `[offset, offset + len)` of `pages` when they are
/// consecutive pages of one allocation (how titles usually hand them out);
/// `None` otherwise (pages of several allocations, out of order, or
/// unknown, or a host failure), which `write_physical` then handles or
/// reports.
pub(crate) fn page_window(pages: &[usize], offset: usize, len: usize) -> Option<PageWindow> {
    let runs = runs(pages, offset, len)?;
    let [(slice, n)] = runs.as_slice() else {
        return None;
    };
    let view = match slice.section.window(slice.index, *n) {
        Some(at) => Window::Kept(at, slice.section.clone()),
        None => Window::Own(View::map(slice, *n)?),
    };
    Some(PageWindow {
        view,
        within: offset % PAGE,
        len,
    })
}

/// The title addresses that show bytes `[offset, offset + len)` of `pages`
/// now, byte for byte, as runs (address, bytes) in address order: a write
/// to the pages through a view of our own ([`page_window`],
/// [`write_physical`]) lands there too, and nothing that watches those
/// addresses sees it. Empty if no view shows them. Byte for byte, not by
/// whole pages: the title packs several small textures into one page and
/// fills each with a request of its own.
pub(crate) fn shown_at(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize)> {
    let Some(end) = offset.checked_add(len) else {
        return Vec::new();
    };
    let first = offset / PAGE;
    let Some(touched) = pages.get(first..end.div_ceil(PAGE)) else {
        return Vec::new();
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        touched.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    let mut pieces: Vec<(usize, usize)> = Vec::new();
    {
        let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
        for (i, slice) in slices.iter().enumerate() {
            let Some(slice) = slice else { continue };
            // The bytes of this page that the write covers.
            let lo = if i == 0 { offset % PAGE } else { 0 };
            let hi = (end - (first + i) * PAGE).min(PAGE);
            pieces.extend(shown.at(slice).into_iter().map(|(at, _)| (at + lo, hi - lo)));
        }
    }
    pieces.sort_unstable();
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (at, bytes) in pieces {
        match runs.last_mut() {
            Some((start, n)) if *start + *n == at => *n += bytes,
            _ => runs.push((at, bytes)),
        }
    }
    runs
}

/// GameBuild overlay: like [`shown_at`], but one piece per title view of
/// each page, with the piece's byte offset in `[offset, offset + len)`, so
/// bytes of the request can be found at their title addresses.
pub(crate) fn shown_pieces(pages: &[usize], offset: usize, len: usize) -> Vec<(usize, usize, usize)> {
    let Some(end) = offset.checked_add(len) else {
        return Vec::new();
    };
    let first = offset / PAGE;
    let Some(touched) = pages.get(first..end.div_ceil(PAGE)) else {
        return Vec::new();
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        touched.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for (i, slice) in slices.iter().enumerate() {
        let Some(slice) = slice else { continue };
        let lo = if i == 0 { offset % PAGE } else { 0 };
        let hi = (end - (first + i) * PAGE).min(PAGE);
        let at = (first + i) * PAGE + lo - offset;
        out.extend(shown.at(slice).into_iter().map(|(va, _)| (at, va + lo, hi - lo)));
    }
    out
}

/// DirectStorage has put bytes `[offset, offset + len)` of `pages` into
/// memory, through a view of our own: the GPU side is told where the title
/// sees them, so that what it copied there before they arrived (a texture
/// uploaded when its view was written holds whatever the pages held then)
/// is copied again. Call when the bytes are there.
/// `VICTORY_STREAM_NOTICE=0`: not told; what is then done is
/// `VICTORY_PAGE_WRITES`' to say (`victory_gpu::title_memory_written`).
pub(crate) fn pages_written(pages: &[usize], offset: usize, len: usize) {
    if len == 0 {
        return;
    }
    for (at, bytes) in shown_at(pages, offset, len) {
        if stream_notice() {
            victory_gpu::kernel_will_write(at, bytes);
        } else {
            victory_gpu::title_memory_written(at, bytes, true);
        }
    }
}

/// What the title's mapping calls cost since the last asking, for the
/// streaming log, counted only while that log is on: calls, pages,
/// milliseconds in all, the longest one's and waiting for the lock; the same
/// of the GPU's page-mapping copies ([`map_alias`]; calls and milliseconds);
/// and by system call (unmap, split, map, commit) how many and their
/// milliseconds.
static MAPPING: [std::sync::atomic::AtomicU64; 15] = [const { std::sync::atomic::AtomicU64::new(0) }; 15];

pub(crate) fn map_costs() -> Option<String> {
    let n: [u64; 15] = std::array::from_fn(|i| MAPPING[i].swap(0, Ordering::Relaxed));
    let time = |i: usize| matches!(i, 2 | 3 | 4 | 6 | 8 | 10 | 12 | 14);
    (n[0] + n[5] > 0).then(|| {
        let all: Vec<String> = n
            .iter()
            .enumerate()
            .map(|(i, &n)| if time(i) { n / 1_000_000 } else { n })
            .map(|n| n.to_string())
            .collect();
        all.join("\t")
    })
}

/// The system calls that change a mapping, as [`MAPPING`] counts them.
#[derive(Clone, Copy)]
enum Call {
    Unmap = 7,
    Split = 9,
    Map = 11,
    Commit = 13,
}

/// Runs `f`, a system call, and counts it while the streaming log or
/// [`map_stats`] is on.
fn counted<T>(call: Call, f: impl FnOnce() -> T) -> T {
    let log = super::dstorage::stream_log::on();
    let stats = map_stats::on();
    if !log && !stats {
        return f();
    }
    let started = std::time::Instant::now();
    let done = f();
    let ns = started.elapsed().as_nanos() as u64;
    if log {
        MAPPING[call as usize].fetch_add(1, Ordering::Relaxed);
        MAPPING[call as usize + 1].fetch_add(ns, Ordering::Relaxed);
    }
    if stats {
        map_stats::syscall((call as usize - 7) / 2, ns);
    }
    done
}

/// Phase 0 of the memory-layer redesign (`VICTORY_MAP_STATS=1`; off unless
/// set): measurement only, nothing changes. Asks whether single-mapped pages
/// could be private memory (copied on remap) and whether one-page calls could
/// be joined into one view. Once a second a line in the log, by caller (the
/// title's XMemMapPhysicalPages, its Scatter, the GPU's page-mapping copies):
/// calls, pages, wall time; one-page calls that continue the previous call's
/// address, and its page too (one view could hold both), and within a
/// millisecond; pages that another address already shows when mapped
/// (aliases); the system calls with their time; and a census of what is shown
/// now (pages shown at one address alone: the extra private commit).
mod map_stats {
    use std::cell::Cell;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    use super::PAGE;

    pub(super) fn on() -> bool {
        static ON: LazyLock<bool> =
            LazyLock::new(|| std::env::var("VICTORY_MAP_STATS").is_ok_and(|v| v.trim() == "1"));
        *ON
    }

    /// Who made a mapping call.
    #[derive(Clone, Copy)]
    pub(super) enum From {
        Title = 0,
        Scatter = 1,
        Gpu = 2,
    }
    const FROMS: usize = 3;
    const NAMES: [&str; FROMS] = ["title", "scatter", "gpu"];

    /// A page's identity: section and index (the GPU's copies: 0 and the
    /// source address's page number); `None`: unmapped.
    pub(super) type Key = Option<(usize, usize)>;

    // By caller.
    const CALLS: usize = 0;
    const MAPPED: usize = 1;
    const UNMAPPED: usize = 2;
    const NS: usize = 3;
    const LONGEST: usize = 4;
    /// One-page mapping calls; of them continuing the previous call's
    /// address; address and page; and that within a millisecond.
    const ONE: usize = 5;
    const ONE_ADDR: usize = 6;
    const ONE_BOTH: usize = 7;
    const ONE_FAST: usize = 8;
    /// Pages continuing the page before them in the same call (both).
    const INNER: usize = 9;
    /// Calls whose first page continues the previous call's last (both).
    const CROSS: usize = 10;
    /// Pages mapped where another address shows the page already.
    const ALIASED: usize = 11;
    const PER: usize = 12;
    static BY: [[AtomicU64; PER]; FROMS] = [const { [const { AtomicU64::new(0) }; PER] }; FROMS];

    /// Pages noted as shown, of them aliases, by no caller of ours (splits
    /// mapped again count under their caller); deferred (GameBuild); pages
    /// whose last address went (a private page's bytes would be copied back).
    static NOTED: AtomicU64 = AtomicU64::new(0);
    static ALIASED_ANY: AtomicU64 = AtomicU64::new(0);
    static DEFERRED: AtomicU64 = AtomicU64::new(0);
    static FREED: AtomicU64 = AtomicU64::new(0);

    /// By system call (unmap, split, map, commit): count, ns, longest ns.
    static SYS: [[AtomicU64; 3]; 4] = [const { [const { AtomicU64::new(0) }; 3] }; 4];
    /// Unmaps and maps by time: <10 us, <50, <200, <1 ms, <5, more.
    static HIST: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    /// Runs of joinable one-page calls, by length: 1, 2-3, 4-15, 16-63, 64+.
    static RUNS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

    #[derive(Clone, Copy)]
    struct Last {
        /// Address after the last page.
        end: usize,
        key: Key,
        when: Instant,
        /// Joinable one-page calls in a row, this one included (0: the last
        /// call was not a one-page mapping).
        run: u64,
    }

    thread_local! {
        static DEPTH: Cell<bool> = const { Cell::new(false) };
        static CUR: Cell<Option<usize>> = const { Cell::new(None) };
        static LAST: Cell<[Option<Last>; FROMS]> = const { Cell::new([None; FROMS]) };
    }

    pub(super) fn syscall(i: usize, ns: u64) {
        SYS[i][0].fetch_add(1, Relaxed);
        SYS[i][1].fetch_add(ns, Relaxed);
        SYS[i][2].fetch_max(ns, Relaxed);
        if i == 0 || i == 2 {
            let b = match ns {
                ..10_000 => 0,
                ..50_000 => 1,
                ..200_000 => 2,
                ..1_000_000 => 3,
                ..5_000_000 => 4,
                _ => 5,
            };
            HIST[b].fetch_add(1, Relaxed);
        }
    }

    /// `n` pages noted as shown, `aliased` of them shown elsewhere already.
    pub(super) fn noted(n: usize, aliased: usize) {
        NOTED.fetch_add(n as u64, Relaxed);
        match CUR.get() {
            Some(from) => BY[from][ALIASED].fetch_add(aliased as u64, Relaxed),
            None => ALIASED_ANY.fetch_add(aliased as u64, Relaxed),
        };
    }

    pub(super) fn deferred(n: usize) {
        DEFERRED.fetch_add(n as u64, Relaxed);
    }

    pub(super) fn freed(n: usize) {
        FREED.fetch_add(n as u64, Relaxed);
    }

    fn joins(a: (usize, Key), b: (usize, Key)) -> bool {
        b.0 == a.0 + PAGE && matches!((a.1, b.1), (Some(x), Some(y)) if x.0 == y.0 && y.1 == x.1 + 1)
    }

    fn end_run(run: u64) {
        let b = match run {
            0 => return,
            1 => 0,
            2..4 => 1,
            4..16 => 2,
            16..64 => 3,
            _ => 4,
        };
        RUNS[b].fetch_add(1, Relaxed);
    }

    /// A caller's mapping call, counted when dropped.
    pub(super) struct Track {
        from: From,
        pages: Vec<(usize, Key)>,
        started: Instant,
    }

    /// `None` unless on, or inside another tracked call on this thread.
    pub(super) fn track(from: From, pages: impl FnOnce() -> Vec<(usize, Key)>) -> Option<Track> {
        if !on() || DEPTH.get() {
            return None;
        }
        DEPTH.set(true);
        CUR.set(Some(from as usize));
        Some(Track { from, pages: pages(), started: Instant::now() })
    }

    impl Drop for Track {
        fn drop(&mut self) {
            let now = Instant::now();
            let ns = (now - self.started).as_nanos() as u64;
            DEPTH.set(false);
            CUR.set(None);
            let f = self.from as usize;
            let by = &BY[f];
            let mapped = self.pages.iter().filter(|p| p.1.is_some()).count() as u64;
            by[CALLS].fetch_add(1, Relaxed);
            by[MAPPED].fetch_add(mapped, Relaxed);
            by[UNMAPPED].fetch_add(self.pages.len() as u64 - mapped, Relaxed);
            by[NS].fetch_add(ns, Relaxed);
            by[LONGEST].fetch_max(ns, Relaxed);
            let inner = self.pages.windows(2).filter(|w| joins(w[0], w[1])).count() as u64;
            by[INNER].fetch_add(inner, Relaxed);
            let mut lasts = LAST.get();
            let last = lasts[f];
            let first = self.pages.first().copied();
            if let (Some(l), Some(p)) = (last, first) {
                if joins((l.end - PAGE, l.key), p) {
                    by[CROSS].fetch_add(1, Relaxed);
                }
            }
            let one = self.pages.len() == 1 && mapped == 1;
            let mut run = 0;
            if one {
                let p = self.pages[0];
                by[ONE].fetch_add(1, Relaxed);
                run = 1;
                if let Some(l) = last {
                    if l.end == p.0 {
                        by[ONE_ADDR].fetch_add(1, Relaxed);
                        if joins((l.end - PAGE, l.key), p) {
                            by[ONE_BOTH].fetch_add(1, Relaxed);
                            if (now - l.when).as_micros() < 1000 {
                                by[ONE_FAST].fetch_add(1, Relaxed);
                            }
                            if l.run > 0 {
                                run = l.run + 1;
                            }
                        }
                    }
                }
            }
            if let Some(l) = last {
                if run != l.run + 1 || l.run == 0 {
                    end_run(l.run);
                }
            }
            lasts[f] = self.pages.last().map(|&(at, key)| Last { end: at + PAGE, key, when: now, run });
            LAST.set(lasts);
            report();
        }
    }

    fn take(a: &AtomicU64) -> u64 {
        a.swap(0, Relaxed)
    }

    /// The caller of the tracked call under way on this thread.
    pub(super) fn cur() -> Option<usize> {
        CUR.get()
    }

    /// `VICTORY_MAP_TOUCH=1` (with `VICTORY_MAP_STATS=1`; measurement only):
    /// every 64 KiB page the title's Scatter or the GPU's page-mapping copies
    /// map for real gets PAGE_GUARD on all its 4 KiB pages. The first access
    /// is counted (the title's code or ours, by the faulting instruction;
    /// read or write), and the access runs on: the guard clears itself.
    /// Pages unmapped untouched are counted too, with whether their guard was
    /// still there (a guard's protection change takes it away). Answers how
    /// often the CPU touches the alias pages left after texture skip, which
    /// a lazy deferral of all of them would map at the first touch.
    ///
    /// shortcut: a guard is set over the protection the page has when armed;
    /// should a write guard take it between the look and the change, its
    /// read-only would be lost for that page. Measurement runs only.
    pub(super) mod touch {
        use std::collections::{HashMap, HashSet};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        use std::sync::{LazyLock, Mutex};

        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, VirtualProtect, VirtualQuery,
        };

        use super::super::PAGE;

        pub(in super::super) fn on() -> bool {
            mode() != 0
        }

        /// 1: guard pages, the first access counted by whose code made it;
        /// 2: working set, nothing faults: each page is taken out of this
        /// process's working set when mapped, and at its unmapping whether a
        /// 4 KiB page of it came back (an access by anyone, the title or
        /// us) says it was touched. The guards made the title end itself at
        /// loading (a guard fault taken by a handler of its own, or a system
        /// call failing on a guarded buffer); the working set is the measure.
        fn mode() -> u8 {
            static MODE: LazyLock<u8> = LazyLock::new(|| {
                if !super::on() {
                    return 0;
                }
                std::env::var("VICTORY_MAP_TOUCH").ok().and_then(|v| v.trim().parse().ok()).filter(|&m| m <= 2).unwrap_or(0)
            });
            *MODE
        }

        /// Armed pages and their caller; pages touched since mapped (their
        /// other 4 KiB pages may still fault once each).
        static ARMED: LazyLock<Mutex<(HashMap<usize, u8>, HashSet<usize>)>> = LazyLock::new(Default::default);

        fn armed() -> std::sync::MutexGuard<'static, (HashMap<usize, u8>, HashSet<usize>)> {
            ARMED.lock().unwrap_or_else(|e| e.into_inner())
        }

        // By caller (scatter, GPU): armed; touched by the title reading,
        // writing; by our code; unmapped untouched with the guard there,
        // without it.
        pub(super) const ARMS: usize = 0;
        pub(super) const TITLE_READ: usize = 1;
        pub(super) const TITLE_WRITE: usize = 2;
        pub(super) const OURS: usize = 3;
        pub(super) const INTACT: usize = 4;
        pub(super) const LOST: usize = 5;
        /// Mode 2: unmapped with a 4 KiB page back in the working set.
        pub(super) const BACK: usize = 6;
        pub(super) const PER: usize = 7;
        pub(super) static BY: [[AtomicU64; PER]; 2] = [const { [const { AtomicU64::new(0) }; PER] }; 2];
        /// Faults on other 4 KiB pages of a touched page.
        pub(super) static AGAIN: AtomicU64 = AtomicU64::new(0);

        /// Faulting instructions, title's and ours: (pc, count), first come.
        const SLOTS: usize = 48;
        static SITES: [[(AtomicU64, AtomicU64); SLOTS]; 2] =
            [const { [const { (AtomicU64::new(0), AtomicU64::new(0)) }; SLOTS] }; 2];

        fn site(title: bool, pc: usize) {
            for (at, n) in &SITES[usize::from(!title)] {
                let was = at.load(Relaxed);
                if was == pc as u64 || (was == 0 && at.compare_exchange(0, pc as u64, Relaxed, Relaxed).is_ok()) {
                    n.fetch_add(1, Relaxed);
                    return;
                }
                if at.load(Relaxed) == pc as u64 {
                    n.fetch_add(1, Relaxed);
                    return;
                }
            }
        }

        /// The busiest sites since the last asking, as image+offset.
        pub(super) fn sites(title: bool) -> String {
            use windows_sys::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
            let mut all: Vec<(u64, u64)> = SITES[usize::from(!title)]
                .iter()
                .map(|(at, n)| (at.load(Relaxed), n.swap(0, Relaxed)))
                .filter(|s| s.0 != 0 && s.1 != 0)
                .collect();
            all.sort_by(|a, b| b.1.cmp(&a.1));
            all.iter()
                .take(6)
                .map(|&(pc, n)| {
                    let mut base = 0u64;
                    // SAFETY: a lookup in loaded images' unwind tables.
                    unsafe { RtlLookupFunctionEntry(pc, &mut base, std::ptr::null_mut()) };
                    let mut name = [0u16; 260];
                    // SAFETY: the module at `base`, if any; a buffer of its size.
                    let len = if base == 0 {
                        0
                    } else {
                        unsafe {
                            windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
                                base as _,
                                name.as_mut_ptr(),
                                name.len() as u32,
                            )
                        }
                    } as usize;
                    let name = String::from_utf16_lossy(&name[..len]);
                    let name = name.rsplit('\\').next().unwrap_or("?").to_string();
                    format!("{name}+{:#x}:{n}", pc - base)
                })
                .collect::<Vec<_>>()
                .join(",")
        }

        pub(in super::super) fn armed_now() -> usize {
            armed().0.len()
        }

        /// Guards the page at `at` (mapped by `from`: 1 scatter, 2 GPU).
        pub(in super::super) fn arm(at: usize, from: usize) {
            let Some(i) = from.checked_sub(1).filter(|&i| i < 2) else {
                return;
            };
            if mode() == 2 {
                armed().0.insert(at, i as u8);
                // Not locked: this takes its pages out of the working set.
                // SAFETY: a view just mapped.
                unsafe { windows_sys::Win32::System::Memory::VirtualUnlock(at as *const _, PAGE) };
                BY[i][ARMS].fetch_add(1, Relaxed);
                return;
            }
            static HANDLER: std::sync::Once = std::sync::Once::new();
            HANDLER.call_once(|| {
                // SAFETY: first in line; looks only at faults on pages armed
                // here and lets every other go on to the next handler.
                unsafe { windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(1, Some(on_fault)) };
            });
            {
                let mut a = armed();
                a.1.remove(&at);
                a.0.insert(at, i as u8);
            }
            // Each run of one protection in the page, with the guard added.
            let mut pos = at;
            let mut ok = true;
            while pos < at + PAGE {
                // SAFETY: plain data filled in by the query.
                let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: a query and a protection change of a view just mapped.
                let len = unsafe {
                    if VirtualQuery(pos as *const _, &mut info, size_of_val(&info)) == 0 || info.State != MEM_COMMIT {
                        ok = false;
                        break;
                    }
                    let len = (info.BaseAddress as usize + info.RegionSize).min(at + PAGE) - pos;
                    let mut old = 0;
                    if info.Protect & PAGE_GUARD == 0 && VirtualProtect(pos as *const _, len, info.Protect | PAGE_GUARD, &mut old) == 0 {
                        ok = false;
                        break;
                    }
                    len
                };
                pos += len;
            }
            if ok {
                BY[i][ARMS].fetch_add(1, Relaxed);
            } else {
                armed().0.remove(&at);
            }
        }

        /// The view at `[at, at + len)` is about to be unmapped.
        pub(in super::super) fn unmapping(at: usize, len: usize) {
            for page in (at..at + len).step_by(PAGE) {
                // Kept among the touched: until the unmapping is done (in a
                // batch, later) and after, should a protection change have
                // put the guard back, a guard fault there is ours to let go.
                let was = {
                    let mut a = armed();
                    a.1.insert(page);
                    a.0.remove(&page)
                };
                let Some(i) = was else {
                    continue;
                };
                if mode() == 2 {
                    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
                    // SAFETY: plain data, filled in by the query.
                    let mut q: [PSAPI_WORKING_SET_EX_INFORMATION; PAGE / 4096] = unsafe { std::mem::zeroed() };
                    for (k, e) in q.iter_mut().enumerate() {
                        e.VirtualAddress = (page + k * 4096) as *mut _;
                    }
                    // SAFETY: the buffer and its size; addresses of a mapped view.
                    let ok = unsafe {
                        K32QueryWorkingSetEx(
                            windows_sys::Win32::System::Threading::GetCurrentProcess(),
                            q.as_mut_ptr().cast(),
                            size_of_val(&q) as u32,
                        )
                    } != 0;
                    // SAFETY: the union's flags word; bit 0 is Valid.
                    let back = ok && q.iter().any(|e| unsafe { e.VirtualAttributes.Flags } & 1 != 0);
                    BY[i as usize][if back { BACK } else { INTACT }].fetch_add(1, Relaxed);
                    continue;
                }
                // SAFETY: plain data filled in by the query of a mapped view.
                let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
                let guarded = unsafe { VirtualQuery(page as *const _, &mut info, size_of_val(&info)) } != 0
                    && info.Protect & PAGE_GUARD != 0;
                BY[i as usize][if guarded { INTACT } else { LOST }].fetch_add(1, Relaxed);
            }
        }

        unsafe extern "system" fn on_fault(info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
            const GUARD: i32 = 0x8000_0001_u32 as i32;
            const ACCESS: i32 = 0xC000_0005_u32 as i32;
            const CONTINUE_EXECUTION: i32 = -1;
            const CONTINUE_SEARCH: i32 = 0;
            // SAFETY: the system passes a valid record.
            let r = unsafe { &*(*info).ExceptionRecord };
            if (r.ExceptionCode != GUARD && r.ExceptionCode != ACCESS) || r.NumberParameters < 2 {
                return CONTINUE_SEARCH;
            }
            let page = r.ExceptionInformation[1] & !(PAGE - 1);
            // (Held only for a moment, never over anything that touches
            // title memory.)
            let was = {
                let mut a = armed();
                match a.0.remove(&page) {
                    Some(i) => {
                        a.1.insert(page);
                        Some(i)
                    }
                    None if r.ExceptionCode == GUARD && a.1.contains(&page) => {
                        drop(a);
                        AGAIN.fetch_add(1, Relaxed);
                        return CONTINUE_EXECUTION;
                    }
                    None => None,
                }
            };
            let Some(i) = was else {
                if r.ExceptionCode == GUARD {
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Relaxed) < 8 {
                        tracing::warn!(
                            at = format_args!("{:#x}", r.ExceptionInformation[1]),
                            pc = format_args!("{:#x}", r.ExceptionAddress as usize),
                            write = r.ExceptionInformation[0],
                            "map touch probe: a guard fault on a page not armed here"
                        );
                    }
                }
                return CONTINUE_SEARCH;
            };
            let pc = r.ExceptionAddress as usize;
            let title = victory_gpu::scarlett_mem::in_title_pc(pc);
            let write = r.ExceptionInformation[0] == 1;
            let what = match (title, write) {
                (true, false) => TITLE_READ,
                (true, true) => TITLE_WRITE,
                (false, _) => OURS,
            };
            BY[i as usize][what].fetch_add(1, Relaxed);
            // Ours: mostly a leaf copy routine; the address it returns to
            // (the top of its stack) says whose copy it is.
            // SAFETY: the faulting thread's context and the top of its stack.
            let site_pc = if title { pc } else { unsafe { *((*(*info).ContextRecord).Rsp as *const usize) } };
            site(title, site_pc);
            // A guard: cleared by the fault, the access runs again. A write
            // to a page a write guard made read-only: that guard's to take.
            if r.ExceptionCode == GUARD { CONTINUE_EXECUTION } else { CONTINUE_SEARCH }
        }
    }

    /// The line, at most once a second.
    fn report() {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        static NEXT: AtomicU64 = AtomicU64::new(1000);
        let ms = START.elapsed().as_millis() as u64;
        let next = NEXT.load(Relaxed);
        if ms < next || NEXT.compare_exchange(next, ms + 1000, Relaxed, Relaxed).is_err() {
            return;
        }
        use std::fmt::Write;
        let mut s = format!("t={:.1}", ms as f64 / 1e3);
        for (f, by) in BY.iter().enumerate() {
            let n: [u64; PER] = std::array::from_fn(|i| take(&by[i]));
            let _ = write!(
                s,
                " | {} calls={} mapped={} unmapped={} ms={:.1} longest_ms={:.2} one={} one_addr={} one_both={} one_fast={} inner={} cross={} aliased={}",
                NAMES[f],
                n[CALLS],
                n[MAPPED],
                n[UNMAPPED],
                n[NS] as f64 / 1e6,
                n[LONGEST] as f64 / 1e6,
                n[ONE],
                n[ONE_ADDR],
                n[ONE_BOTH],
                n[ONE_FAST],
                n[INNER],
                n[CROSS],
                n[ALIASED]
            );
        }
        let _ = write!(
            s,
            " | noted={} aliased_other={} deferred={} freed={}",
            take(&NOTED),
            take(&ALIASED_ANY),
            take(&DEFERRED),
            take(&FREED)
        );
        for (i, name) in ["unmap", "split", "map", "commit"].iter().enumerate() {
            let (n, ns, most) = (take(&SYS[i][0]), take(&SYS[i][1]), take(&SYS[i][2]));
            let _ = write!(s, " | {name} n={n} ms={:.1} longest_us={}", ns as f64 / 1e6, most / 1000);
        }
        let h: Vec<String> = HIST.iter().map(|a| take(a).to_string()).collect();
        let r: Vec<String> = RUNS.iter().map(|a| take(a).to_string()).collect();
        let _ = write!(s, " | hist={} | runs={}", h.join("/"), r.join("/"));
        let c = super::census();
        let _ = write!(
            s,
            " | shown pages={} multi={} addresses={} long_pages={} deferred_now={} single_mb={}",
            c.0,
            c.1,
            c.2,
            c.3,
            c.4,
            (c.0 - c.1 + c.3) * PAGE / (1 << 20)
        );
        let (private, total, limit) = super::commit_now();
        let _ = write!(s, " | private_mb={private} commit_mb={total}/{limit}");
        if touch::on() {
            for (i, name) in ["scatter", "gpu"].iter().enumerate() {
                let n: [u64; touch::PER] = std::array::from_fn(|k| take(&touch::BY[i][k]));
                let _ = write!(
                    s,
                    " | touch_{name} armed={} title_read={} title_write={} ours={} untouched_intact={} untouched_lost={} ws_touched={}",
                    n[touch::ARMS],
                    n[touch::TITLE_READ],
                    n[touch::TITLE_WRITE],
                    n[touch::OURS],
                    n[touch::INTACT],
                    n[touch::LOST],
                    n[touch::BACK]
                );
            }
            let _ = write!(
                s,
                " | touch again={} armed_now={} title_sites={} our_sites={}",
                take(&touch::AGAIN),
                touch::armed_now(),
                touch::sites(true),
                touch::sites(false)
            );
        }
        tracing::info!("map stats: {s}");
    }
}

/// [`map_stats`]: pages shown, of them at more than one address, the
/// addresses, pages of long views, pages deferred now.
fn census() -> (usize, usize, usize, usize, usize) {
    let (distinct, multi, addresses, long) = {
        let shown = SHOWN.read().unwrap_or_else(|e| e.into_inner());
        let multi = shown.pages.values().filter(|v| v.len() > 1).count();
        let addresses = shown.pages.values().map(Vec::len).sum();
        let long = shown.long.iter().map(|v| v.1 / PAGE).sum();
        (shown.pages.len(), multi, addresses, long)
    };
    let deferred = deferred_lock().values().map(|v| v.0 / PAGE).sum();
    (distinct, multi, addresses, long, deferred)
}

/// [`map_stats`]: this process's private commit, and the system's commit and
/// its limit, in MiB.
fn commit_now() -> (usize, usize, usize) {
    let mut counters = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    let mut info = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
    // SAFETY: the buffers and sizes describe writable structures.
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb);
        K32GetPerformanceInfo(&mut info, info.cb);
    }
    (counters.PagefileUsage / MIB, info.CommitTotal * info.PageSize / MIB, info.CommitLimit * info.PageSize / MIB)
}

/// Counts a mapping call when dropped.
struct Costed {
    started: std::time::Instant,
    /// `None`: a copy of mappings.
    pages: Option<usize>,
    waited: u64,
}

impl Costed {
    fn begin(pages: Option<usize>) -> Option<Costed> {
        super::dstorage::stream_log::on().then(|| Costed { started: std::time::Instant::now(), pages, waited: 0 })
    }
}

impl Drop for Costed {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let Some(pages) = self.pages else {
            MAPPING[5].fetch_add(1, Ordering::Relaxed);
            MAPPING[6].fetch_add(ns, Ordering::Relaxed);
            return;
        };
        for (i, n) in [1, pages as u64, ns].into_iter().enumerate() {
            MAPPING[i].fetch_add(n, Ordering::Relaxed);
        }
        MAPPING[3].fetch_max(ns, Ordering::Relaxed);
        MAPPING[4].fetch_add(self.waited, Ordering::Relaxed);
    }
}

/// Whether a mapping change asks the host only for what it needs: no split
/// of a placeholder that is already the view's own, no commit of section
/// pages that are committed (`VICTORY_MAP_LEAN=0`: both every time, as
/// before).
///
/// All of the title's streaming goes through one thread, which maps the
/// pages of a batch and then submits it. Each call waits for the process's
/// one address-space lock, behind the guards' and the driver's: 200 to 400
/// us a page in the world against 10 in a menu, 2 to 4 s of every 5 s of
/// that thread (runs stream-1 and -2; all six stacks taken of it in the
/// opening were in these calls), so that models came as fast as their pages
/// could be mapped. A page took up to four calls (unmap, split, map,
/// commit), twice: the title maps a page into its pool and then has the GPU
/// map it into its tiled heap.
fn lean() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_MAP_LEAN").is_none_or(|v| v != "0"));
    *ON
}

/// The title's streaming thread runs below normal priority, as do sixteen
/// workers of ours when pipelines are made; on the console nothing else
/// wants its core. Called where that thread maps and submits: lifts a
/// thread that is below normal to above it (`VICTORY_STREAM_PRIORITY=0`:
/// left as the title set it).
pub(crate) fn lift_thread() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    static ON: LazyLock<bool> =
        LazyLock::new(|| std::env::var_os("VICTORY_STREAM_PRIORITY").is_none_or(|v| v != "0"));
    if !*ON {
        return;
    }
    // SAFETY: plain calls on this thread.
    unsafe {
        let thread = GetCurrentThread();
        if matches!(GetThreadPriority(thread), -2..0) {
            SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }
}

/// Maps `n` pages at `address`, in place of what is mapped there; null
/// `pages` unmaps. Returns `address`, or null if a page or the host fails.
pub extern "system" fn XMemMapPhysicalPages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let mapping = !pages.is_null();
    let track = map_stats::track(map_stats::From::Title, || {
        // SAFETY: as in `map_physical_pages`.
        let list = (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) });
        let table = page_table();
        (0..n)
            .map(|i| {
                let key = list
                    .and_then(|l| table.pages.get(&l[i]))
                    .map(|s| (Arc::as_ptr(&s.section) as usize, s.index));
                (address as usize + i * PAGE, key)
            })
            .collect()
    });
    let p = map_physical_pages(address, n, pages);
    drop(track);
    // GameBuild Step 1 (SCARLETT_MEM_STATS=1): measurement only.
    if mapping && !p.is_null() && victory_gpu::scarlett_mem::on() {
        victory_gpu::scarlett_mem::note(p as usize, n * PAGE, format_args!("XMemMapPhysicalPages"));
    }
    p
}

fn map_physical_pages(
    address: *mut c_void,
    n: usize,
    pages: *const usize,
) -> *mut c_void {
    let base = address as usize;
    // In the private graphics heap ([`private_heap`]): its memory stays, the
    // physical pages the title gives for it stay unused.
    if in_private_heap(base, n * PAGE) {
        private_heap_call(1, base, n * PAGE);
        return address;
    }
    // Read before any lock is taken: a fault in title memory may wait for
    // the mapping call that holds them.
    // SAFETY: the title passes `n` page numbers, or null.
    let pages = (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) }.to_vec());
    let mut costed = Costed::begin(Some(n));
    let _called = victory_gpu::timeline::span("the title's XMemMapPhysicalPages");
    let _busy = Busy::begin();
    let mut physical = physical();
    if let Some(costed) = &mut costed {
        costed.waited = costed.started.elapsed().as_nanos() as u64;
    }
    // Until the pages are mapped again: `unmap` takes whole views away and
    // maps what stays of them again, and a mapped view is a reservation
    // until it is committed. A read of title memory in place must not fall
    // into that gap (`victory_gpu::title_memory_remapping`).
    let _changing = physical.remapping(&[(base, n * PAGE)]);
    unmap(&mut physical, base, n * PAGE);
    let Some(pages) = pages else {
        return address;
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        pages.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    let mut i = 0;
    while i < n {
        let Some(first) = slices[i].clone() else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        // One view per run of consecutive slices of one section.
        let run = 1 + slices[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(slice, k)| {
                slice.as_ref().is_some_and(|s| {
                    Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k
                })
            })
            .count();
        if !map(&mut physical, base + i * PAGE, run * PAGE, first) {
            return std::ptr::null_mut();
        }
        // Phase 0 touch probe: the Scatter's pages mapped for real.
        if map_stats::touch::on() && map_stats::cur() == Some(map_stats::From::Scatter as usize) {
            let d = deferred_lock();
            for k in i..i + run {
                let at = base + k * PAGE;
                if deferred_at(&d, at).is_none() {
                    map_stats::touch::arm(at, 1);
                }
            }
        }
        i += run;
    }
    address
}

/// One page at each address; null `pages`, or a page number 0, unmaps
/// (the title passes 0 for addresses to clear).
pub extern "system" fn XMemMapPhysicalPagesScatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    let track = (!addresses.is_null()).then(|| {
        map_stats::track(map_stats::From::Scatter, || {
            let table = page_table();
            (0..n)
                .map(|i| {
                    // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
                    let (at, page) =
                        unsafe { (*addresses.add(i) as usize, if pages.is_null() { 0 } else { *pages.add(i) }) };
                    let key = (page != 0)
                        .then(|| table.pages.get(&page))
                        .flatten()
                        .map(|s| (Arc::as_ptr(&s.section) as usize, s.index));
                    (at, key)
                })
                .collect()
        })
    });
    let alias = AliasCall::begin();
    let ok = map_physical_pages_scatter(addresses, n, pages);
    drop(alias);
    drop(track);
    // GameBuild Step 1 (SCARLETT_MEM_STATS=1): each run of adjacent mapped
    // addresses, measurement only.
    if ok != 0 && !pages.is_null() && !addresses.is_null() && victory_gpu::scarlett_mem::on() {
        // SAFETY: the title passed `n` addresses.
        let list = unsafe { std::slice::from_raw_parts(addresses, n) };
        let mut run: Option<(usize, usize)> = None;
        for &a in list {
            let a = a as usize;
            match run {
                Some((s, e)) if a == e => run = Some((s, e + PAGE)),
                _ => {
                    if let Some((s, e)) = run {
                        victory_gpu::scarlett_mem::note(s, e - s, format_args!("XMemMapPhysicalPagesScatter"));
                    }
                    run = (a != 0).then_some((a, a + PAGE));
                }
            }
        }
        if let Some((s, e)) = run {
            victory_gpu::scarlett_mem::note(s, e - s, format_args!("XMemMapPhysicalPagesScatter"));
        }
    }
    ok
}

fn map_physical_pages_scatter(
    addresses: *const *mut c_void,
    n: usize,
    pages: *const usize,
) -> BOOL {
    if addresses.is_null() {
        return 0;
    }
    // All in the private graphics heap ([`private_heap`]): nothing to map.
    if PRIVATE_HEAP[1].load(Ordering::Relaxed) != 0 && n > 0 {
        // SAFETY: the title passes `n` addresses.
        let all = (0..n).all(|i| in_private_heap(unsafe { *addresses.add(i) } as usize, PAGE));
        if all {
            // SAFETY: as above, `n` > 0.
            private_heap_call(2, unsafe { *addresses } as usize, n * PAGE);
            return 1;
        }
        // SAFETY: as above.
        let some = (0..n).any(|i| in_private_heap(unsafe { *addresses.add(i) } as usize, PAGE));
        if some {
            tracing::warn!(n, "a scatter map partly in the private graphics heap: those pages are mapped there as always (VICTORY_HEAP_TWIN)");
        }
    }
    lift_thread();
    if side_by_side() > 1 && n > 1 {
        // Read before any lock is taken, as in `XMemMapPhysicalPages`.
        let wanted: Vec<(usize, usize)> = (0..n)
            // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
            .map(|i| unsafe { (*addresses.add(i) as usize, if pages.is_null() { 0 } else { *pages.add(i) }) })
            .collect();
        if wanted.iter().all(|w| w.0 % PAGE == 0) {
            return scatter(&wanted).into();
        }
    }
    for i in 0..n {
        // SAFETY: the title passes `n` addresses and, unless null, `n` pages.
        let (address, page) = unsafe {
            (
                *addresses.add(i),
                if pages.is_null() || *pages.add(i) == 0 {
                    std::ptr::null()
                } else {
                    pages.add(i)
                },
            )
        };
        if XMemMapPhysicalPages(address, 1, page).is_null() {
            return 0;
        }
    }
    1
}

/// Maps the physical pages shown at `[from, from + len)` at `to` as well,
/// in place of what `to` shows; `from` 0 unmaps. The GPU's page-mapping
/// copies (`victory_gpu`, queue `CopyPageMappingsBatchX`):
/// the title maps pages into a pool view, then has the GPU map them into its tiled
/// heap. Page by page; false if a source page is not mapped physical memory.
pub fn map_alias(to: u64, from: u64, len: u64) -> bool {
    let (to, from, len) = (to as usize, from as usize, len as usize);
    // First: dropped last, after the locks.
    let _track = map_stats::track(map_stats::From::Gpu, || gpu_keys(&[(to as u64, from as u64, len as u64)]));
    let _alias = AliasCall::begin();
    let _costed = Costed::begin(None);
    let _busy = Busy::begin();
    let mut physical = physical();
    // As in `XMemMapPhysicalPages`: no read in place meets the gap.
    let _changing = physical.remapping(&[(to, len)]);
    unmap(&mut physical, to, len);
    for k in (0..len).step_by(PAGE) {
        if from == 0 {
            break;
        }
        let at = from + k;
        let Some(slice) = physical.slice_at(at) else {
            return false;
        };
        if !map(&mut physical, to + k, PAGE, slice) {
            return false;
        }
        if map_stats::touch::on() && !deferred_lock().contains_key(&(to + k)) {
            map_stats::touch::arm(to + k, 2);
        }
    }
    true
}

/// [`map_stats`]: the pages of the GPU's copies, each keyed by the page it
/// is copied from (0 unmaps).
fn gpu_keys(ranges: &[(u64, u64, u64)]) -> Vec<(usize, map_stats::Key)> {
    ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize)
                .step_by(PAGE)
                .map(move |k| (to as usize + k, (from != 0).then(|| (0, (from as usize + k) / PAGE))))
        })
        .collect()
}

/// [`map_alias`] of many ranges, in order.
pub fn map_aliases(ranges: &[(u64, u64, u64)]) -> bool {
    // First: dropped last, after the locks.
    let _track = map_stats::track(map_stats::From::Gpu, || gpu_keys(ranges));
    let _alias = AliasCall::begin();
    let _costed = Costed::begin(None);
    lift_thread();
    if side_by_side() <= 1 {
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    // By the page: the address, and the one whose page it is to show.
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize).step_by(PAGE).map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    if pages.iter().any(|p| p.0 % PAGE != 0 || p.1.is_some_and(|from| from % PAGE != 0)) {
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    let mut ok = true;
    let mut at = 0;
    while at < pages.len() {
        let _busy = Busy::begin();
        let mut physical = physical();
        let mut ops: Vec<Op> = Vec::new();
        let mut touched = std::collections::HashSet::new();
        for &(to, from) in &pages[at..] {
            // A page the group changes already, or one it would be mapped
            // from: after it.
            if ops.len() == GROUP || touched.contains(&to) || from.is_some_and(|from| touched.contains(&from)) {
                break;
            }
            let slice = from.map(|from| physical.slice_at(from));
            ok &= !matches!(slice, Some(None));
            touched.insert(to);
            ops.push(Op::new(to, slice.flatten()));
            at += 1;
        }
        let touched: Vec<(usize, usize)> = ops.iter().map(|op| (op.at, PAGE)).collect();
        let _changing = physical.remapping(&touched);
        ok &= change(&mut physical, ops);
    }
    ok
}

/// [`map_aliases`] in two steps (`victory_gpu::resource::LaterPageMapper`,
/// `VICTORY_ALIAS_LATER`): the pages the ranges are to show are looked up now,
/// while their sources show them (the title maps other pages into its pool
/// next); what comes back maps them, once, on whichever thread calls it. From
/// ProjectLeonida/mandy.
pub fn map_aliases_later(ranges: &[(u64, u64, u64)]) -> Box<dyn FnOnce() -> bool + Send> {
    if ranges
        .iter()
        .any(|&(to, from, len)| to as usize % PAGE != 0 || (from != 0 && from as usize % PAGE != 0) || len as usize % PAGE != 0)
    {
        // Not on pages: as before, in the call.
        let done = map_aliases(ranges);
        return Box::new(move || done);
    }
    let mut ok = true;
    let mut pages: Vec<(usize, Option<Slice>)> = Vec::new();
    {
        let physical = physical();
        'ranges: for &(to, from, len) in ranges {
            let (to, from, len) = (to as usize, from as usize, len as usize);
            for k in (0..len).step_by(PAGE) {
                let slice = match from {
                    0 => None,
                    _ => match physical.slice_at(from + k) {
                        Some(slice) => Some(slice),
                        // As `map_alias`: what follows a source page that is not mapped is left.
                        None => {
                            ok = false;
                            break 'ranges;
                        }
                    },
                };
                pages.push((to + k, slice));
            }
        }
    }
    let keys = gpu_keys(ranges);
    Box::new(move || alias_pages(pages, keys) && ok)
}

/// Maps each address of `pages` to its slice (`None`: unmaps it), in order,
/// [`GROUP`] at a time side by side as [`map_aliases`] does: the second step of
/// [`map_aliases_later`].
fn alias_pages(pages: Vec<(usize, Option<Slice>)>, keys: Vec<(usize, map_stats::Key)>) -> bool {
    // First: dropped last, after the locks.
    let _track = map_stats::track(map_stats::From::Gpu, || keys);
    let _alias = AliasCall::begin();
    let _costed = Costed::begin(None);
    let mut ok = true;
    let mut at = 0;
    while at < pages.len() {
        let _busy = Busy::begin();
        let mut physical = physical();
        let mut ops: Vec<Op> = Vec::new();
        let mut touched = std::collections::HashSet::new();
        for (to, slice) in &pages[at..] {
            // A page the group changes already: after it.
            if ops.len() == GROUP || !touched.insert(*to) {
                break;
            }
            ops.push(Op::new(*to, slice.clone()));
            at += 1;
        }
        let touched: Vec<(usize, usize)> = ops.iter().map(|op| (op.at, PAGE)).collect();
        let _changing = physical.remapping(&touched);
        ok &= change(&mut physical, ops);
    }
    ok
}

/// Maps (page number not 0) or unmaps each address; false if a page is not
/// the title's or the host refuses one.
fn scatter(wanted: &[(usize, usize)]) -> bool {
    let mut ok = true;
    let mut at = 0;
    while at < wanted.len() {
        let _busy = Busy::begin();
        let mut costed = Costed::begin(None);
        let mut ops: Vec<Op> = Vec::new();
        let mut physical = physical();
        if let Some(costed) = &mut costed {
            costed.waited = costed.started.elapsed().as_nanos() as u64;
        }
        {
            let table = page_table();
            let mut touched = std::collections::HashSet::new();
            for &(to, page) in &wanted[at..] {
                if ops.len() == GROUP || !touched.insert(to) {
                    break;
                }
                let slice = table.pages.get(&page).cloned();
                if page != 0 && slice.is_none() {
                    tracing::warn!(page, "XMemMapPhysicalPagesScatter: unknown page");
                    ok = false;
                }
                ops.push(Op::new(to, slice));
                at += 1;
            }
        }
        if let Some(costed) = &mut costed {
            costed.pages = Some(ops.len());
        }
        let touched: Vec<(usize, usize)> = ops.iter().map(|op| (op.at, PAGE)).collect();
        let _changing = physical.remapping(&touched);
        ok &= change(&mut physical, ops);
    }
    ok
}

/// Pages changed under the locks at once.
const GROUP: usize = 64;

/// How many threads map a group of pages side by side (`VICTORY_MAP_THREADS`;
/// 8 unless set; 1: the caller alone, a page after the other; `auto`: 1 while
/// mapping takes little of the time, [`WIDE`] while the title streams as fast
/// as its pages are mapped, [`Busy`]).
///
/// shortcut: `auto` is not the default. The intro's diner was there in time
/// with it (one run, textures-d3), but in the dorm, where each call takes 0.3
/// ms of something that only one at a time gets (until a step of the mission,
/// after which it takes 0.01), 16 threads map no more pages than one, and the
/// groups hold the mapping lock: 260 ms a frame against 125 (textures-d4, -d2).
///
/// Mapping and unmapping a view wait for a lock that every protection change
/// of a view takes too, and our guards make 100,000 of those a second, from
/// many threads, in the world: 0.2 to 4 ms a page. One thread stands in that
/// queue once at a time. In a bench (60,000 views, five threads changing
/// protections) one thread mapped 1,500 pages a second, eight 30,000.
fn side_by_side() -> usize {
    // Diagnostics: 1 and 8 by turns.
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(on) = victory_gpu::switched("VICTORY_MAP_THREADS") {
        return if on { 8 } else { 1 };
    }
    match asked_threads() {
        Some(n) => n,
        None if BUSY.2.load(Ordering::Relaxed) => WIDE,
        None => 1,
    }
}

/// Threads while the title streams fast: they stand in the host's queue side
/// by side, each for a millisecond or two a page in the world's first seconds.
const WIDE: usize = 16;

/// `VICTORY_MAP_THREADS` as a number; `None`: by how much there is to map.
fn asked_threads() -> Option<usize> {
    static ASKED: LazyLock<Option<usize>> = LazyLock::new(|| {
        match std::env::var("VICTORY_MAP_THREADS") {
            Ok(v) if v.trim() == "auto" => None,
            v => Some(v.ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).clamp(1, 32)),
        }
    });
    *ASKED
}

/// Of the window under way: when it began, the nanoseconds spent mapping in
/// it; and whether the last one was busy.
static BUSY: (Mutex<Option<std::time::Instant>>, AtomicU64, std::sync::atomic::AtomicBool) =
    (Mutex::new(None), AtomicU64::new(0), std::sync::atomic::AtomicBool::new(false));

/// Counts the time a mapping call of the title's takes, as long as it lives.
/// More than a quarter of a window, and the calls are what loading waits for
/// (one thread of the title's makes them); less than a twentieth, they are
/// not any more.
struct Busy(std::time::Instant);

impl Busy {
    fn begin() -> Busy {
        Busy(std::time::Instant::now())
    }
}

/// Whether mapping is busy after a window of `window` with `spent` in it.
fn busy_after(was: bool, spent: std::time::Duration, window: std::time::Duration) -> bool {
    spent * if was { 20 } else { 4 } > window
}

impl Drop for Busy {
    fn drop(&mut self) {
        const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
        let now = std::time::Instant::now();
        let all = BUSY.1.fetch_add((now - self.0).as_nanos() as u64, Ordering::Relaxed) + (now - self.0).as_nanos() as u64;
        let mut began = BUSY.0.lock().unwrap_or_else(|e| e.into_inner());
        let window = now - *began.get_or_insert(self.0);
        if window < WINDOW {
            return;
        }
        *began = Some(now);
        BUSY.1.store(0, Ordering::Relaxed);
        let was = BUSY.2.load(Ordering::Relaxed);
        let is = busy_after(was, std::time::Duration::from_nanos(all), window);
        if was != is {
            BUSY.2.store(is, Ordering::Relaxed);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if asked_threads().is_none() && SAID.fetch_add(1, Ordering::Relaxed) < 200 {
                tracing::info!(
                    "title pages are mapped by {} (VICTORY_MAP_THREADS): {:.0} ms of the last {:.0} ms went into mapping calls",
                    if is { "several threads" } else { "the caller alone" },
                    all as f64 / 1e6,
                    window.as_secs_f64() * 1e3
                );
            }
        }
    }
}

/// A page of address space to unmap and, with a slice, map anew.
struct Op {
    at: usize,
    slice: Option<Slice>,
    /// A view of this page alone is there, to be unmapped.
    had: bool,
    /// The placeholder is the page's own (or will be, after the unmapping).
    own: bool,
    /// GameBuild SCARLETT_SKIP_TEX_MAP: left unmapped ([defer]).
    defer: bool,
}

impl Op {
    fn new(at: usize, slice: Option<Slice>) -> Op {
        Op { at, slice, had: false, own: false, defer: false }
    }

    /// The system calls; whether the host did as asked.
    fn run(&self) -> bool {
        if self.had {
            // SAFETY: a view we mapped; it becomes a placeholder again.
            let gone = counted(Call::Unmap, || unsafe {
                UnmapViewOfFile2(
                    GetCurrentProcess(),
                    MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at as *mut c_void },
                    MEM_PRESERVE_PLACEHOLDER,
                )
            });
            if gone == 0 {
                return false;
            }
        }
        let Some(slice) = &self.slice else {
            return true;
        };
        if self.defer {
            return true;
        }
        show(self.at, PAGE, slice, self.own)
    }
}

/// Does `ops`, each of another page, side by side: first what is noted of
/// the pages goes, then the system calls, then what is there now is noted.
/// With [`PHYSICAL`] and the change of mapping (`title_memory_remapping`)
/// held.
fn change(physical: &mut Physical, mut ops: Vec<Op>) -> bool {
    for op in &mut ops {
        let there = physical
            .views
            .range(..=op.at)
            .next_back()
            .filter(|(base, view)| op.at < **base + view.0)
            .map(|(base, view)| (*base, view.0));
        match there {
            Some((base, PAGE)) if base == op.at => {
                if map_stats::touch::on() {
                    map_stats::touch::unmapping(op.at, PAGE);
                }
                if let Some((size, slice)) = physical.views.remove(&op.at) {
                    shown_mut().forget(op.at, size, &slice);
                }
                victory_gpu::title_memory_unmapping(op.at, PAGE);
                // GameBuild: a deferred view has no view behind it.
                let deferred = undefer(op.at);
                if !deferred {
                    physical.holes.remove(&op.at);
                    (op.had, op.own) = (true, lean());
                }
            }
            // Part of a larger view.
            Some(_) => {
                unmap(physical, op.at, PAGE);
            }
            None => {}
        }
        op.defer = op.slice.is_some() && defer_wanted(op.at, PAGE);
        if op.had || op.defer {
            continue;
        }
        op.own = physical.holes.remove(&op.at) == Some(PAGE) && lean();
        if op.slice.is_some() && !op.own {
            // Cut out of a larger placeholder here, not side by side: a
            // thread that maps a piece while others cut the same one can
            // fail.
            split(op.at, PAGE);
            op.own = true;
        }
    }
    let done = pool::all(ops);
    let mut ok = true;
    for (op, done) in done {
        match op.slice {
            Some(slice) if done && op.defer => {
                if op.had {
                    physical.holes.insert(op.at, PAGE);
                }
                if !defer(physical, op.at, PAGE, &slice) {
                    // No section view: mapped after all, here.
                    victory_gpu::scarlett_skip::fell_back();
                    ok &= map(physical, op.at, PAGE, slice);
                }
            }
            Some(slice) if done => {
                // As in `map`.
                shown_mut().note(op.at, PAGE, &slice);
                victory_gpu::title_memory_remapped(op.at, PAGE);
                victory_gpu::title_memory_view(op.at, PAGE, slice.section.handle as usize, (slice.index * PAGE) as u64);
                physical.views.insert(op.at, (PAGE, slice));
                if map_stats::touch::on() {
                    map_stats::touch::arm(op.at, map_stats::cur().unwrap_or(0));
                }
            }
            None if op.had && done => {
                physical.holes.insert(op.at, PAGE);
            }
            _ => ok &= done,
        }
    }
    ok
}

/// The threads that do the system calls of [`change`].
mod pool {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    use super::{Op, side_by_side};

    struct Batch {
        ops: Vec<(Op, AtomicBool)>,
        next: AtomicUsize,
        /// Ops not done yet.
        left: AtomicUsize,
        over: (Mutex<bool>, Condvar),
    }

    impl Batch {
        /// Does ops until none is left to begin.
        fn work(&self) {
            loop {
                let i = self.next.fetch_add(1, Ordering::Relaxed);
                let Some((op, done)) = self.ops.get(i) else {
                    return;
                };
                done.store(op.run(), Ordering::Release);
                if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                    *self.over.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    self.over.1.notify_all();
                }
            }
        }
    }

    struct Pool {
        batches: Mutex<VecDeque<Arc<Batch>>>,
        more: Condvar,
    }

    fn pool() -> &'static Pool {
        static POOL: OnceLock<Pool> = OnceLock::new();
        static STARTED: std::sync::Once = std::sync::Once::new();
        let pool = POOL.get_or_init(|| Pool { batches: Mutex::default(), more: Condvar::new() });
        STARTED.call_once(|| {
            let started = (1..super::asked_threads().unwrap_or(super::WIDE).max(side_by_side()))
                .filter(|i| std::thread::Builder::new().name(format!("mapping {i}")).spawn(|| serve(pool)).is_ok())
                .count();
            tracing::info!(started, "threads that map pages side by side (VICTORY_MAP_THREADS=1: none)");
        });
        pool
    }

    fn serve(pool: &Pool) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        // SAFETY: a plain call on our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        let mut batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let Some(batch) = batches.front().cloned() else {
                batches = pool.more.wait(batches).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            if batch.next.load(Ordering::Relaxed) >= batch.ops.len() {
                // All begun: nobody needs to see it any more.
                if batches.front().is_some_and(|b| Arc::ptr_eq(b, &batch)) {
                    batches.pop_front();
                }
                continue;
            }
            drop(batches);
            batch.work();
            batches = pool.batches.lock().unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Runs `ops`; each with whether the host did it.
    pub(super) fn all(ops: Vec<Op>) -> Vec<(Op, bool)> {
        // Waking the others takes longer than a few quick calls.
        if ops.len() < 3 {
            return ops
                .into_iter()
                .map(|op| {
                    let done = op.run();
                    (op, done)
                })
                .collect();
        }
        let n = ops.len();
        let batch = Arc::new(Batch {
            ops: ops.into_iter().map(|op| (op, AtomicBool::new(false))).collect(),
            next: AtomicUsize::new(0),
            left: AtomicUsize::new(n),
            over: Default::default(),
        });
        let pool = pool();
        pool.batches.lock().unwrap_or_else(|e| e.into_inner()).push_back(batch.clone());
        if n > side_by_side() {
            pool.more.notify_all();
        } else {
            (1..n).for_each(|_| pool.more.notify_one());
        }
        batch.work();
        let mut over = batch.over.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*over {
            over = batch.over.1.wait(over).unwrap_or_else(|e| e.into_inner());
        }
        drop(over);
        // No worker changes it any more (one may still hold it for a moment).
        batch
            .ops
            .iter()
            .map(|(op, done)| {
                let op = Op { at: op.at, slice: op.slice.clone(), had: op.had, own: op.own, defer: op.defer };
                (op, done.load(Ordering::Acquire))
            })
            .collect()
    }
}

/// Maps `slice` and the slices after it over `[base, base + len)`, which
/// must lie in one placeholder.
fn map(physical: &mut Physical, base: usize, len: usize, slice: Slice) -> bool {
    if defer_wanted(base, len) {
        if defer(physical, base, len, &slice) {
            return true;
        }
        victory_gpu::scarlett_skip::fell_back();
    }
    let own = physical.holes.remove(&base) == Some(len) && lean();
    if !show(base, len, &slice, own) {
        return false;
    }
    // Noted before the GPU side is told: bytes DirectStorage put in earlier,
    // without notice at these addresses ([`pages_written`]), are there by
    // the time the copies of them go.
    shown_mut().note(base, len, &slice);
    // New contents, read-write: the GPU side's copies no longer guard it.
    victory_gpu::title_memory_remapped(base, len);
    // What the range shows now, for the GPU side's in-place census.
    victory_gpu::title_memory_view(base, len, slice.section.handle as usize, (slice.index * PAGE) as u64);
    physical.views.insert(base, (len, slice));
    true
}

// ------------------------------------------------------------------ GameBuild SCARLETT_SKIP_TEX_MAP

/// Views noted as mapped but left a placeholder (`victory_gpu::scarlett_skip`):
/// address -> (bytes, what it shows, the runtime's own address of those
/// bytes in the section's view). Taken after [`PHYSICAL`] where both are;
/// the fault that maps one for real takes this alone.
static DEFERRED: LazyLock<Mutex<BTreeMap<usize, (usize, Slice, usize)>>> = LazyLock::new(Default::default);

fn deferred_lock() -> MutexGuard<'static, BTreeMap<usize, (usize, Slice, usize)>> {
    DEFERRED.lock().unwrap_or_else(|e| e.into_inner())
}

/// `VICTORY_DEFER_FILTER=1`: [`deferred_next`] answers "nothing deferred"
/// without taking [`DEFERRED`] when no deferred view lies in the 2 MiB grains
/// under the range ([`GRAINS`]). Every refresh copy and title read asks it
/// while any texture is deferred, and nearly none of them is in one.
fn defer_filter() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_DEFER_FILTER").is_some_and(|v| v == "1"));
    *ON
}

/// log2 of a [`GRAINS`] grain: 2 MiB of the title's addresses.
const GRAIN: u32 = 21;
const GRAIN_SLOTS: usize = 1 << 16;

/// Deferred views touching each 2 MiB grain of the title's addresses, the
/// grains hashed into [`GRAIN_SLOTS`] slots (one shared by two grains only
/// sends a lookup to the lock). Changed only under [`DEFERRED`], before an
/// insert and after a remove; read without it. Kept whether or not
/// [`defer_filter`] is on.
static GRAINS: [AtomicU32; GRAIN_SLOTS] = [const { AtomicU32::new(0) }; GRAIN_SLOTS];

/// The grains `[base, base + len)` touches, as slot indexes: each slot once
/// at most (a range of more grains than slots touches every slot once).
fn grain_slots(base: usize, len: usize) -> impl Iterator<Item = usize> {
    let first = base >> GRAIN;
    let last = (base + len.max(1) - 1) >> GRAIN;
    (first..=last.min(first + GRAIN_SLOTS - 1)).map(|g| g & (GRAIN_SLOTS - 1))
}

/// Counts a view at `[base, base + len)` in or out of [`GRAINS`].
fn grains_note(base: usize, len: usize, added: bool) {
    for s in grain_slots(base, len) {
        if added {
            GRAINS[s].fetch_add(1, Ordering::AcqRel);
        } else {
            GRAINS[s].fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Whether some deferred view may lie in `[at, end)` (false: none does,
/// unless one is being added or removed meanwhile, as with the lock).
fn maybe_deferred(at: usize, end: usize) -> bool {
    if (end - 1) >> GRAIN >= (at >> GRAIN) + GRAIN_SLOTS {
        return true;
    }
    grain_slots(at, end - at).any(|s| GRAINS[s].load(Ordering::Acquire) != 0)
}

/// Inserts a deferred view, counted in [`GRAINS`] first.
fn deferred_insert(d: &mut BTreeMap<usize, (usize, Slice, usize)>, base: usize, v: (usize, Slice, usize)) {
    grains_note(base, v.0, true);
    if let Some(old) = d.insert(base, v) {
        grains_note(base, old.0, false);
    }
}

/// Removes the deferred view at `base`, counted out of [`GRAINS`] after.
fn deferred_remove(d: &mut BTreeMap<usize, (usize, Slice, usize)>, base: usize) -> Option<(usize, Slice, usize)> {
    let v = d.remove(&base)?;
    grains_note(base, v.0, false);
    Some(v)
}

/// The deferred view holding `at`: its address and entry.
fn deferred_at(d: &BTreeMap<usize, (usize, Slice, usize)>, at: usize) -> Option<(usize, usize, usize)> {
    d.range(..=at).next_back().filter(|(base, v)| at < **base + v.0).map(|(base, v)| (*base, v.0, v.2))
}

thread_local! {
    /// This thread is in a mapping call of the title's Scatter or of the
    /// GPU's page-mapping copies ([`AliasCall`]).
    static ALIAS_CALL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks a call whose pages `VICTORY_DEFER_ALIASES=1` defers, for as long
/// as it lives (calls nest: the outer one's mark stays).
struct AliasCall(bool);

impl AliasCall {
    fn begin() -> AliasCall {
        AliasCall(ALIAS_CALL.replace(victory_gpu::scarlett_skip::aliases()))
    }
}

impl Drop for AliasCall {
    fn drop(&mut self) {
        ALIAS_CALL.set(self.0);
    }
}

/// Whether `[base, base + len)` may be left unmapped: texture skip is on and
/// it lies under textures the title fills, or `VICTORY_DEFER_ALIASES=1` and
/// the Scatter or the GPU's page copies map it ([`AliasCall`]).
fn defer_wanted(base: usize, len: usize) -> bool {
    #[cfg(test)]
    let tested = TEST_DEFER.with(|t| t.get()).is_some_and(|(a, n)| base >= a && base + len <= a + n);
    #[cfg(not(test))]
    let tested = false;
    // One page at a time, as those calls map; not what stays of a larger
    // view they cut into, mapped again ([`unmap`]).
    let alias = len == PAGE && ALIAS_CALL.get();
    if !tested && !alias && !victory_gpu::scarlett_skip::on() {
        return false;
    }
    static HOOKS: std::sync::Once = std::sync::Once::new();
    HOOKS.call_once(|| {
        victory_gpu::scarlett_skip::set_hooks(victory_gpu::scarlett_skip::Hooks {
            copy: deferred_copy,
            next: deferred_next,
            materialize,
            all: deferred_all,
            window: deferred_window,
        })
    });
    tested || alias || victory_gpu::scarlett_skip::is_texture(base, len)
}

#[cfg(test)]
thread_local! {
    /// Tests: a range this thread's mapping calls defer, switch or not.
    static TEST_DEFER: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

/// Notes `[base, base + len)` as showing `slice` without mapping it: the
/// section's pages are committed through its own view, which DirectStorage
/// writes them through. False (nothing done) without such a view.
fn defer(physical: &mut Physical, base: usize, len: usize, slice: &Slice) -> bool {
    let Some(ours) = slice.section.window(slice.index, len / PAGE) else {
        return false;
    };
    // Before anything is told of it: a fault there finds it from now on.
    deferred_insert(&mut deferred_lock(), base, (len, slice.clone(), ours));
    victory_gpu::scarlett_skip::deferred(len);
    if map_stats::on() {
        map_stats::deferred(len / PAGE);
    }
    // As in `map`.
    shown_mut().note(base, len, slice);
    victory_gpu::title_memory_remapped(base, len);
    victory_gpu::title_memory_view(base, len, slice.section.handle as usize, (slice.index * PAGE) as u64);
    physical.views.insert(base, (len, slice.clone()));
    true
}

/// The view at `at` is being unmapped: whether it was a deferred one (then
/// no view of the host's is there to unmap).
fn undefer(at: usize) -> bool {
    // (Every unmapping asks: with nothing deferred, one atomic load.)
    if !victory_gpu::scarlett_skip::any() {
        return false;
    }
    let gone = deferred_remove(&mut deferred_lock(), at).is_some();
    if gone {
        victory_gpu::scarlett_skip::undeferred(false);
    }
    gone
}

/// [`victory_gpu::scarlett_skip::Hooks::copy`].
fn deferred_copy(buf: *mut u8, at: usize, len: usize, write: bool) -> usize {
    let d = deferred_lock();
    let Some((base, bytes, ours)) = deferred_at(&d, at) else {
        return 0;
    };
    let n = len.min(base + bytes - at);
    let there = (ours + (at - base)) as *mut u8;
    // SAFETY: committed bytes of the section's view, kept while the entry
    // (and its section) is; `buf` holds `len` bytes, the caller's.
    unsafe {
        if write {
            std::ptr::copy_nonoverlapping(buf.cast_const(), there, n);
        } else {
            std::ptr::copy_nonoverlapping(there.cast_const(), buf, n);
        }
    }
    n
}

/// [`victory_gpu::scarlett_skip::Hooks::next`].
fn deferred_next(at: usize, end: usize) -> Option<usize> {
    if at >= end {
        return None;
    }
    if defer_filter() && !maybe_deferred(at, end) {
        return None;
    }
    let d = deferred_lock();
    if deferred_at(&d, at).is_some() {
        return Some(at);
    }
    d.range(at + 1..end).next().map(|(base, _)| *base)
}

/// [`victory_gpu::scarlett_skip::Hooks::window`]: where the section's own
/// view holds all of the title's `[at, at + len)`, if all of it is deferred
/// and one run there.
fn deferred_window(at: usize, len: usize) -> Option<usize> {
    let end = at.saturating_add(len);
    let d = deferred_lock();
    let mut pos = at;
    let mut target = None;
    let mut expect = 0;
    loop {
        let (base, bytes, ours) = deferred_at(&d, pos)?;
        let there = ours + (pos - base);
        match target {
            None => target = Some(there),
            Some(_) if there != expect => return None,
            Some(_) => {}
        }
        expect = ours + bytes;
        pos = base + bytes;
        if pos >= end {
            return target;
        }
    }
}

/// Whether some of the title's `[at, at + len)` is deferred and no one run of
/// the section's own view holds all of it: then a read into it goes through
/// a buffer and [`write_title`] instead of mapping the ranges.
pub(crate) fn deferred_split(at: usize, len: usize) -> bool {
    len != 0
        && victory_gpu::scarlett_skip::any()
        && deferred_next(at, at.saturating_add(len)).is_some()
        && deferred_window(at, len).is_none()
}

/// Copies `bytes` into title memory at `at`: the deferred parts through the
/// section's own view, the rest in place (where a write guard faults into
/// its handler as the title's own writes do).
pub(crate) fn write_title(at: usize, bytes: &[u8]) {
    let end = at + bytes.len();
    let mut pos = at;
    while pos < end {
        let k = deferred_copy(bytes[pos - at..].as_ptr().cast_mut(), pos, end - pos, true);
        if k > 0 {
            pos += k;
            continue;
        }
        let stop = deferred_next(pos + 1, end).unwrap_or(end);
        // SAFETY: title memory the caller's request names, mapped (not
        // deferred) here; `bytes` holds these bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().add(pos - at), pos as *mut u8, stop - pos) };
        pos = stop;
    }
}

/// Fills `out` from title memory at `at`, as [`write_title`] the other way.
pub(crate) fn read_title(at: usize, out: &mut [u8]) {
    let end = at + out.len();
    let mut pos = at;
    while pos < end {
        let k = deferred_copy(out[pos - at..].as_mut_ptr(), pos, end - pos, false);
        if k > 0 {
            pos += k;
            continue;
        }
        let stop = deferred_next(pos + 1, end).unwrap_or(end);
        // SAFETY: as in `write_title`, read.
        unsafe { std::ptr::copy_nonoverlapping(pos as *const u8, out[pos - at..].as_mut_ptr(), stop - pos) };
        pos = stop;
    }
}

/// Where a kernel call should write (a file read into title memory) the
/// title's `[at, at + len)`: the kernel does not fault into our handler, so
/// a deferred page there fails the call. All of it deferred and one run of
/// the section's own view: that address, and no view is mapped. Some of it
/// deferred otherwise: those ranges are mapped first, and `at` it is.
pub(crate) fn kernel_target(at: usize, len: usize) -> usize {
    if len == 0 || !victory_gpu::scarlett_skip::any() {
        return at;
    }
    let end = at.saturating_add(len);
    if let Some(target) = deferred_window(at, len) {
        victory_gpu::scarlett_skip::kernel_read(true, 0);
        return target;
    }
    let mut mapped = 0;
    let mut pos = at;
    while let Some(next) = deferred_next(pos, end) {
        if !materialize(next) {
            break;
        }
        mapped += 1;
        pos = next;
    }
    if mapped > 0 {
        victory_gpu::scarlett_skip::kernel_read(false, mapped);
    }
    at
}

/// [`victory_gpu::scarlett_skip::Hooks::all`].
fn deferred_all(at: usize, len: usize) -> bool {
    let end = at + len;
    let d = deferred_lock();
    let mut pos = at;
    while pos < end {
        let Some((base, bytes, _)) = deferred_at(&d, pos) else {
            return false;
        };
        pos = base + bytes;
    }
    true
}

/// [`victory_gpu::scarlett_skip::Hooks::materialize`]: the deferred view
/// holding `at` is mapped for real. Takes [`DEFERRED`] alone (never
/// [`PHYSICAL`]: the faulting thread may hold a read in place that a
/// mapping call holding it waits for). Waits at most a second for it.
fn materialize(at: usize) -> bool {
    let started = std::time::Instant::now();
    let mut d = loop {
        match DEFERRED.try_lock() {
            Ok(d) => break d,
            Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if started.elapsed().as_secs() >= 1 {
                    return false;
                }
                std::thread::yield_now();
            }
        }
    };
    let Some((base, _, _)) = deferred_at(&d, at) else {
        return false;
    };
    // Out of the map but still counted in GRAINS until it is mapped: a
    // lookup beside it waits on the lock rather than reading in place.
    let Some((len, slice, ours)) = d.remove(&base) else {
        return false;
    };
    // A mapping call beside it may cut the same placeholder: tried again.
    for _ in 0..3 {
        if show(base, len, &slice, false) {
            grains_note(base, len, false);
            victory_gpu::scarlett_skip::undeferred(true);
            return true;
        }
    }
    d.insert(base, (len, slice, ours));
    false
}
/// Cuts `[base, base + len)` out of the placeholder it is in (which fails
/// harmlessly when the range is the whole placeholder).
fn split(base: usize, len: usize) {
    // SAFETY: acts only on a placeholder.
    counted(Call::Split, || unsafe {
        VirtualFree(
            base as *mut c_void,
            len,
            MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
        )
    });
}

/// The system calls of [`map`]; `own`: the placeholder at `base` is `len`
/// long already.
fn show(base: usize, len: usize, slice: &Slice, own: bool) -> bool {
    let map_view = || {
        // SAFETY: maps the section over a placeholder; acts only on one.
        counted(Call::Map, || unsafe {
            MapViewOfFile3(
                slice.section.handle,
                GetCurrentProcess(),
                base as *const c_void,
                (slice.index * PAGE) as u64,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        })
    };
    let mut view = if own { map_view() } else { MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() } };
    if view.Value as usize != base {
        split(base, len);
        view = map_view();
    }
    if view.Value as usize != base {
        tracing::warn!(
            address = format_args!("{base:#x}"),
            len,
            error = %std::io::Error::last_os_error(),
            "mapping physical pages failed (not a placeholder?)"
        );
        return false;
    }
    if !slice.section.commit_shown(slice.index, base, len) {
        // SAFETY: the view just mapped, back to a placeholder.
        unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) };
        return false;
    }
    true
}

/// Commits the section pages a view shows (once per page, whichever view).
fn commit(base: usize, len: usize) -> bool {
    if on_wine() {
        return true; // sections are committed whole there
    }
    // SAFETY: `[base, base + len)` is a view of a reserved section.
    if !unsafe { VirtualAlloc(base as *const c_void, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
        return true;
    }
    commit_refused(len, "physical pages", std::io::Error::last_os_error());
    false
}

/// Reports memory the host would not give: at the Windows commit limit to
/// `crashes.log`, since the title usually faults soon after on the null it
/// gets; otherwise as a warning.
fn commit_refused(len: usize, what: &str, error: std::io::Error) {
    if error.raw_os_error() == Some(ERROR_COMMITMENT_LIMIT as i32) {
        let mut info = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: the buffer and size describe a writable PERFORMANCE_INFORMATION.
        let queried = unsafe { K32GetPerformanceInfo(&mut info, info.cb) } != 0;
        victory_loader::log_crash(&commit_limit_message(
            len,
            what,
            &error,
            queried.then_some(&info),
        ));
    } else {
        tracing::warn!(len, %error, "committing {what} failed");
    }
}

fn commit_limit_message(
    len: usize,
    what: &str,
    error: &std::io::Error,
    info: Option<&PERFORMANCE_INFORMATION>,
) -> String {
    let mut message = format!(
        "VIctory: Windows commit limit reached while committing {len} bytes of {what}: {error}.\n"
    );
    if let Some(info) = info {
        use std::fmt::Write;

        let committed = info.CommitTotal * info.PageSize / MIB;
        let limit = info.CommitLimit * info.PageSize / MIB;
        let _ = writeln!(
            message,
            "System commit: {committed} MiB of {limit} MiB in use."
        );
    }
    message.push_str(
        "Close other applications or increase the Windows paging file size, then retry.\n",
    );
    message
}

/// Returns `[base, base + len)` to placeholders; views reaching past it
/// are mapped again outside it.
fn unmap(physical: &mut Physical, base: usize, len: usize) {
    // No bytes: no view to return. The search below would still find the
    // view holding `base` and cut it in two there, and its range of views
    // starting inside would run backwards (which `BTreeMap` panics on).
    if len == 0 {
        return;
    }
    let end = base + len;
    // Views do not overlap: the one holding `base`, then those starting
    // inside (the GPU's page mappings make one view per page).
    let first = physical
        .views
        .range(..=base)
        .next_back()
        .filter(|(at, (size, _))| *at + size > base)
        .map(|(at, _)| *at);
    let hit: Vec<usize> = first
        .into_iter()
        .chain(physical.views.range(base + 1..end).map(|(at, _)| *at))
        .collect();
    for at in hit {
        let Some((size, slice)) = physical.views.remove(&at) else {
            continue;
        };
        shown_mut().forget(at, size, &slice);
        if at < base || at + size > end {
            // Parts of it stay, and are mapped again below.
            victory_gpu::title_memory_splitting(at, size);
        }
        victory_gpu::title_memory_unmapping(at, size);
        // GameBuild: a deferred view has no view behind it (its placeholder
        // is as it was, and so is what `holes` says of it).
        let deferred = undefer(at);
        if !deferred && map_stats::touch::on() {
            map_stats::touch::unmapping(at, size);
        }
        // SAFETY: a view we mapped; it becomes a placeholder again.
        let gone = !deferred && counted(Call::Unmap, || unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: at as *mut c_void,
                },
                MEM_PRESERVE_PLACEHOLDER,
            )
        }) != 0;
        if gone && at >= base && at + size <= end {
            physical.holes.insert(at, size);
        }
        if at < base {
            map(physical, at, base - at, slice.clone());
        }
        if at + size > end {
            let index = slice.index + (end - at) / PAGE;
            map(physical, end, at + size - end, Slice { index, ..slice });
        }
    }
}

/// The oldest layout we know; newer titles pass other flag values (Minecraft
/// 0x20000001) and read the same leading fields.
#[repr(C)]
#[derive(Debug, Default)]
pub struct WorkingSet {
    pub title_limit: usize,
    pub title_used: usize,
    pub tools_limit: usize,
    pub tools_used: usize,
    pub stack_used: u32,
    pub physical_pages: u32,
    pub gpu_optimal_limit: usize,
    pub gpu_optimal_used: usize,
    pub tools_gpu_optimal_limit: usize,
    pub tools_gpu_optimal_used: usize,
    pub kernel_pool_used: u32,
    pub kernel_pool_limit: u32,
}

/// The title's budget and our process's commit as what it uses. No tools
/// memory: a retail console.
// shortcut: all fields are filled whatever the flags ask for, and use is
// not split by bandwidth class (GPU-optimal use reads 0); track
// allocations per class if a title budgets from that field.
pub extern "system" fn XMemGetWorkingSetStatistics(_which: u32, out: *mut WorkingSet) -> BOOL {
    if out.is_null() {
        return 0;
    }
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    let (gpu_optimal, standard) = victory_gpu::console::current().title_memory();
    let stats = WorkingSet {
        title_limit: gpu_optimal + standard - TRANSFERRED.load(Ordering::Relaxed),
        title_used: counters.PagefileUsage,
        gpu_optimal_limit: gpu_optimal,
        ..Default::default()
    };
    // What the title is told, logged at the first asking and at every
    // 1,024th: "used" is all the process has committed, the layer's own
    // memory and the card's included (27 GB in run 60's gameplay against a
    // limit of 13.5 GB). A title that budgets its streaming from these two
    // figures believes it is far over its limit.
    // shortcut: the figure is not yet the title's own memory alone (its
    // heaps and the pages it mapped); count those if this line shows the
    // title asking.
    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let asked = ASKED.fetch_add(1, Ordering::Relaxed);
    if asked.is_multiple_of(1024) {
        tracing::info!(
            asked = asked + 1,
            which = _which,
            limit_mb = stats.title_limit >> 20,
            used_mb = stats.title_used >> 20,
            "the title asks how much memory it uses"
        );
    }
    // SAFETY: checked non-null; the title passes room for the structure.
    unsafe { out.write(stats) };
    1
}

/// Hands title memory (standard, in 2 MiB pages) to the system. The other
/// transfers involve tools memory, which a retail console has none of.
pub extern "system" fn XMemTransferMemory(kind: u32, size: usize) -> BOOL {
    const TITLE_TO_SYSTEM: u32 = 0;
    tracing::info!(kind, size, "XMemTransferMemory");
    if size == 0 {
        return 1;
    }
    let Some(size) = size.checked_next_multiple_of(2 * MIB) else {
        return 0;
    };
    let standard = victory_gpu::console::current().title_memory().1;
    let moved = kind == TITLE_TO_SYSTEM
        && TRANSFERRED
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| {
                t.checked_add(size).filter(|&t| t <= standard)
            })
            .is_ok();
    moved.into()
}

/// The title's own `VirtualFree`. What the GPU side noted of the memory goes
/// first: the address may be other memory's the moment it is free.
extern "system" fn title_virtual_free(address: *mut c_void, size: usize, kind: u32) -> BOOL {
    const MEM_COALESCE_PLACEHOLDERS: u32 = 1;
    // The title splitting or joining its graphics heap where it is private
    // memory ([`private_heap`]): nothing to split.
    if kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) != 0 && in_private_heap(address as usize, size) {
        private_heap_call(3, address as usize, size);
        return 1;
    }
    // Splitting and joining placeholders changes nothing they show.
    if kind & (MEM_PRESERVE_PLACEHOLDER | MEM_COALESCE_PLACEHOLDERS) == 0 {
        victory_gpu::title_memory_freed(address as usize, size);
    }
    // SAFETY: the title's own arguments.
    unsafe { VirtualFree(address, size, kind) }
}

/// The title's own `VirtualProtect`, as the host's: a GPU protection it
/// changes is noted ([`note_gpu_protection`], with `VICTORY_GPU_RO_SKIP=1`).
extern "system" fn title_virtual_protect(address: *const c_void, size: usize, protect: u32, old: *mut u32) -> BOOL {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    // SAFETY: the title's own arguments.
    let ok = unsafe { VirtualProtect(address, size, protect, old) };
    if ok != 0 {
        note_gpu_protection(address as usize, size, protect);
    }
    ok
}

pub(crate) fn module() -> HleModule {
    // (The title's VirtualProtect is ours only with `VICTORY_GPU_RO_SKIP=1`:
    // off, it stays the host's own, as before.)
    let protect: Vec<crate::HleExport> = if victory_gpu::gpu_ro_skip() {
        vec![crate::HleExport { name: "VirtualProtect", address: title_virtual_protect as *const () as usize }]
    } else {
        Vec::new()
    };
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll", "kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"],
        exports: protect.into_iter().chain([
            crate::HleExport { name: "VirtualFree", address: title_virtual_free as *const () as usize },
            hle_export!(XMemAlloc),
            hle_export!(XMemFree),
            hle_export!(XMemAllocDefault),
            hle_export!(XMemFreeDefault),
            hle_export!(XMemIsToolsMemAvailable),
            hle_export!(XMemAllocatePhysicalPages),
            hle_export!(XMemFreePhysicalPages),
            hle_export!(XMemMapPhysicalPages),
            hle_export!(XMemMapPhysicalPagesScatter),
            hle_export!(XMemVirtualAlloc),
            hle_export!(XMemVirtualQuery),
            hle_export!(XMemGetWorkingSetStatistics),
            hle_export!(XMemTransferMemory),
        ]).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(address: *const c_void) -> BasicInformation {
        // SAFETY: plain data; zero is a valid value.
        let mut info: BasicInformation = unsafe { std::mem::zeroed() };
        // SAFETY: a pseudo handle needs no closing.
        let process = unsafe { GetCurrentProcess() };
        assert_eq!(XMemVirtualQuery(process, address, &mut info), 1);
        info
    }

    #[test]
    fn alloc_honours_alignment_and_frees() {
        for (field, align) in [(0, 16), (4, 16), (0xc, 4096), (0x10, 64 * 1024)] {
            let attributes = field << ALIGNMENT_SHIFT | 1 << 29; // a graphics type
            let p = XMemAlloc(100, attributes);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0, "field {field:#x}");
            // SAFETY: 100 bytes were allocated.
            unsafe { p.cast::<u8>().write_bytes(0xab, 100) };
            XMemFree(p, attributes);
        }
        let p = XMemAlloc(4096, ALLOC_32BIT);
        assert!(!p.is_null() && (p as usize) < 1 << 32);
        XMemFree(p, ALLOC_32BIT);
    }

    #[test]
    fn virtual_alloc_meets_console_constraints() {
        const GPU_READ_WRITE: u32 = 0x2000;
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            4 * MIB,
            PAGES_2M | MEM_RESERVE | MEM_COMMIT,
            GRAPHICS | 7 << 12, // 40-bit addresses
            PAGE_READWRITE | GPU_READ_WRITE,
        );
        assert!(!p.is_null());
        assert_eq!(p as usize % (2 * MIB), 0);
        assert!((p as usize) < 1 << 40);
        let info = query(p);
        assert_eq!(info.host.State, MEM_COMMIT);
        assert_eq!(info.host.Protect, PAGE_READWRITE);
        assert_eq!(info.flags & GRAPHICS, GRAPHICS);
        // Write-watched, for the GPU side's copies.
        let (mut found, mut count, mut granularity) = ([0usize; 4], 4, 0);
        // SAFETY: room for `count` addresses.
        let watched = unsafe {
            windows_sys::Win32::System::Memory::GetWriteWatch(
                0,
                p,
                4 * MIB,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        assert_eq!(watched, 0);
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
        assert_eq!(query(p).flags, 0);
        // No address field: above the 32-bit range and below 2^40, where
        // the console keeps it.
        let p = XMemVirtualAlloc(
            std::ptr::null_mut(),
            16 << 30,
            MEM_RESERVE,
            GRAPHICS,
            PAGE_NOACCESS,
        );
        assert!(!p.is_null() && (p as usize) >= 1 << 32, "{p:p}");
        assert!((p as usize) + (16 << 30) <= 1 << 40, "{p:p}");
        // SAFETY: our own reservation.
        assert_ne!(unsafe { VirtualFree(p, 0, MEM_RELEASE) }, 0);
    }

    #[test]
    fn transfers_shrink_the_title_budget() {
        let mut before = WorkingSet::default();
        assert_eq!(XMemGetWorkingSetStatistics(0x2000_0001, &mut before), 1);
        assert!(before.title_used > 0);
        assert_eq!(XMemTransferMemory(0, 128 * MIB - 1), 1);
        assert_eq!(XMemTransferMemory(2, MIB), 0, "no tools memory");
        let standard = victory_gpu::console::current().title_memory().1;
        assert_eq!(XMemTransferMemory(0, standard), 0, "over budget");
        let mut after = WorkingSet::default();
        XMemGetWorkingSetStatistics(0x2000_0001, &mut after);
        assert_eq!(before.title_limit - after.title_limit, 128 * MIB);
    }

    #[test]
    fn statistics_have_the_console_layout() {
        assert_eq!(size_of::<WorkingSet>(), 0x50);
        assert_eq!(size_of::<BasicInformation>(), 0x40);
        assert_eq!(std::mem::offset_of!(WorkingSet, gpu_optimal_limit), 0x28);
    }

    #[test]
    fn commit_limit_report_includes_request_and_system_commit() {
        let error = std::io::Error::from_raw_os_error(ERROR_COMMITMENT_LIMIT as i32);
        let info = PERFORMANCE_INFORMATION {
            CommitTotal: 512,
            CommitLimit: 768,
            PageSize: 4096,
            ..Default::default()
        };
        let report = commit_limit_message(4 * MIB, "physical pages", &error, Some(&info));
        assert!(report.contains("4194304 bytes of physical pages"));
        assert!(report.contains("2 MiB of 3 MiB in use"));
        let fallback = commit_limit_message(4 * MIB, "virtual memory", &error, None);
        assert!(fallback.contains("4194304 bytes of virtual memory"));
        for report in [&report, &fallback] {
            assert!(report.contains("os error 1455"));
            assert!(report.contains("Windows paging file size"));
        }
        assert!(!fallback.contains("System commit:"));
    }

    #[test]
    fn physical_pages_map_alias_and_unmap() {
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        assert_eq!(n, 3);
        // Packed into 21 bits as `number >> 4`, as the title keeps them.
        for p in pages {
            assert_eq!((p >> 4 & 0x1f_ffff) << 4, p);
        }
        // Reservations of 64 KiB pages, as titles make them for mapping.
        let reserve = || {
            XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            )
        };
        let (a, b) = (reserve(), reserve());
        assert!(!a.is_null() && !b.is_null());
        let at = |p: *mut c_void, page: usize| p.wrapping_byte_add(page * PAGE);
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);

        // The same page at a second address shows the same bytes.
        assert_eq!(
            XMemMapPhysicalPages(at(b, 1), 1, pages[2..].as_ptr()),
            at(b, 1)
        );
        // SAFETY: both pages are mapped read-write.
        unsafe {
            at(a, 2).cast::<u8>().write(7);
            assert_eq!(at(b, 1).cast::<u8>().read(), 7);
            a.cast::<u8>().write(1);
        }
        // Writes into pages (DirectStorage's) show through their views.
        assert!(write_physical(&pages[2..], 1, &[9]));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { at(b, 1).cast::<u8>().add(1).read() }, 9);

        // Unmapping the middle page keeps its neighbours.
        assert_eq!(
            XMemMapPhysicalPages(at(a, 1), 1, std::ptr::null()),
            at(a, 1)
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(at(a, 2)).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { at(a, 2).cast::<u8>().read() }, 7);

        // A scattered page lands in the hole.
        let addresses = [at(a, 1)];
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, pages.as_ptr()),
            1
        );
        // SAFETY: page 0 is now mapped at both `a` and `a + PAGE`.
        assert_eq!(unsafe { at(a, 1).cast::<u8>().read() }, 1);
        // Page number 0 unmaps.
        assert_eq!(
            XMemMapPhysicalPagesScatter(addresses.as_ptr(), 1, [0usize].as_ptr()),
            1
        );
        assert_eq!(query(at(a, 1)).host.State, MEM_RESERVE);
        // The GPU's page-mapping copy: what `a + 2 pages` shows, at `b`.
        assert!(map_alias(b as u64, at(a, 2) as u64, PAGE as u64));
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { b.cast::<u8>().read() }, 7);
        assert!(map_alias(b as u64, 0, PAGE as u64));
        assert_eq!(query(b).host.State, MEM_RESERVE);
        assert!(!map_alias(b as u64, at(a, 1) as u64, PAGE as u64));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
        assert_eq!(XMemIsToolsMemAvailable(), 0);
    }

    /// A thread that reads a mapped page in place, as the GPU side reads a
    /// texture, never meets the moment in which the runtime has taken the
    /// page's view away to map it again: mapping the same pages at the same
    /// address unmaps the view and maps a new one, and without the lock the
    /// reader faults on a page "reserved, never committed" (the crashes of
    /// runs 71 and 74).
    #[test]
    fn a_read_in_place_never_meets_the_gap_of_a_remapping() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mut pages = [0usize; 3];
        let mut n = 3;
        assert_eq!(XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            3 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        // SAFETY: mapped read-write.
        unsafe { a.cast::<u8>().write(1) };
        let first = a as usize;
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let reader = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut reads = 0u64;
                // (Once at least: the mapping thread may be done before this
                // one's first turn.)
                while reads == 0 || !stop.load(Ordering::Relaxed) {
                    let _reading = victory_gpu::title_memory_reading();
                    // SAFETY: the page is mapped whenever no change of
                    // mapping is under way, and none is while `_reading`
                    // is held.
                    assert_eq!(unsafe { (first as *const u8).read_volatile() }, 1);
                    reads += 1;
                }
                reads
            })
        };
        for _ in 0..2000 {
            // The same pages at the same address: the view goes and comes
            // back, with the same bytes.
            assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        }
        stop.store(true, Ordering::Relaxed);
        assert!(reader.join().expect("the reader never faulted") > 0);
        assert_eq!(XMemMapPhysicalPages(a, 3, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// A title thread that reads and writes a page of a view while other
    /// pages of the view are unmapped and mapped again, as the console lets
    /// it: the page was never given up.
    #[test]
    fn a_title_thread_goes_on_using_the_rest_of_a_view() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pages = allocate(4);
        for _ in 0..200 {
            // A new reservation each time: the pieces of a view cut up stay
            // cut up.
            let a = XMemVirtualAlloc(
                std::ptr::null_mut(),
                4 * PAGE,
                MEM_RESERVE | PAGES_64K,
                0,
                PAGE_READWRITE,
            );
            assert!(!a.is_null());
            assert_eq!(XMemMapPhysicalPages(a, 4, pages.as_ptr()), a);
            let (first, stop) = (a as usize, AtomicBool::new(false));
            // SAFETY: mapped read-write.
            unsafe { (first as *mut u64).write_volatile(0) };
            std::thread::scope(|s| {
                let title = s.spawn(|| {
                    let mut n = 0u64;
                    // SAFETY (the block): the first page is the title's all
                    // the time; a fault would end the process.
                    unsafe {
                        while !stop.load(Ordering::Relaxed) {
                            assert_eq!((first as *const u64).read_volatile(), n);
                            n += 1;
                            (first as *mut u64).write_volatile(n);
                        }
                    }
                    n
                });
                // SAFETY: as above.
                while !title.is_finished() && unsafe { (first as *const u64).read_volatile() } < 100 {}
                for page in [3, 2, 1] {
                    let at = a.wrapping_byte_add(page * PAGE);
                    assert_eq!(XMemMapPhysicalPages(at, 1, std::ptr::null()), at);
                    assert_eq!(XMemMapPhysicalPages(at, 1, pages[page..].as_ptr()), at);
                }
                stop.store(true, Ordering::Relaxed);
                assert!(title.join().expect("the title's thread never faulted") > 0);
            });
            assert_eq!(XMemMapPhysicalPages(a, 4, std::ptr::null()), a);
        }
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// GameBuild SCARLETT_SKIP_TEX_MAP: deferred pages are not mapped, take
    /// DirectStorage's writes and the runtime's copies through the section
    /// view, and are mapped with their bytes at the first access.
    #[test]
    fn deferred_texture_pages_map_at_first_access() {
        const N: usize = 4;
        let pages = allocate(N);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), N * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let at = |k: usize| (a + k * PAGE) as *mut c_void;
        TEST_DEFER.with(|t| t.set(Some((a, N * PAGE))));
        // One call: the whole range deferred.
        assert_eq!(XMemMapPhysicalPages(at(0), N, pages.as_ptr()), at(0));
        assert!((0..N).all(|k| query(at(k)).host.State == MEM_RESERVE));
        assert!(deferred_all(a, N * PAGE));
        assert!(maybe_deferred(a, a + N * PAGE) && maybe_deferred(a + PAGE, a + PAGE + 1));
        // DirectStorage's way in: through the section's view.
        let data: Vec<u8> = (0..N * PAGE).map(|i| (i * 7 % 251) as u8).collect();
        assert!(write_physical(&pages, 0, &data));
        // The runtime's copy reads it there.
        let mut back = vec![0u8; 3 * PAGE];
        assert_eq!(deferred_copy(back.as_mut_ptr(), a + PAGE / 2, back.len(), false), back.len());
        assert_eq!(back[..], data[PAGE / 2..PAGE / 2 + 3 * PAGE]);
        assert_eq!(deferred_next(a + N * PAGE, a + 2 * N * PAGE), None);
        assert_eq!(deferred_next(a + 5, a + PAGE), Some(a + 5));
        // A write through the copy lands in the pages.
        assert_eq!(deferred_copy([9u8; 8].as_ptr().cast_mut(), a + 64, 8, true), 8);
        // The first access maps it, with the bytes.
        // SAFETY: deferred title memory: the fault maps it.
        unsafe {
            assert_eq!(at(0).cast::<u8>().add(64).read_volatile(), 9);
            assert_eq!(at(0).cast::<u8>().add(200).read_volatile(), data[200]);
            assert_eq!(at(3).cast::<u8>().add(5).read_volatile(), data[3 * PAGE + 5]);
        }
        assert_eq!(query(at(0)).host.State, MEM_COMMIT);
        assert!(deferred_lock().range(a..a + N * PAGE).next().is_none());
        // Unmapped, then a scatter: each page deferred, then mapped by its read.
        assert_eq!(XMemMapPhysicalPages(at(0), N, std::ptr::null()), at(0));
        assert!((0..N).all(|k| query(at(k)).host.State == MEM_RESERVE));
        let to: Vec<*mut c_void> = (0..N).map(|k| at(N - 1 - k)).collect();
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), N, pages.as_ptr()), 1);
        assert_eq!(deferred_lock().range(a..a + N * PAGE).count(), N);
        for k in 0..N {
            // SAFETY: as above; page k shows physical page N - 1 - k.
            unsafe { assert_eq!(at(k).cast::<u8>().add(300).read_volatile(), data[(N - 1 - k) * PAGE + 300]) };
        }
        // Remapped over a deferred and a mapped page alike; then all gone.
        assert_eq!(XMemMapPhysicalPagesScatter([at(0), at(1)].as_ptr(), 2, [pages[0], pages[1]].as_ptr()), 1);
        // SAFETY: as above.
        unsafe { assert_eq!(at(1).cast::<u8>().add(1).read_volatile(), data[PAGE + 1]) };
        assert_eq!(XMemMapPhysicalPages(at(0), N, std::ptr::null()), at(0));
        assert!((0..N).all(|k| query(at(k)).host.State == MEM_RESERVE));
        assert!(physical().views.range(a..a + N * PAGE).next().is_none());
        assert!(deferred_lock().range(a..a + N * PAGE).next().is_none());
        TEST_DEFER.with(|t| t.set(None));
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// The grains count each view once per 2 MiB it touches, in and out
    /// again; a range of more grains than slots touches each slot once.
    #[test]
    fn grains_count_views_in_and_out() {
        let slot = |at: usize| (at >> GRAIN) & (GRAIN_SLOTS - 1);
        let count = |at: usize| GRAINS[slot(at)].load(Ordering::Acquire);
        // Far above anything the other tests map.
        let base = 0x7ab0_0000_0000usize + (1 << GRAIN) - PAGE;
        let before = (count(base), count(base + PAGE));
        grains_note(base, 2 * PAGE, true);
        assert_eq!((count(base), count(base + PAGE)), (before.0 + 1, before.1 + 1));
        assert!(maybe_deferred(base + PAGE, base + PAGE + 1));
        grains_note(base, 2 * PAGE, false);
        assert_eq!((count(base), count(base + PAGE)), before);
        assert_eq!(grain_slots(base, 2 * PAGE).count(), 2);
        assert_eq!(grain_slots(base, PAGE).count(), 1);
        assert_eq!(grain_slots(0, (GRAIN_SLOTS + 5) << GRAIN).count(), GRAIN_SLOTS);
        assert!(maybe_deferred(0, (GRAIN_SLOTS + 5) << GRAIN));
    }

    /// Many pages in one call: mapped, moved over each other's addresses,    /// given twice in one list, copied by the GPU's mappings and unmapped.
    #[test]
    fn a_scatter_of_many_pages_is_what_one_after_the_other_is() {
        const N: usize = 200;
        let pages = allocate(N);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 2 * N * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        let at = |k: usize| (a + k * PAGE) as *mut c_void;
        let first = |k: usize| at(k).cast::<u64>();
        for round in 0..4_usize {
            // Every address shows another page each round.
            let to: Vec<*mut c_void> = (0..N).map(|i| at((i + 7 * round) % N)).collect();
            assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), N, pages.as_ptr()), 1);
            for i in 0..N {
                // SAFETY: mapped read-write.
                unsafe {
                    if round > 0 {
                        assert_eq!(first((i + 7 * round) % N).read(), (1000 * (round - 1) + i) as u64);
                    }
                    first((i + 7 * round) % N).write((1000 * round + i) as u64);
                }
            }
        }
        // The GPU's copies of the mappings, in ranges and one by one; a page
        // mapped from one the same call has mapped shows the same.
        let half = (N / 2 * PAGE) as u64;
        let (from, to) = (a as u64, at(N) as u64);
        assert!(map_aliases(&[(to, from, half), (to + half, to, half)]));
        for k in 0..N / 2 {
            // SAFETY: mapped read-write.
            unsafe {
                assert_eq!(first(N + k).read(), first(k).read());
                assert_eq!(first(N + N / 2 + k).read(), first(k).read());
                first(N + k).write(5);
                assert_eq!(first(k).read(), 5);
            }
        }
        // An address twice: the last one counts; page 0 unmaps.
        let to = [at(0), at(1), at(0), at(2), at(3), at(0)];
        let what = [pages[5], pages[6], 0, 0, pages[7], pages[8]];
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), 6, what.as_ptr()), 1);
        assert_eq!(query(at(2)).host.State, MEM_RESERVE);
        // SAFETY: mapped read-write; the same page at both.
        unsafe {
            first(0).write(77);
            assert_eq!(XMemMapPhysicalPagesScatter([at(2), at(4), at(6)].as_ptr(), 3, [pages[8]; 3].as_ptr()), 1);
            assert_eq!((first(2).read(), first(4).read(), first(6).read()), (77, 77, 77));
        }
        // A page the title does not own.
        assert_eq!(XMemMapPhysicalPagesScatter([at(0), at(1)].as_ptr(), 2, [pages[0], 1].as_ptr()), 0);
        // All gone, also parts of a larger view.
        assert_eq!(XMemMapPhysicalPages(at(0), 4, std::ptr::null()), at(0));
        // SAFETY: placeholders of ours, nothing mapped in them.
        unsafe { VirtualFree(at(0), 4 * PAGE, MEM_RELEASE | 1 /* MEM_COALESCE_PLACEHOLDERS */) };
        assert_eq!(XMemMapPhysicalPages(at(0), 4, pages.as_ptr()), at(0));
        assert!(map_aliases(&[(a as u64, 0, (2 * N * PAGE) as u64)]));
        assert!((0..2 * N).all(|k| query(at(k)).host.State == MEM_RESERVE));
        assert!(physical().views.range(a..a + 2 * N * PAGE).next().is_none());
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// Pages keep what they hold however often they are mapped, moved and
    /// unmapped without a commit or a split of their own.
    #[test]
    fn pages_mapped_again_hold_what_they_held() {
        let pages = allocate(3);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 8 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
        assert!(!a.is_null());
        let at = |k: usize| a.wrapping_byte_add(k * PAGE);
        for round in 0..6_usize {
            for (k, page) in pages.iter().enumerate() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, page), to);
                let first = to.cast::<u64>();
                // SAFETY: mapped read-write; the far end of the page too.
                unsafe {
                    if round > 0 {
                        assert_eq!(first.read(), (round * 16 + k - 16) as u64);
                        assert_eq!(first.add(PAGE / 8 - 1).read(), k as u64);
                    }
                    first.write((round * 16 + k) as u64);
                    first.add(PAGE / 8 - 1).write(k as u64);
                }
            }
            for k in 0..pages.len() {
                let to = at((round + 2 * k) % 8);
                assert_eq!(XMemMapPhysicalPages(to, 1, std::ptr::null()), to);
                assert_eq!(query(to).host.State, MEM_RESERVE);
            }
            // The title joins what it unmapped: the next view splits it anew.
            if round == 3 {
                // SAFETY: placeholders of ours, nothing mapped in them.
                unsafe {
                    VirtualFree(a, 8 * PAGE, MEM_RELEASE | 1 /* MEM_COALESCE_PLACEHOLDERS */)
                };
            }
        }
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_no_pages_changes_nothing() {
        let pages = allocate(2);
        let a = XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!a.is_null());
        assert_eq!(XMemMapPhysicalPages(a, 2, pages.as_ptr()), a);
        // SAFETY: both pages are mapped read-write.
        unsafe { a.cast::<u8>().write(5) };
        let second = a.wrapping_byte_add(PAGE);

        // A count of 0 at the start of a view, inside it and past it: with
        // pages, without (an unmap), and as the GPU's page-mapping copy.
        for at in [a, second, a.wrapping_byte_add(2 * PAGE)] {
            assert_eq!(XMemMapPhysicalPages(at, 0, pages.as_ptr()), at);
            assert_eq!(XMemMapPhysicalPages(at, 0, std::ptr::null()), at);
            assert!(map_alias(at as u64, a as u64, 0));
            assert!(map_alias(at as u64, 0, 0));
        }

        // The view is still the one view it was.
        let view = physical().views.get(&(a as usize)).map(|v| v.0);
        assert_eq!(view, Some(2 * PAGE));
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(query(second).host.State, MEM_COMMIT);
        // SAFETY: still mapped.
        assert_eq!(unsafe { a.cast::<u8>().read() }, 5);

        // A count of 1 still unmaps that page alone.
        assert_eq!(XMemMapPhysicalPages(second, 1, std::ptr::null()), second);
        assert_eq!(query(second).host.State, MEM_RESERVE);
        assert_eq!(query(a).host.State, MEM_COMMIT);
        assert_eq!(XMemMapPhysicalPages(a, 1, std::ptr::null()), a);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// What a title that maps and unmaps pages all the time costs the
    /// workers that write others: 24 threads look pages up, fill one and
    /// tell of it, as a request does, while one maps.
    /// `cargo test --release -p victory-hle --lib map_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn map_bench() {
        use std::sync::atomic::AtomicU64;
        use std::time::{Duration, Instant};
        let pages = allocate(1024);
        let a = XMemVirtualAlloc(std::ptr::null_mut(), 1024 * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE) as usize;
        for mapping in [false, true] {
            let (done, waited, worst, maps) =
                (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
            let until = Instant::now() + Duration::from_secs(3);
            std::thread::scope(|s| {
                if mapping {
                    s.spawn(|| {
                        let at: Vec<*mut c_void> = (0..256).map(|i| (a + i * PAGE) as *mut c_void).collect();
                        while Instant::now() < until {
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, pages.as_ptr()), 1);
                            assert_eq!(XMemMapPhysicalPagesScatter(at.as_ptr(), 256, std::ptr::null()), 1);
                            maps.fetch_add(512, Ordering::Relaxed);
                        }
                    });
                }
                for t in 0..24 {
                    let (pages, done, waited, worst) = (&pages, &done, &waited, &worst);
                    s.spawn(move || {
                        let mut i = 256 + t * 16;
                        while Instant::now() < until {
                            let page = &pages[i..=i];
                            i = if i == 256 + t * 16 + 15 { 256 + t * 16 } else { i + 1 };
                            let began = Instant::now();
                            assert!(pages_known(page, 0, PAGE));
                            let mut window = page_window(page, 0, PAGE).unwrap();
                            let looked = began.elapsed();
                            window.bytes().fill(t as u8);
                            let began = Instant::now();
                            pages_written(page, 0, PAGE);
                            let took = (looked + began.elapsed()).as_nanos() as u64;
                            waited.fetch_add(took, Ordering::Relaxed);
                            worst.fetch_max(took, Ordering::Relaxed);
                            done.fetch_add(1, Ordering::Relaxed);
                        }
                    });
                }
            });
            let n = done.load(Ordering::Relaxed).max(1);
            println!(
                "mapping {mapping}: {:.0} requests/s, {:.1} us of each on lookups and notices (worst {:.1} ms); {:.0} maps/s",
                n as f64 / 3.0,
                waited.load(Ordering::Relaxed) as f64 / n as f64 / 1e3,
                worst.load(Ordering::Relaxed) as f64 / 1e6,
                maps.load(Ordering::Relaxed) as f64 / 3.0
            );
        }
        assert_eq!(XMemFreePhysicalPages(1024, pages.as_ptr()), 1);
    }

    /// `n` pages of one new allocation.
    fn allocate(n: usize) -> Vec<usize> {
        let (mut pages, mut given) = (vec![0; n], n);
        assert_eq!(
            XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        assert_eq!(given, n);
        pages
    }

    /// The bytes of one page, through a view of our own.
    fn page_bytes(page: usize) -> Vec<u8> {
        let slice = page_table().pages.get(&page).cloned().expect("known page");
        View::map(&slice, 1).expect("mapped").bytes().to_vec()
    }

    #[test]
    fn runs_group_consecutive_pages_of_one_allocation() {
        let (a, b) = (allocate(3), allocate(1));
        let lengths = |pages: &[usize], offset, len| {
            runs(pages, offset, len).map(|r| r.iter().map(|&(_, n)| n).collect::<Vec<_>>())
        };
        assert_eq!(lengths(&a, 0, 3 * PAGE), Some(vec![3]));
        // Only the pages the bytes reach.
        assert_eq!(lengths(&a, PAGE + 5, 10), Some(vec![1]));
        assert_eq!(lengths(&a, PAGE - 1, 2), Some(vec![2]));
        assert_eq!(lengths(&a, 0, 0), Some(vec![]));
        // Out of order, or across allocations: one run each.
        assert_eq!(
            lengths(&[a[0], a[2], a[1]], 0, 3 * PAGE),
            Some(vec![1, 1, 1])
        );
        assert_eq!(lengths(&[a[1], a[2], b[0]], 0, 3 * PAGE), Some(vec![2, 1]));
        // A slice that follows on in another section starts a run.
        assert_eq!(lengths(&[b[0], a[1]], 0, 2 * PAGE), Some(vec![1, 1]));
        // Too few pages for the bytes, or an unknown one.
        assert_eq!(lengths(&a, 0, 3 * PAGE + 1), None);
        assert_eq!(lengths(&[a[0], 0x10], 0, 2 * PAGE), None);
        assert_eq!(lengths(&a, usize::MAX, 2), None);
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn writes_cross_runs_and_allocations() {
        let (a, b) = (allocate(2), allocate(1));
        let pages = [a[0], a[1], b[0]];
        let data: Vec<u8> = (0..2 * PAGE + 64).map(|i| (i * 7 % 251) as u8).collect();
        let offset = PAGE - 32;
        // Past the third page: the second run is too short.
        assert!(!write_physical(&pages, offset, &data));
        assert!(write_physical(&pages, offset, &data[..2 * PAGE]));
        let seen: Vec<u8> = pages.iter().flat_map(|&p| page_bytes(p)).collect();
        assert!(seen[..offset].iter().all(|&b| b == 0), "before the offset");
        assert_eq!(seen[offset..offset + 2 * PAGE], data[..2 * PAGE]);
        assert!(seen[offset + 2 * PAGE..].iter().all(|&b| b == 0), "after");
        assert!(
            !write_physical(&[a[0], 0x10], 0, &data[..PAGE + 1]),
            "unknown page"
        );
        assert_eq!(XMemFreePhysicalPages(2, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    /// Pages say where the title has them mapped, byte for byte (after
    /// fork PR #571's test; its runs are whole pages).
    #[test]
    fn pages_say_where_they_are_mapped() {
        let pages = allocate(3);
        let reserve = |n: usize| {
            let at = XMemVirtualAlloc(std::ptr::null_mut(), n * PAGE, MEM_RESERVE | PAGES_64K, 0, PAGE_READWRITE);
            assert!(!at.is_null());
            at
        };
        // `b` keeps a page unmapped at either end, so that no run at `b`
        // ever touches one at `a`, wherever the host puts the two.
        let (a, b) = (reserve(3), reserve(4));
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty(), "mapped nowhere");
        // All three at `a`; the last two at `b`, from its second page on.
        assert_eq!(XMemMapPhysicalPages(a, 3, pages.as_ptr()), a);
        let second = b.wrapping_byte_add(PAGE);
        assert_eq!(XMemMapPhysicalPages(second, 2, pages[1..].as_ptr()), second);
        let (a, second) = (a as usize, second as usize);
        let sorted = |mut runs: Vec<(usize, usize)>| {
            runs.sort_unstable();
            runs
        };
        assert_eq!(shown_at(&pages, 0, PAGE), vec![(a, PAGE)]);
        // A request for part of a page names those bytes alone.
        assert_eq!(shown_at(&pages, 0x4000, 0x3000), vec![(a + 0x4000, 0x3000)]);
        // Across two pages, shown at two addresses each: one run at each.
        assert_eq!(
            shown_at(&pages, PAGE + 1, PAGE),
            sorted(vec![(a + PAGE + 1, PAGE), (second + 1, PAGE)])
        );
        // A page unmapped in the middle of a view: the rest still shows.
        let middle = (a + PAGE) as *mut c_void;
        assert_eq!(XMemMapPhysicalPages(middle, 1, std::ptr::null()), middle);
        assert_eq!(
            shown_at(&pages, 0, 3 * PAGE),
            sorted(vec![(a, PAGE), (a + 2 * PAGE, PAGE), (second, 2 * PAGE)])
        );
        // Too few pages for the bytes: nothing (the write fails too).
        assert!(shown_at(&pages, 0, 3 * PAGE + 1).is_empty());
        for (at, n) in [(a, 3), (second, 2)] {
            let at = at as *mut c_void;
            assert_eq!(XMemMapPhysicalPages(at, n, std::ptr::null()), at);
        }
        assert!(shown_at(&pages, 0, 3 * PAGE).is_empty());
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    #[test]
    fn mapping_is_busy_from_a_quarter_of_the_time_to_a_twentieth() {
        let ms = std::time::Duration::from_millis;
        assert!(!busy_after(false, ms(60), ms(250)) && busy_after(false, ms(70), ms(250)));
        assert!(busy_after(true, ms(15), ms(250)) && !busy_after(true, ms(12), ms(250)));
        // A window without a call, then one short one.
        assert!(!busy_after(true, ms(5), ms(4000)));
    }

    #[test]
    fn page_windows_cover_one_run_in_place() {
        let (a, b) = (allocate(3), allocate(1));
        let mut window = page_window(&a, PAGE + 3, PAGE).expect("one run");
        assert_eq!(window.bytes().len(), PAGE);
        window.bytes().fill(0x5a);
        drop(window);
        let (second, third) = (page_bytes(a[1]), page_bytes(a[2]));
        assert!(second[..3].iter().all(|&b| b == 0));
        assert!(second[3..].iter().all(|&b| b == 0x5a));
        assert!(third[..3].iter().all(|&b| b == 0x5a));
        assert!(third[3..].iter().all(|&b| b == 0));
        // Several runs, or an unknown page: no window.
        assert!(page_window(&[a[0], b[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[a[1], a[0]], 0, PAGE + 1).is_none());
        assert!(page_window(&[0x10], 0, 1).is_none());
        // One page of several is still one run.
        assert!(page_window(&[a[0], b[0]], 0, PAGE).is_some());
        assert_eq!(XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }
}
