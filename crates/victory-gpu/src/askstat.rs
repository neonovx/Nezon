//! Lever #2 D2/D3 counters (diagnostics builds only; no behaviour change).
//!
//! Splits the submission's write-watch asking by kind, size and cost, so the
//! question "is a `GetWriteWatch` call slow per call or per byte?" has an
//! answer (results\lever2-write-watch-design.md, section 2). One log line per
//! frame-rate line: "lever2 D2 askings per frame: ...".

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// Who made a kernel asking ([`kind`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A joined run of the submission's one asking (`ask_run`, first try).
    Run = 0,
    /// A half of a run whose asking failed (`ask_run` again).
    Half = 1,
    /// A range of the submission's asking that lies alone (`ask_rest`).
    Alone = 2,
    /// `writes` asked the kernel while the submission's asking stood: a
    /// flush span it did not hold.
    NotHeld = 3,
    /// Anything else (`writes` with no asking standing, the reservation way,
    /// tracked ranges, early askings).
    Other = 4,
}
const KINDS: usize = 5;
const KIND_NAMES: [&str; KINDS] = ["runs", "halves", "alone", "flush spans not held", "other"];

thread_local! {
    static KIND: std::cell::Cell<Kind> = const { std::cell::Cell::new(Kind::Other) };
}

/// Sets this thread's kind of asking until the returned guard drops.
pub(crate) fn kind(k: Kind) -> KindGuard {
    KindGuard(KIND.with(|c| c.replace(k)))
}

pub(crate) struct KindGuard(Kind);

impl Drop for KindGuard {
    fn drop(&mut self) {
        KIND.with(|c| c.set(self.0));
    }
}

/// This thread's kind of asking now.
pub(crate) fn current() -> Kind {
    KIND.with(std::cell::Cell::get)
}

/// Per kind: calls, refused calls, nanoseconds, bytes asked, 4 KiB pages found.
static BY_KIND: [[AtomicU64; 5]; KINDS] = [const { [const { AtomicU64::new(0) }; 5] }; KINDS];

/// Size buckets of a call: < 1 MiB, 1-8, 8-64, 64-512, >= 512 MiB.
const BUCKETS: usize = 5;
const BUCKET_NAMES: [&str; BUCKETS] = ["<1M", "1-8M", "8-64M", "64-512M", ">=512M"];
/// Per bucket: calls, nanoseconds, bytes.
static BY_SIZE: [[AtomicU64; 3]; BUCKETS] = [const { [const { AtomicU64::new(0) }; 3] }; BUCKETS];

fn bucket(bytes: usize) -> usize {
    match bytes >> 20 {
        0 => 0,
        1..8 => 1,
        8..64 => 2,
        64..512 => 3,
        _ => 4,
    }
}

/// Protection changes in progress now, and how many have begun.
static PROTECTING: AtomicU32 = AtomicU32::new(0);
static PROTECT_BEGUN: AtomicU64 = AtomicU64::new(0);

/// Marks a protection change (`VirtualProtect` on title memory) in progress.
pub(crate) fn protecting() -> Protecting {
    PROTECTING.fetch_add(1, Relaxed);
    PROTECT_BEGUN.fetch_add(1, Relaxed);
    Protecting
}

pub(crate) struct Protecting;

impl Drop for Protecting {
    fn drop(&mut self) {
        PROTECTING.fetch_sub(1, Relaxed);
    }
}

/// Taken at a kernel asking's start ([`call_began`] -> [`call_ended`]).
pub(crate) struct Call {
    began: std::time::Instant,
    busy: bool,
    begun: u64,
}

pub(crate) fn call_began() -> Call {
    Call {
        busy: PROTECTING.load(Relaxed) != 0,
        begun: PROTECT_BEGUN.load(Relaxed),
        began: std::time::Instant::now(),
    }
}

/// Calls that overlapped a protection change: calls, nanoseconds; the rest:
/// calls, nanoseconds.
static OVERLAP: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A kernel asking over `bytes` ended; `found`: 4 KiB pages found written
/// (`None`: refused).
pub(crate) fn call_ended(call: Call, bytes: usize, found: Option<usize>) {
    let ns = call.began.elapsed().as_nanos() as u64;
    let k = &BY_KIND[current() as usize];
    k[0].fetch_add(1, Relaxed);
    k[1].fetch_add(u64::from(found.is_none()), Relaxed);
    k[2].fetch_add(ns, Relaxed);
    k[3].fetch_add(bytes as u64, Relaxed);
    k[4].fetch_add(found.unwrap_or(0) as u64, Relaxed);
    let s = &BY_SIZE[bucket(bytes)];
    s[0].fetch_add(1, Relaxed);
    s[1].fetch_add(ns, Relaxed);
    s[2].fetch_add(bytes as u64, Relaxed);
    let overlapped = call.busy || PROTECTING.load(Relaxed) != 0 || PROTECT_BEGUN.load(Relaxed) != call.begun;
    let o = if overlapped { 0 } else { 2 };
    OVERLAP[o].fetch_add(1, Relaxed);
    OVERLAP[o + 1].fetch_add(ns, Relaxed);
}

