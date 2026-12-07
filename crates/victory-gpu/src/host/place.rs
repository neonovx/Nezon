//! The title's buffer copies, done on the card at their place in the list
//! (`VICTORY_COPIES_IN_PLACE`, on by default; `0`: all at submission, on the
//! CPU, as before).
//!
//! A buffer copy was done in title memory when its list was submitted, before
//! any draw of the submission ran, and the host copies refreshed after it.
//! That is another order than the list's: draws ahead of the copy read what
//! it put; of two copies to the same bytes with a draw behind each, both
//! draws read the second; a source that a dispatch of the same submission
//! writes first was read as it was before it; and a destination the
//! submissions in the air still read changed under them (where its host copy
//! has one side only, `crate::shadow::card_all`).
//!
//! Now the list copies, in the destination's host copy: out of the source's
//! host copy where shaders write that one, else out of upload memory of the
//! list that takes the source's bytes when the list is submitted (a source
//! shaders never wrote is the title's CPU's, or a copy's put there earlier in
//! the submission). What is written there is a shader's write from then on:
//! the bytes are declared, and what the card made of them is put into title
//! memory before the title is told of the submission.
//!
//! Title memory takes the copy at submission as well, as it did: fills of
//! upload memory, textures and host copies that lie over the same bytes read
//! it there. The reference of the destination's host copy takes the same
//! bytes ([`Shadow::placed_copy`]), so what the landing finds is what the card
//! made of them afterwards (a counter copied to zero and counted up; a source
//! that a shader wrote in between), and nothing is sent up over it. Where
//! flights in the air may write the source or the destination this is left to
//! the landing: what they wrote is not in title memory yet, and what they
//! will put there must not stand over this copy's bytes. If a step of the
//! submission reads the destination on the CPU, it waits for them instead
//! ([`Placed::waits`]).
//!
//! Copies to memory that has no host copy yet are done as before: nothing on
//! the card has read or written it. So are those of more than 8 MiB out of
//! memory shaders do not write (streaming).

use super::*;
use crate::shadow::Shadow;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPIES_IN_PLACE").is_none_or(|v| v != "0"))
}

/// The most bytes copied out of memory shaders do not write.
const MOST: usize = 8 << 20;

/// Since the last frame-rate line: copies at their place, their bytes, those
/// out of a host copy, and texture copies out of one.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the CPU does at submission for a copy at its place in a list.
pub(super) struct Placed {
    pub(super) dst: usize,
    pub(super) src: usize,
    pub(super) len: usize,
    /// The destination's host copy.
    pub(super) shadow: std::sync::Arc<Shadow>,
    /// Upload memory the list copies from, to be given the source's bytes.
    from: Option<usize>,
}

impl Placed {
    /// Whether the list copies from upload memory that takes the source's
    /// bytes on the CPU at submission (not out of a host copy shaders write).
    pub(super) fn source_taken(&self) -> bool {
        self.from.is_some()
    }

    /// Whether flights that write `written` are waited for.
    pub(super) fn waits(&self, written: &[(usize, usize)]) -> Waits {
        let source = touches(written, self.src, self.src + self.len);
        if source && self.from.is_some() {
            return Waits::Yes;
        }
        match source || touches(written, self.dst, self.dst + self.len) {
            true => Waits::ForReaders,
            false => Waits::No,
        }
    }

    /// At submission, in the order of the steps: the list's upload memory
    /// takes the source's bytes and, if `free` (no flight in the air may write
    /// source or destination), title memory at the destination does. Gives
    /// the bytes if it took them.
    pub(super) fn prepare(&self, free: bool) -> Option<Vec<u8>> {
        if !free && self.from.is_none() {
            return None;
        }
        let mut bytes = vec![0u8; self.len];
        // (What is not there reads as zeros, as any copy's source.)
        copy_mapped(bytes.as_mut_ptr(), self.src as *const u8, self.len, false);
        if let Some(to) = self.from {
            // SAFETY: the list's own upload memory of that many bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to as *mut u8, self.len) };
        }
        if !free {
            return None;
        }
        copy_mapped(self.dst as *mut u8, bytes.as_ptr(), self.len, true);
        crate::watch::wrote(self.dst, self.len);
        // Title memory that is not all there was left alone.
        let mut there = vec![0u8; self.len];
        (read_into(self.dst as *const u8, &mut there) && there == bytes).then_some(bytes)
    }
}

