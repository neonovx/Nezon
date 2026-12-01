//! A memo of refreshes known to copy nothing (`VICTORY_REFRESH_MEMO=1`; off
//! by default: an experiment), and the count of what the question costs
//! (diagnostics builds, on or off).
//!
//! Of a gameplay frame's 5,531 refreshes, 4,695 were known to copy nothing
//! (warm-cache run 93), and the refreshes took 13.5 ms of the submitting
//! thread, which bounds the frame. Each such answer
//! ([`crate::shadow::Shadow::nothing_new`]) takes up to four locks, the
//! journal's among them, and walks the copy's page table over the span:
//! some 44,000 pages for the 174 MB heap, about twelve times a frame.
//!
//! A copy keeps its last few "nothing new" answers, by span, with two
//! numbers taken before the answer was found: [`NEWS`], counted up after
//! anything that can make such an answer wrong for any copy (the journal
//! noted something; a block's "nothing written since" bit was cleared or
//! its "put in beside" bit set), and the copy's own, counted up when its
//! state changes (what it took and when; ranges shaders write; whether its
//! memory is watched). Both the same: the answer stands. A change counts
//! up after it is made and the numbers are read before the answer is
//! found, so a race costs an answer found again and never a stale one.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether the memo is used (`VICTORY_REFRESH_MEMO=1` or `2`).
pub(crate) fn on() -> bool {
    mode() > 0
}

/// `VICTORY_REFRESH_MEMO`: 0 off, 1 as above, 2 without [`NEWS`].
///
/// Way 2 (off by default): an answer stands while its parts' news and the
/// copy's number are the same, and the range is held now by the standing
/// asking or known by its blocks' bits (`crate::watch::covered`, the cheap
/// half of the long way, without the walk over the pages' notes). [`NEWS`]
/// changes at every flush (each asking ahead takes the journal alone), so
/// with way 1 an answer lived one flush at most: 276 of 7,445 a frame were
/// answered from the memo on the open-world save, while the 174 MB heap
/// alone cost ~4.4 ms a frame of walks, twelve times in different flushes.
///
/// Why it is the same answer: the long way says nothing is new when the
/// range is held (bits or asking) and every page's last noted write is no
/// later than what the copy took. A page noted written counts up its part's
/// news; what the copy took (and its ranges, what shaders write in it,
/// whether it is watched) counts up its number. Both unchanged: the notes
/// and what was taken are as they were when the long way found nothing new;
/// held now: the same as the long way would find.
pub(crate) fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_REFRESH_MEMO").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

/// Counted up after anything that can turn any copy's "nothing new" into
/// "something new".
pub(crate) static NEWS: AtomicU64 = AtomicU64::new(1);

/// Something any copy's answer may rest on changed.
pub(crate) fn news() {
    NEWS.fetch_add(1, Ordering::Release);
}

/// Nezon: news by part of title memory, as the journal's parts are cut
/// (pieces of 1,024 pages of 64 KiB, every 64th piece in one part): a page
/// noted written, or a block's bits changed, is news for answers over its
/// part alone. With one number for all, the journal's notes (every asking)
/// changed it between any two refreshes and the memo never answered (0 of
/// 6,500 a frame on the open-world save).
static PART_NEWS: [AtomicU64; 1024] = [const { AtomicU64::new(1) }; 1024];

/// `VICTORY_MEMO_FINE=1` (off by default): 1,024 parts of pieces of 64 pages
/// (4 MiB) instead of 64 parts of pieces of 1,024 pages (64 MiB). With way 2
/// of the memo only ~1-2k of ~11k answers a frame were answered from it: a
/// note anywhere in a 64 MiB piece (or any piece 64 apart) made every answer
/// over it stale.
fn fine() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMO_FINE").is_some_and(|v| v == "1"))
}

/// The piece's shift and the number of parts.
fn cut() -> (usize, usize) {
    if fine() { (6, 1024) } else { (10, 64) }
}

fn part_of(page: usize) -> usize {
    let (shift, parts) = cut();
    (page >> shift) % parts
}

/// News for the part holding 64 KiB page `page`.
pub(crate) fn news_page(page: usize) {
    PART_NEWS[part_of(page)].fetch_add(1, Ordering::Release);
}