/// Per submission's one asking: submissions, bytes refreshed (exact ranges
/// joined per copy), bytes of the per-copy min..max spans, bytes asked (what
/// the joined askings covered, refused or not).
static SUBMISSION: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The host's span gathering for one submission: `refreshed` and `spans`
/// in bytes, summed over the copies.
pub(crate) fn gathered(refreshed: u64, spans: u64) {
    SUBMISSION[0].fetch_add(1, Relaxed);
    SUBMISSION[1].fetch_add(refreshed, Relaxed);
    SUBMISSION[2].fetch_add(spans, Relaxed);
}

/// The submission's asking covered `bytes` in the kernel askings it made.
pub(crate) fn asked(bytes: u64) {
    SUBMISSION[3].fetch_add(bytes, Relaxed);
}

/// A copy in the asking since the last line: submissions, span bytes,
/// refreshed bytes, and (D3) its title range and kind.
#[derive(Default)]
struct CopySeen {
    n: u64,
    span: u64,
    refreshed: u64,
    start: usize,
    len: usize,
    kind: String,
}

/// Per copy (its number), since the last line.
static COPIES: Mutex<Option<std::collections::HashMap<u64, CopySeen>>> = Mutex::new(None);

/// Copy `id` was in a submission's asking with a span of `span` bytes, of
/// which its refreshes cover `refreshed`; `(start, len, kind)` describe it
/// (Lever #2 D3).
pub(crate) fn copy(id: u64, span: u64, refreshed: u64, (start, len, kind): (usize, usize, String)) {
    let mut all = COPIES.lock().unwrap_or_else(|e| e.into_inner());
    let e = all.get_or_insert_with(Default::default).entry(id).or_default();
    if e.n == 0 {
        (e.start, e.len, e.kind) = (start, len, kind);
    }
    e.n += 1;
    e.span += span;
    e.refreshed += refreshed;
}

/// D3: the 64 KiB pages kernel askings found written since the last line
/// (a page once per asking that found it).
static FOUND: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// A kernel asking found `pages` (64 KiB page, its written 4 KiB parts).
pub(crate) fn found_pages(pages: &[(usize, u16)]) {
    if pages.is_empty() {
        return;
    }
    FOUND.lock().unwrap_or_else(|e| e.into_inner()).extend(pages.iter().map(|p| p.0));
}

/// D3: refused kernel askings since the last line, by (first, last) page
/// and kind of asking: how many.
#[allow(clippy::type_complexity)]
static REFUSED: Mutex<Option<std::collections::HashMap<(usize, usize, u8), u64>>> = Mutex::new(None);

/// A kernel asking of `[first, last)` (by `watch::PAGE`) was refused.
pub(crate) fn refused(first: usize, last: usize) {
    let mut all = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    *all.get_or_insert_with(Default::default).entry((first, last, current() as u8)).or_default() += 1;
}

/// The `n` most frequent of `all`, most first (ties by range, so the line
/// is stable).
fn most_refused(all: std::collections::HashMap<(usize, usize, u8), u64>, n: usize) -> Vec<((usize, usize, u8), u64)> {
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    all.truncate(n);
    all
}

/// Exact ranges `(start, end)` joined where they touch or overlap, in bytes.
pub(crate) fn joined_bytes(ranges: &mut [(usize, usize)]) -> u64 {
    ranges.sort_unstable();
    let (mut sum, mut cur) = (0u64, None::<(usize, usize)>);
    for &(s, e) in ranges.iter() {
        match cur {
            Some((cs, ce)) if s <= ce => cur = Some((cs, ce.max(e))),
            Some((cs, ce)) => {
                sum += (ce - cs) as u64;
                cur = Some((s, e));
            }
            None => cur = Some((s, e)),
        }
    }
    if let Some((cs, ce)) = cur {
        sum += (ce - cs) as u64;
    }
    sum
}

fn take<const N: usize>(a: &[AtomicU64; N]) -> [u64; N] {
    std::array::from_fn(|i| a[i].swap(0, Relaxed))
}