/// Whether a copy waits for flights before its submission is prepared: not;
/// yes, as it takes a source on the CPU that they may write; or only if
/// another step of the submission reads its destination on the CPU.
pub(super) enum Waits {
    No,
    ForReaders,
    Yes,
}

/// Whether a step of `runs` reads one of `ranges` on the CPU.
pub(super) fn read_by(runs: &[&HostList], mut ranges: Vec<(usize, usize)>) -> bool {
    join_ranges(&mut ranges, []);
    runs.iter().any(|list| {
        list.deferred().copies.iter().any(|step| match step {
            &Step::Copy(_, src, len) | &Step::Fill(_, src, len, _) => touches(&ranges, src, src + len),
            Step::Texture(staging) => {
                let (at, len) = staging.memory();
                touches(&ranges, at, at + len)
            }
            &Step::Plane((at, len), _) => touches(&ranges, at, at.saturating_add(len)),
            Step::Host(_, (from, to)) => touches(&ranges, *from, *to),
            Step::Placed(p) => p.from.is_some() && touches(&ranges, p.src, p.src + p.len),
            _ => false,
        })
    })
}

/// What shaders and copies recorded so far wrote into `buffer` is done, and
/// seen by a copy that reads it next: a buffer barrier on it alone where
/// enhanced barriers are supported, else [`wait_for_all`].
///
/// # Safety
/// An open list; a live buffer.
unsafe fn writes_seen_by_copy(host: &Host, list: &ID3D12GraphicsCommandList, buffer: &ID3D12Resource) {
    // SAFETY: the caller's.
    unsafe {
        if enhanced(host) && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>() {
            let barrier = [D3D12_BUFFER_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING | D3D12_BARRIER_SYNC_COPY,
                SyncAfter: D3D12_BARRIER_SYNC_COPY,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_COPY_DEST,
                AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                // A borrowed pointer; the barrier never releases it.
                pResource: std::mem::transmute_copy(buffer),
                Offset: 0,
                Size: u64::MAX,
            }];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pBufferBarriers: barrier.as_ptr(),
                },
            }]);
            return;
        }
        wait_for_all(host, list);
    }
}

/// Whether the device takes enhanced barriers.
fn enhanced(host: &Host) -> bool {
    static ENHANCED: OnceLock<bool> = OnceLock::new();
    *ENHANCED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    })
}

/// Everything recorded so far is done, and seen, before what follows.
///
/// # Safety
/// An open list.
unsafe fn wait_for_all(host: &Host, list: &ID3D12GraphicsCommandList) {
    static ENHANCED: OnceLock<bool> = OnceLock::new();
    let enhanced = *ENHANCED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    });
    // SAFETY: the caller's.
    unsafe {
        if enhanced && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>() {
            let all = [D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            }];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: all.as_ptr(),
                },
            }]);
            return;
        }
        let alias = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    pResourceAfter: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        let uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        list.ResourceBarrier(&[alias, uav]);
    }
}

/// `VICTORY_FILL_AT_PLACE` (off by default): `1` on, `verify` (or `2`) on and
/// checked. A fill of upload memory (a constant buffer of a descriptor table,
/// a root constant buffer, or a buffer a texture copies from) whose bytes a
/// copy at its place earlier in the same list writes is done by the card at
/// the fill's place instead: the list copies those bytes out of the copy's
/// destination host copy into a buffer of ours there, and the view names that
/// buffer. No fill is left for the CPU at submission.
///
/// Why: with full ray tracing, about one such fill a frame (400 bytes of the
/// title's ring of constants in the 174 MB heap; 32 and 208 bytes elsewhere)
/// stood behind its copy in the list. Card steps cannot do it in front of the
/// submission (`card_steps::BEHIND_PLACED`), `card_steps::cut_for` cuts only
/// between lists, so the submission waited for every flight to land: the
/// whole card queue when the card was behind (GPU wait tracked that settle
/// with r = 0.97 over 73 runs; 75-143 ms frames against ~60;
/// results\full-rt-30fps-push.md, results\lever1-same-list-fill-design.md).
///
/// Why it is the value the CPU fill read after that wait: the copy at its
/// place writes all of the fill's bytes of its host copy on the card, then
/// every write recorded before is waited for ([`wait_for_all`]); this copy
/// reads those bytes at the fill's place, after another wait. Nothing the
/// CPU does at submission between the two writes them (a title copy, a step
/// of ours or another copy at its place over them stops it, and the fill is
/// left to the CPU as before). Shader writes declared between them are taken:
/// on the card the fill now reads what they wrote, as the console's draw
/// would. What it does not need: title memory, the write watch, the refresh
/// memo, the relay or GPU_RO_SKIP's map to be right (FILL_FORWARD read title
/// memory at the copy's source and was wrong for 210 of 636 fills there).
pub(super) fn fill_at_place_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("VICTORY_FILL_AT_PLACE").ok().as_deref().map(str::trim) {
            Some("1") => 1,
            Some("2" | "verify") => 2,
            _ => 0,
        };
        if mode > 0 {
            tracing::info!(mode, "fills behind a copy at its place in their list are done on the card there (VICTORY_FILL_AT_PLACE)");
        }
        mode
    })
}