/// The news of the parts holding `[at, at + len)`, summed (their numbers only
/// grow, so a change of any changes the sum).
fn part_news(at: usize, len: usize) -> u64 {
    const PAGE: usize = 64 << 10;
    let (first, last) = (at / PAGE, (at + len.max(1)).div_ceil(PAGE));
    let (shift, parts) = cut();
    let (a, b) = (first >> shift, (last - 1) >> shift);
    if b - a + 1 >= parts {
        return PART_NEWS[..parts].iter().fold(0u64, |s, n| s.wrapping_add(n.load(Ordering::Acquire)));
    }
    // Each part once (pieces `parts` apart share one).
    let mut sum = 0u64;
    for piece in a..=b.min(a + parts - 1) {
        sum = sum.wrapping_add(PART_NEWS[piece % parts].load(Ordering::Acquire));
    }
    sum
}

/// Answers asked, answered from the memo, found "nothing new" the long way,
/// nanoseconds in the long way, pages walked the long way.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(crate) fn asked() {
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn hit() {
    COUNTS[1].fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn found(same: bool, ns: u64, pages: u64) {
    if same {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
    }
    COUNTS[3].fetch_add(ns, Ordering::Relaxed);
    COUNTS[4].fetch_add(pages, Ordering::Relaxed);
}

/// The counts since the last call, as one line; `frames` since then.
pub(crate) fn line(frames: f64) -> String {
    let c: [u64; 5] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let f = frames.max(1.0);
    format!(
        "refresh answers per frame (VICTORY_REFRESH_MEMO {}): {:.0} asked, {:.0} from the memo, {:.0} found nothing new the long way, {:.2} ms the long way (all threads), {:.0} pages walked",
        if on() { "on" } else { "off" },
        c[0] as f64 / f,
        c[1] as f64 / f,
        c[2] as f64 / f,
        c[3] as f64 / 1e6 / f,
        c[4] as f64 / f,
    )
}

/// Spans a copy keeps (the 174 MB heap is asked through dozens of views).
const SLOTS: usize = 16;

/// A copy's memo: the last few spans found to hold nothing new, each with
/// [`NEWS`] and the copy's number as they were before it was found.
#[derive(Default)]
pub(crate) struct Memo {
    slots: std::sync::Mutex<[(usize, usize, u64, u64, u64); SLOTS]>,
    next: std::sync::atomic::AtomicUsize,
    version: AtomicU64,
}

impl Memo {
    /// The copy's state changed.
    pub(crate) fn bump(&self) {
        self.version.fetch_add(1, Ordering::Release);
    }

    /// The numbers to keep with an answer over `[at, at + len)`: read before
    /// it is found.
    pub(crate) fn stamp(&self, at: usize, len: usize) -> (u64, u64, u64) {
        (NEWS.load(Ordering::Acquire), part_news(at, len), self.version.load(Ordering::Acquire))
    }

    /// Whether `[from, to)` was found to hold nothing new, and nothing has
    /// changed since.
    pub(crate) fn holds(&self, from: usize, to: usize, stamp: (u64, u64, u64)) -> bool {
        let Ok(slots) = self.slots.try_lock() else {
            return false;
        };
        // An answer from the guards' bits alone (kept with 0) rests on nothing
        // the journal's asking ahead holds: its parts' news says it all.
        let way2 = mode() == 2;
        slots.iter().any(|&(a, b, n, p, v)| a == from && b == to && (way2 || n == 0 || n == stamp.0) && (p, v) == (stamp.1, stamp.2))
    }

    /// `[from, to)` holds nothing new, as of `stamp`.
    pub(crate) fn keep(&self, from: usize, to: usize, stamp: (u64, u64, u64)) {
        let Ok(mut slots) = self.slots.try_lock() else {
            return;
        };
        if let Some(slot) = slots.iter_mut().find(|s| s.0 == from && s.1 == to) {
            *slot = (from, to, stamp.0, stamp.1, stamp.2);
            return;
        }
        let at = self.next.fetch_add(1, Ordering::Relaxed) % SLOTS;
        slots[at] = (from, to, stamp.0, stamp.1, stamp.2);
    }
}