/// The line, per frame (called with the preparing split's line).
pub(crate) fn line(frames: f64) {
    let pf = |n: u64| n as f64 / frames;
    let ms = |n: u64| n as f64 / 1e6 / frames;
    let mb = |n: u64| n as f64 / (1u64 << 20) as f64 / frames;
    let kinds: Vec<String> = (0..KINDS)
        .map(|i| {
            let [calls, refused, ns, bytes, found] = take(&BY_KIND[i]);
            format!(
                "{} {:.1} calls ({:.1} refused) {:.2} ms {:.0} MiB {:.0} pages",
                KIND_NAMES[i],
                pf(calls),
                pf(refused),
                ms(ns),
                mb(bytes),
                pf(found)
            )
        })
        .collect();
    let sizes: Vec<String> = (0..BUCKETS)
        .map(|i| {
            let [calls, ns, bytes] = take(&BY_SIZE[i]);
            let us_each = if calls == 0 { 0.0 } else { ns as f64 / 1e3 / calls as f64 };
            format!("{} {:.1} calls {:.1} us each {:.0} MiB", BUCKET_NAMES[i], pf(calls), us_each, mb(bytes))
        })
        .collect();
    let [oc, ons, rc, rns] = take(&OVERLAP);
    let each = |ns: u64, n: u64| if n == 0 { 0.0 } else { ns as f64 / 1e3 / n as f64 };
    let [subs, refreshed, spans, asked] = take(&SUBMISSION);
    let mut top: Vec<(u64, CopySeen)> =
        COPIES.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    top.sort_unstable_by_key(|(_, v)| std::cmp::Reverse(v.span));
    let mut found = std::mem::take(&mut *FOUND.lock().unwrap_or_else(|e| e.into_inner()));
    found.sort_unstable();
    const PAGE: usize = crate::watch::PAGE;
    let top: Vec<String> = top
        .iter()
        .take(10)
        .map(|(id, c)| {
            // D3: pages found written inside the copy, per asking of it.
            let (first, last) = (c.start / PAGE, (c.start + c.len).div_ceil(PAGE));
            let inside = found.partition_point(|&p| p < last) - found.partition_point(|&p| p < first);
            format!(
                "copy {id} at {:#x}+{:#x} ({}; {}): {:.1}x span {:.0} MiB refreshed {:.1} MiB, {:.1} pages of 64 KiB found written per asking",
                c.start,
                c.len,
                crate::watch::d3_class(c.start, c.start + c.len),
                c.kind,
                pf(c.n),
                mb(c.span),
                mb(c.refreshed),
                if c.n == 0 { 0.0 } else { inside as f64 / c.n as f64 }
            )
        })
        .collect();
    // D3: the refused askings, the most frequent, with what each end is.
    let refused_all = REFUSED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let refused_ranges = refused_all.len();
    let refused: Vec<String> = most_refused(refused_all, 5)
        .into_iter()
        .map(|((first, last, kind), n)| {
            format!(
                "{:#x}+{:#x} {} {:.1}x ({})",
                first * PAGE,
                (last - first) * PAGE,
                KIND_NAMES.get(usize::from(kind)).copied().unwrap_or("?"),
                pf(n),
                crate::watch::d3_ends(first, last)
            )
        })
        .collect();
    // (Under the host's target: the Play preset's VICTORY_LOG shows it.)
    tracing::info!(
        target: "victory_gpu::host",
        "lever2 D2 askings per frame (VICTORY lever2 counters): {:.1} submissions asking, refreshed {:.0} MiB, spans {:.0} MiB, \
         asked {:.0} MiB; by kind: {}; by size: {}; overlapping a protection change {:.1} calls {:.1} us each, not {:.1} calls \
         {:.1} us each; the most asked copies: {}; refused askings of {} ranges, the most frequent: {}",
        pf(subs),
        mb(refreshed),
        mb(spans),
        mb(asked),
        kinds.join("; "),
        sizes.join("; "),
        pf(oc),
        each(ons, oc),
        pf(rc),
        each(rns, rc),
        top.join("; "),
        refused_ranges,
        if refused.is_empty() { "none".to_string() } else { refused.join("; ") }
    );
    // D3: which ranges the 'alone' askings are.
    crate::watch::alone_line(frames);
    crate::adapt::line(frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_bytes_joins_overlaps_and_touches() {
        let mut r = [(10, 20), (15, 30), (30, 35), (50, 60)];
        assert_eq!(joined_bytes(&mut r), 35);
        assert_eq!(joined_bytes(&mut []), 0);
    }

    #[test]
    fn most_refused_takes_the_most_frequent_first() {
        let all: std::collections::HashMap<(usize, usize, u8), u64> =
            [((1, 2, 0), 3), ((5, 9, 1), 7), ((3, 4, 0), 3), ((8, 9, 2), 1)].into_iter().collect();
        let top = most_refused(all, 3);
        assert_eq!(top, vec![((5, 9, 1), 7), ((1, 2, 0), 3), ((3, 4, 0), 3)]);
        assert!(most_refused(Default::default(), 5).is_empty());
    }

    #[test]
    fn buckets_by_mib() {
        assert_eq!(bucket(0), 0);
        assert_eq!(bucket(1 << 20), 1);
        assert_eq!(bucket(8 << 20), 2);
        assert_eq!(bucket(511 << 20), 3);
        assert_eq!(bucket(1 << 30), 4);
    }
}