/// What a fill done at its place was for (the stats' places).
pub(crate) const FILL_TABLE: usize = 0;
pub(crate) const FILL_ROOT: usize = 1;
pub(crate) const FILL_TEXTURE: usize = 2;

/// Since the last frame-rate line: fills done at their place (for a table's
/// constant buffer, a root constant buffer, a texture copy's source), their
/// bytes, those of them with shader writes declared between, and fills
/// behind a copy at their place left to the CPU (part of them written by the
/// copy; written on the CPU between).
pub(super) static AT_PLACE: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// Since the start (`VICTORY_FILL_AT_PLACE=verify`): fills whose bytes on the
/// card were what title memory held once landed, those that were not, the
/// same two for fills whose bytes the list wrote again behind them, and
/// those not readable.
pub(super) static CHECKED: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// A step of a list as [`cover`] sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// A copy at its place: destination, bytes.
    Placed(usize, usize),
    /// A title copy done on the CPU: destination, bytes.
    Copy(usize, usize),
    /// Shaders are declared to write: address, bytes.
    GpuWrite(usize, usize),
    /// A step of ours (writes anything).
    Run,
    /// Reads only, or writes host memory only.
    Other,
}

impl Seen {
    fn of(step: &Step) -> Self {
        match step {
            Step::Placed(p) => Self::Placed(p.dst, p.len),
            &Step::Copy(dst, _, len) => Self::Copy(dst, len),
            &Step::GpuWrite(_, at, len) => Self::GpuWrite(at, len),
            Step::Run(_) => Self::Run,
            _ => Self::Other,
        }
    }

    /// Whether it writes any of `[from, to)`.
    fn writes(&self, from: usize, to: usize) -> bool {
        match *self {
            Self::Placed(at, n) | Self::Copy(at, n) | Self::GpuWrite(at, n) => at < to && from < at.saturating_add(n),
            Self::Run => true,
            Self::Other => false,
        }
    }
}

/// Of `steps` (the list's, from some place to its end): the last copy at its
/// place that writes any of `[src, src + len)`, if it writes all of it and
/// nothing behind it writes it on the CPU; with whether shaders are declared
/// to write some of it behind that copy. Or why not.
fn cover(steps: &[Seen], src: usize, len: usize) -> Result<(usize, bool), &'static str> {
    let (from, to) = (src, src.saturating_add(len));
    let mut under_gpu = false;
    for (i, s) in steps.iter().enumerate().rev() {
        match *s {
            Seen::Placed(dst, n) if s.writes(from, to) => {
                return if dst <= from && to <= dst.saturating_add(n) {
                    Ok((i, under_gpu))
                } else {
                    Err("a copy at its place writes part of it")
                };
            }
            Seen::Copy(..) if s.writes(from, to) => return Err("a title copy on the CPU writes it behind the copy at its place"),
            Seen::GpuWrite(..) if s.writes(from, to) => under_gpu = true,
            Seen::Run => return Err("a step of ours runs behind the copy at its place"),
            _ => {}
        }
    }
    Err("no copy at its place writes it")
}

/// The bytes of a buffer of [`AtPlace`] memory, cut into slices for the fills
/// done at their place in one list.
const SLAB: u64 = 64 << 10;

/// Buffers of [`SLAB`] bytes given back by lists that were reset, for the next
/// list's fills (card memory; read-back memory), at most [`POOLED`] each.
static CARD_POOL: Mutex<Vec<ID3D12Resource>> = Mutex::new(Vec::new());
static BACK_POOL: Mutex<Vec<ID3D12Resource>> = Mutex::new(Vec::new());
const POOLED: usize = 64;

/// Since the last frame-rate line: buffers of [`SLAB`] bytes made, and taken
/// from the pools, for fills done at their place.
pub(super) static SLABS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Where `len` bytes go in a buffer of [`SLAB`] bytes of which `used` are
/// taken (`None`: no buffer yet), on `align`: (a new buffer is needed, the
/// offset). More than [`SLAB`] bytes get a buffer of their own (`None`).
fn slice(used: Option<u64>, len: u64, align: u64) -> Option<(bool, u64)> {
    let len = len.max(1);
    if len > SLAB {
        return None;
    }
    Some(match used.map(|u| u.next_multiple_of(align)) {
        Some(at) if at + len <= SLAB => (false, at),
        _ => (true, 0),
    })
}

/// One kind of memory of [`AtPlace`]: the buffers this list took, the last one
/// filling up.
#[derive(Default)]
struct Lane {
    /// Of [`SLAB`] bytes, the last one in use.
    buffers: Vec<ID3D12Resource>,
    /// Bigger ones, one fill each (not pooled).
    big: Vec<ID3D12Resource>,
    /// Bytes taken of the last of `buffers`.
    used: u64,
    /// The state the list's commands leave the last of `buffers` in so far
    /// (`None`: not used by the list yet, so common).
    state: Option<D3D12_RESOURCE_STATES>,
}

impl Lane {
    /// `len` bytes on `align`: (buffer, offset, its state so far), taking a
    /// buffer from `pool` or making one with `make` when the last is full.
    fn take(
        &mut self,
        len: u64,
        align: u64,
        pool: &Mutex<Vec<ID3D12Resource>>,
        make: impl Fn(u64) -> Option<ID3D12Resource>,
    ) -> Option<(ID3D12Resource, u64, Option<D3D12_RESOURCE_STATES>)> {
        let Some((new, at)) = slice((!self.buffers.is_empty()).then_some(self.used), len, align) else {
            let buffer = make(len.next_multiple_of(SLAB))?;
            self.big.push(buffer.clone());
            return Some((buffer, 0, None));
        };
        if new {
            let pooled = pool.lock().unwrap_or_else(|e| e.into_inner()).pop();
            SLABS[usize::from(pooled.is_some())].fetch_add(1, Ordering::Relaxed);
            let buffer = match pooled {
                Some(buffer) => buffer,
                None => make(SLAB)?,
            };
            self.buffers.push(buffer);
            self.state = None;
        }
        self.used = at + len;
        let buffer = self.buffers.last()?.clone();
        Some((buffer, at, self.state))
    }

    fn give_back(&mut self, pool: &Mutex<Vec<ID3D12Resource>>) {
        let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
        for buffer in self.buffers.drain(..) {
            if pool.len() < POOLED {
                pool.push(buffer);
            }
        }
    }
}

/// The card memory a list's fills done at their place are copied into
/// (`VICTORY_FILL_AT_PLACE`), and with `verify` its read-back memory: buffers
/// of [`SLAB`] bytes cut into slices, one filling up after another, held by the
/// list's [`Deferred`] and given back to the pools when that goes
/// (`HostList::reset`: every submission of the list has run, as for its scratch
/// memory), so no slice is written while a list that reads it may run.
#[derive(Default)]
pub(super) struct AtPlace {
    card: Lane,
    back: Lane,
}

impl AtPlace {
    /// `len` bytes of card memory on `align`: (buffer, offset, the state the
    /// list's commands leave the buffer in so far; `None`: common).
    fn card(&mut self, host: &Host, len: u64, align: u64) -> Option<(ID3D12Resource, u64, Option<D3D12_RESOURCE_STATES>)> {
        self.card.take(len, align, &CARD_POOL, |size| {
            let buffer = host.uav_buffer(size)?;
            name(&buffer, || "fills done at their place".into());
            Some(buffer)
        })
    }

    /// `len` bytes of read-back memory (always in the copy-destination state).
    fn back(&mut self, host: &Host, len: u64) -> Option<(ID3D12Resource, u64)> {
        self.back.take(len, 256, &BACK_POOL, |size| host.read_back_buffer(size)).map(|(b, at, _)| (b, at))
    }

    /// The list's commands now leave `buffer` in `state` (if it is the last
    /// card buffer: a big one is used once).
    fn read_as(&mut self, buffer: &ID3D12Resource, state: D3D12_RESOURCE_STATES) {
        if self.card.buffers.last().is_some_and(|b| b.as_raw() == buffer.as_raw()) {
            self.card.state = Some(state);
        }
    }
}

impl Drop for AtPlace {
    fn drop(&mut self) {
        self.card.give_back(&CARD_POOL);
        self.back.give_back(&BACK_POOL);
    }
}

/// A fill done at its place, to be compared once its list has landed
/// (`VICTORY_FILL_AT_PLACE=verify`).
pub(super) struct FillCheck {
    /// A read-back buffer the list copied the fill's bytes into, and where.
    back: ID3D12Resource,
    back_at: u64,
    src: usize,
    len: usize,
    /// The copy at its place: destination, source, bytes.
    copy: (usize, usize, usize),
    /// The list's steps before it ([`Deferred::copies`]): those from here on
    /// are behind it.
    at: usize,
    /// Shader writes declared between the copy and the fill.
    under_gpu: bool,
    kind: usize,
    frame: u64,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().take(32).map(|b| format!("{b:02x}")).collect()
}

/// After `list` has run, and what its flight's shaders wrote is in title
/// memory (the read-backs' place in the landing): each fill it did at its
/// place (`VICTORY_FILL_AT_PLACE=verify`) is compared with title memory at the
/// fill's source, which holds what the card made of the copy now. A fill whose
/// bytes the list writes again behind it is counted apart.
pub(super) fn check_fills(list: &HostList) {
    let (checks, again): (Vec<FillCheck>, Vec<bool>) = {
        let mut deferred = list.deferred();
        if deferred.fill_checks.is_empty() {
            return;
        }
        let checks = std::mem::take(&mut deferred.fill_checks);
        let again = checks
            .iter()
            .map(|c| {
                deferred.copies[c.at.min(deferred.copies.len())..]
                    .iter()
                    .any(|s| Seen::of(s).writes(c.src, c.src + c.len))
            })
            .collect();
        (checks, again)
    };
    for (c, again) in checks.iter().zip(again) {
        let mut gave = vec![0u8; c.len];
        let mut data = std::ptr::null_mut();
        // SAFETY: a read-back buffer of ours with `len` bytes at `back_at`,
        // written by the list that has run.
        let read = unsafe {
            let read = c.back.Map(0, None, Some(&mut data)).is_ok() && !data.is_null();
            if read {
                std::ptr::copy_nonoverlapping(data.cast::<u8>().add(c.back_at as usize), gave.as_mut_ptr(), c.len);
                c.back.Unmap(0, None);
            }
            read
        };
        let mut wanted = vec![0u8; c.len];
        if !read || !read_into(c.src as *const u8, &mut wanted) {
            CHECKED[4].fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let same = gave == wanted;
        let k = usize::from(!same) + if again { 2 } else { 0 };
        let n = CHECKED[k].fetch_add(1, Ordering::Relaxed) + 1;
        if (!same && !again && (n <= 64 || n.is_power_of_two())) || n.is_power_of_two() && n <= 4 {
            let first = gave.iter().zip(&wanted).position(|(a, b)| a != b).unwrap_or(0);
            tracing::info!(
                same,
                written_again_behind = again,
                n,
                frame = c.frame,
                kind = c.kind,
                src = format_args!("{:#x}", c.src),
                len = c.len,
                copy_dst = format_args!("{:#x}", c.copy.0),
                copy_src = format_args!("{:#x}", c.copy.1),
                copy_len = c.copy.2,
                under_gpu_writes = c.under_gpu,
                differ = gave.iter().zip(&wanted).filter(|(a, b)| a != b).count(),
                first,
                gave = hex(&gave[first.min(c.len)..]),
                wanted = hex(&wanted[first.min(c.len)..]),
                "a fill done at its place, checked once landed (VICTORY_FILL_AT_PLACE=verify)"
            );
        }
    }
}

/// For the frame-rate line.
pub(super) fn log_fills(frames: f64) {
    let mode = fill_at_place_mode();
    if mode == 0 {
        return;
    }
    let d: Vec<f64> = AT_PLACE.iter().map(|d| d.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let c: Vec<u64> = CHECKED.iter().map(|c| c.load(Ordering::Relaxed)).collect();
    let s: Vec<f64> = SLABS.iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "fills done at their place on the card, per frame (VICTORY_FILL_AT_PLACE={mode}): {:.2} table constants, {:.2} root \
         constants, {:.2} texture sources, {:.1} KB, {:.2} with shader writes between, into {:.2} buffers of 64 KiB made and \
         {:.2} taken from the pool; left to the CPU {:.2} (part written by the copy), {:.2} (written on the CPU between); \
         checked since the start: {} same, {} not, {} same and {} not written again behind them, {} not readable",
        d[0],
        d[1],
        d[2],
        d[3] / 1024.0,
        d[4],
        s[0],
        s[1],
        d[5],
        d[6],
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
    );
}

/// The host copy of `[src, src + len)` if shaders write it: what it holds at
/// a place in a list is not what title memory holds at submission.
fn shaders_own(src: usize, len: usize) -> Option<std::sync::Arc<Shadow>> {
    crate::shadow::peek(src as u64, len as u64).filter(|s| s.written() && !s.in_place())
}

impl HostList {
    /// Copies `len` bytes of title memory at `src` to `dst`, at this place of
    /// the list (see the file). `false` if it is to be done at submission.
    pub(crate) fn place_copy(&self, dst: usize, src: usize, len: usize) -> bool {
        if !on() {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        let Some(to) = crate::shadow::peek(dst as u64, len as u64).filter(|s| !s.in_place()) else {
            return false;
        };
        let own = shaders_own(src, len);
        let scratch = match &own {
            Some(_) => None,
            None if len <= MOST => match self.scratch_at(len as u64) {
                Some(scratch) => Some(scratch),
                None => return false,
            },
            None => return false,
        };
        let at = to.offset(dst as u64);
        // What the title's CPU wrote around and under it so far goes first.
        to.refresh(self, dst as u64, len as u64);
        // SAFETY (both): an open list; live buffers (the list holds the
        // copies and its scratch memory), ranges inside them.
        unsafe { wait_for_all(host, &self.list) };
        match (&own, &scratch) {
            (Some(from), _) => {
                from.refresh(self, src as u64, len as u64);
                let offset = from.offset(src as u64);
                if from.buffer.as_raw() == to.buffer.as_raw() {
                    let Some(between) = self.between(host, len as u64) else {
                        return false;
                    };
                    unsafe {
                        self.list.CopyBufferRegion(&between, 0, &from.buffer, offset, len as u64);
                        self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                        wait_for_all(host, &self.list);
                        self.list.CopyBufferRegion(&to.buffer, at, &between, 0, len as u64);
                    }
                } else {
                    unsafe { self.list.CopyBufferRegion(&to.buffer, at, &from.buffer, offset, len as u64) };
                }
                STATS[2].fetch_add(1, Ordering::Relaxed);
            }
            (None, Some((from, offset, _))) => unsafe {
                self.list.CopyBufferRegion(&to.buffer, at, from, *offset, len as u64);
            },
            (None, None) => return false,
        }
        unsafe { wait_for_all(host, &self.list) };
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(len as u64, Ordering::Relaxed);
        to.gpu_writes(self, dst as u64, len as u64);
        // A copy on the card, not a shader: no mark tells of it, so the copy
        // it went into is always hashed (`crate::marks`; the checker found
        // these unmarked, run b197dd6).
        crate::marks::root_writes(to.id());
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Placed(Placed {
            dst,
            src,
            len,
            shadow: to,
            from: scratch.map(|s| s.2 as usize),
        }));
        // (For `fill_at_place`: where the list's copies at their place are.)
        let at = deferred.copies.len() - 1;
        deferred.placed.push(at);
        deferred.title_written();
        self.changed_something();
        true
    }

    /// For a copy of `[src, src + len)` into a texture: a buffer (readable by
    /// copies) that holds what shaders wrote there, at this place of the list.
    /// `None` where shaders do not write it.
    pub(crate) fn place_source(&self, src: usize, len: usize) -> Option<ID3D12Resource> {
        if !on() {
            return None;
        }
        let host = host()?;
        let from = shaders_own(src, len)?;
        let between = self.between(host, len as u64)?;
        from.refresh(self, src as u64, len as u64);
        STATS[3].fetch_add(1, Ordering::Relaxed);
        // SAFETY: an open list; live buffers, ranges inside them.
        unsafe {
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&between, 0, &from.buffer, from.offset(src as u64), len as u64);
            self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            wait_for_all(host, &self.list);
        }
        Some(between)
    }

    /// `VICTORY_FILL_AT_PLACE` (see [`fill_at_place_mode`]): if a copy at its
    /// place earlier in this list writes all of `[src, src + len)`, a buffer on
    /// the card that holds those bytes as of this place of the list (copied
    /// here out of the copy's destination host copy), left in `readable`, and
    /// its address. `None`: off, or not such a fill (the caller fills on the
    /// CPU at submission as before). `kind`: [`FILL_TABLE`], [`FILL_ROOT`] or
    /// [`FILL_TEXTURE`], for the counts.
    /// Gives (buffer, offset of the bytes in it, their GPU address).
    pub(crate) fn fill_at_place(
        &self,
        src: usize,
        len: usize,
        readable: D3D12_RESOURCE_STATES,
        kind: usize,
    ) -> Option<(ID3D12Resource, u64, u64)> {
        let mode = fill_at_place_mode();
        if mode == 0 || len == 0 || !on() {
            return None;
        }
        let (shadow, copy, under_gpu) = {
            let deferred = self.deferred();
            // (Most lists have no copy at their place; those that do, a few.)
            let &p = deferred.placed.iter().rev().find(|&&i| {
                matches!(&deferred.copies[i], Step::Placed(c) if c.dst < src + len && src < c.dst + c.len)
            })?;
            let seen: Vec<Seen> = deferred.copies[p..].iter().map(Seen::of).collect();
            let under_gpu = match cover(&seen, src, len) {
                Ok((0, under_gpu)) => under_gpu,
                Ok(_) => return None,
                Err(why) => {
                    AT_PLACE[if why == "a copy at its place writes part of it" { 5 } else { 6 }].fetch_add(1, Ordering::Relaxed);
                    return None;
                }
            };
            let Step::Placed(c) = &deferred.copies[p] else {
                return None;
            };
            (c.shadow.clone(), (c.dst, c.src, c.len), under_gpu)
        };
        let host = host()?;
        // A slice of the list's card memory for these fills (and of its
        // read-back memory, checked): no buffer made for each fill.
        let mut deferred = self.deferred();
        // (A texture copy's placed footprint starts on 512 bytes, a constant
        // buffer on 256.)
        let align = if kind == FILL_TEXTURE { 512 } else { 256 };
        let (between, at, was) = deferred.at_place.card(host, len as u64, align)?;
        let back = if mode == 2 { deferred.at_place.back(host, len as u64) } else { None };
        // What the list's commands read it as: constants and copies' sources
        // alike, so one state serves every slice of the buffer. (`readable`
        // is one of the two.)
        let read = D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_COPY_SOURCE;
        debug_assert!(read.0 & readable.0 == readable.0);
        // SAFETY: an open list; live buffers (the list holds the host copy
        // through its copy at its place, and its `Deferred` holds `between` and
        // `back` until the list is reset), ranges inside them (the copy's
        // destination lies in its host copy; slices lie in their buffers).
        unsafe {
            // The copy at its place ended with a wait for everything recorded
            // before ([`HostList::place_copy`]), so its bytes are there for
            // this copy without another (a full wait here stood behind the
            // frame's ray tracing ten times a frame: +19 ms with the card
            // saturated, results\lever1-fill-at-place.md). Shader writes
            // declared over these bytes since: those are waited for, in this
            // host copy alone.
            if under_gpu {
                writes_seen_by_copy(host, &self.list, &shadow.buffer);
            }
            // Earlier readers of other slices of this buffer: its transition.
            // New to the list: common, and the copy promotes it.
            if let Some(was) = was {
                self.list.ResourceBarrier(&[transition(&between, was, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            self.list.CopyBufferRegion(&between, at, &shadow.buffer, shadow.offset(src as u64), len as u64);
            self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, read)]);
            if let Some((back, back_at)) = &back {
                self.list.CopyBufferRegion(back, *back_at, &between, at, len as u64);
            }
        }
        deferred.at_place.read_as(&between, read);
        if let Some((back, back_at)) = back {
            let at = deferred.copies.len();
            deferred.fill_checks.push(FillCheck {
                back,
                back_at,
                src,
                len,
                copy,
                at,
                under_gpu,
                kind,
                frame: crate::frame::current(),
            });
        }
        drop(deferred);
        AT_PLACE[kind.min(2)].fetch_add(1, Ordering::Relaxed);
        AT_PLACE[3].fetch_add(len as u64, Ordering::Relaxed);
        if under_gpu {
            AT_PLACE[4].fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: a live buffer.
        let gpu = unsafe { between.GetGPUVirtualAddress() } + at;
        Some((between, at, gpu))
    }

    /// A buffer on the card for this recording alone.
    fn between(&self, host: &Host, len: u64) -> Option<ID3D12Resource> {
        let buffer = host.uav_buffer(len.next_multiple_of(1 << 16))?;
        name(&buffer, || "bytes between copies".into());
        self.keep(&buffer);
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::{SLAB, Seen, cover, slice};

    /// Slices of the fills' card memory: on their alignment, a new buffer when
    /// the last is full or there is none, a buffer of its own past [`SLAB`].
    #[test]
    fn fills_are_cut_from_one_buffer_until_it_is_full() {
        assert_eq!(slice(None, 400, 256), Some((true, 0)));
        assert_eq!(slice(Some(400), 208, 256), Some((false, 512)));
        assert_eq!(slice(Some(720), 32, 512), Some((false, 1024)));
        assert_eq!(slice(Some(SLAB - 100), 64, 256), Some((true, 0)));
        assert_eq!(slice(Some(SLAB - 512), 256, 256), Some((false, SLAB - 512)));
        assert_eq!(slice(Some(0), SLAB, 256), Some((false, 0)));
        assert_eq!(slice(Some(0), SLAB + 1, 256), None);
    }

    /// A fill wholly inside the last copy at its place over it is done at its
    /// place; steps that only read, or write elsewhere, do not stop it.
    #[test]
    fn a_fill_inside_a_copy_at_its_place_is_covered() {
        let steps = [
            Seen::Placed(0x1000, 0x200),
            Seen::Other,
            Seen::Copy(0x5000, 0x10),
            Seen::GpuWrite(0x9000, 0x100),
            Seen::Other,
        ];
        assert_eq!(cover(&steps, 0x1010, 0x190), Ok((0, false)));
        assert_eq!(cover(&steps, 0x1000, 0x200), Ok((0, false)));
    }

    /// Shader writes declared over it between the copy and the fill are
    /// taken (the card reads what they wrote), and said.
    #[test]
    fn shader_writes_between_are_taken_and_said() {
        let steps = [Seen::Placed(0x1000, 0x200), Seen::GpuWrite(0, usize::MAX / 2)];
        assert_eq!(cover(&steps, 0x1010, 0x20), Ok((0, true)));
    }

    /// Left to the CPU: a copy at its place that writes only part of it, a
    /// title copy on the CPU over it behind the copy, a step of ours, or no
    /// copy at all.
    #[test]
    fn what_is_left_to_the_cpu() {
        assert!(cover(&[Seen::Placed(0x1000, 0x20)], 0x1010, 0x20).is_err());
        assert!(cover(&[Seen::Placed(0x1000, 0x200), Seen::Copy(0x1100, 4)], 0x1000, 0x200).is_err());
        assert!(cover(&[Seen::Placed(0x1000, 0x200), Seen::Run], 0x1000, 0x10).is_err());
        assert!(cover(&[Seen::Other, Seen::Copy(0, 4)], 0x1000, 0x10).is_err());
        // A title copy elsewhere behind it does not count.
        assert!(cover(&[Seen::Placed(0x1000, 0x200), Seen::Copy(0x2000, 4)], 0x1000, 0x10).is_ok());
    }

    /// Of two copies at their place over it, the later one counts: all of it
    /// in the later one is covered, part of it is not.
    #[test]
    fn the_last_copy_over_it_counts() {
        let whole = [Seen::Placed(0x1000, 0x200), Seen::Other, Seen::Placed(0x1000, 0x40)];
        assert_eq!(cover(&whole, 0x1000, 0x40), Ok((2, false)));
        assert!(cover(&whole, 0x1000, 0x80).is_err(), "the later copy writes only part of it");
    }

    /// What copies with two sides cost to make (ignored: a measurement for
    /// `VICTORY_CARD_ALL`): buffers of 64 KiB on the card and in the PC's
    /// memory.
    #[test]
    #[ignore]
    fn small_buffers_cost() {
        let Some(host) = super::host() else {
            return;
        };
        const N: usize = 1000;
        let used = || host.video_memory().map_or(0, |m| m[1] >> 20);
        let before = used();
        let t = std::time::Instant::now();
        let card: Vec<_> = (0..N).map(|_| host.uav_buffer(1 << 16)).collect();
        let card_us = t.elapsed().as_micros() as f64 / N as f64;
        let after = used();
        let t = std::time::Instant::now();
        let pc: Vec<_> = (0..N).map(|_| host.shared_buffer(1 << 16)).collect();
        let pc_us = t.elapsed().as_micros() as f64 / N as f64;
        println!(
            "{N} buffers of 64 KiB: on the card {card_us:.0} us each, {} MB of its memory; in the PC's memory {pc_us:.0} us each",
            after.saturating_sub(before)
        );
        drop((card, pc));
    }
}
