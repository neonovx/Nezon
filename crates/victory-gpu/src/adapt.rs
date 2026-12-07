//! Lever #2 ADAPTIVE (`VICTORY_ADAPTIVE=1`; off by default; A/B-able in one
//! run with `VICTORY_AB=<s>,VICTORY_ADAPTIVE` in diagnostics builds): 64 KiB
//! blocks of write-watched reservations (`crate::watch`'s `RESERVED`, never
//! view memory) that a submission's kernel askings keep finding unwritten
//! are made read-only, "cold", and answered as guarded memory is (the bits
//! `PROTECTED` and `PUBLISHED`, the guards' `protected` and `clean`): they are
//! left out of the kernel askings until a write faults and opens them, "hot"
//! again. Design: results\lever2-write-watch-design.md (rules R1-R5).
//!
//! This file is the state machine: when a block becomes a candidate, the runs
//! of candidates protected, the hysteresis, the automatic fall-back and the
//! counters for the log. The protections, the kernel askings and the journal
//! are `crate::watch`'s (`adapt_before`, `adapt_after`, `make_cold`).
//!
//! - A block of a reservation becomes a candidate after K submission askings
//!   in a row that asked it and found it unwritten (`VICTORY_ADAPTIVE_K`, 48);
//!   a page found written by any kernel asking puts it back to none.
//! - Hot to cold, under the submission's hold of all askings, a run of
//!   neighbouring candidates at a time: one `VirtualProtect(PAGE_READONLY)`
//!   first, then the kernel asked over the run with the reset, its pages noted
//!   with a fresh number, then the blocks noted cold (never asked, then
//!   protected). At most `VICTORY_ADAPTIVE_BUDGET` protections a frame (32).
//! - Cold to hot on any fault or opening: the block is noted whole with a
//!   fresh number at the next asking (R3) and asked of the kernel again. One
//!   that goes hot within 2K askings of going cold has its K doubled (up to
//!   64 times).
//! - More than `VICTORY_ADAPTIVE_FAULTS` (64) cold faults a frame three frames
//!   in a row: no new cold blocks for 10 s, said in the log.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Whether blocks are made cold now.
pub(crate) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_ADAPTIVE") {
        return on;
    }
    env_on()
}

fn env_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_ADAPTIVE").is_ok_and(|v| v.trim() == "1"))
}

/// Whether the askings are counted: the switch is on, or one run's A/B
/// switches it (counted in both arms, so the on arm does not start from
/// nothing at each switch).
pub(crate) fn armed() -> bool {
    #[cfg(feature = "diagnostics")]
    if crate::ab::bit("VICTORY_ADAPTIVE").is_some() {
        return true;
    }
    env_on()
}

pub(crate) struct Params {
    /// Askings unwritten before a block is a candidate.
    pub(crate) k: u32,
    /// Protections a frame.
    pub(crate) budget: u32,
    /// Cold faults a frame past which, three frames in a row, it falls back.
    pub(crate) faults: u64,
}

pub(crate) fn params() -> &'static Params {
    static P: std::sync::OnceLock<Params> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let n = |name: &str, default: u64| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default);
        Params {
            k: n("VICTORY_ADAPTIVE_K", 48).clamp(1, 1 << 20) as u32,
            budget: n("VICTORY_ADAPTIVE_BUDGET", 32).min(4096) as u32,
            faults: n("VICTORY_ADAPTIVE_FAULTS", 64),
        }
    })
}

/// The most K is doubled: 64 times.
const MOST_SHIFT: u8 = 6;
/// The longest run made cold at once (64 MiB, an arena of title memory by
/// address).
pub(crate) const MOST_RUN: usize = 1024;
/// How long it stays off after falling back.
const OFF_FOR: Duration = Duration::from_secs(10);
/// Frames in a row over the fault limit that make it fall back.
const OVER_FRAMES: u32 = 3;

/// A block's state.
#[derive(Clone, Copy, Default, Debug)]
struct Block {
    /// Askings in a row that asked it and found it unwritten.
    quiet: u32,
    /// The asking it went cold at (0: hot).
    cold_at: u32,
    /// K doubled so many times.
    shift: u8,
    /// In [`Table::candidates`].
    listed: bool,
}

/// The blocks of the reservations the askings asked.
pub(crate) struct Table {
    /// By the reservation's first block: its end, and its blocks' states.
    res: BTreeMap<usize, (usize, Vec<Block>)>,
    candidates: BTreeSet<usize>,
    /// The askings counted (from 1).
    asking: u32,
    k: u32,
}

impl Table {
    #[cfg(test)]
    pub(crate) fn new(k: u32) -> Table {
        Table { res: BTreeMap::new(), candidates: BTreeSet::new(), asking: 0, k: k.max(1) }
    }

    #[cfg(test)]
    fn k_of(&self, b: &Block) -> u32 {
        self.k.saturating_mul(1 << b.shift.min(MOST_SHIFT))
    }

    fn get_mut(&mut self, block: usize) -> Option<&mut Block> {
        let (&first, (end, all)) = self.res.range_mut(..=block).next_back()?;
        (block < *end).then(|| &mut all[block - first])
    }

    #[cfg(test)]
    fn get(&self, block: usize) -> Option<Block> {
        let (&first, (end, all)) = self.res.range(..=block).next_back()?;
        (block < *end).then(|| all[block - first])
    }

    /// One submission asking: `asked`, the block ranges the kernel really
    /// asked (any order, may overlap); `written`, the blocks any kernel asking
    /// found written since the last of these (in order, each once);
    /// `reservations`, the write-watched reservations (by block, in order,
    /// apart); `cold`, whether a block is cold now.
    pub(crate) fn asking(
        &mut self,
        asked: &[(usize, usize)],
        written: &[usize],
        reservations: &[(usize, usize)],
        cold: impl Fn(usize) -> bool,
    ) {
        self.asking += 1;
        for &w in written {
            if let Some(b) = self.get_mut(w) {
                b.quiet = 0;
                if b.listed {
                    b.listed = false;
                    self.candidates.remove(&w);
                }
            }
        }
        let asked = disjoint(asked);
        let mut w = 0;
        for (a, b) in asked {
            let mut i = reservations.partition_point(|r| r.1 <= a);
            while i < reservations.len() && reservations[i].0 < b {
                let (rs, re) = reservations[i];
                i += 1;
                let (from, to) = (a.max(rs), b.min(re));
                if from >= to {
                    continue;
                }
                let k = self.k;
                let entry = self.res.entry(rs).or_insert_with(|| (re, vec![Block::default(); re - rs]));
                if entry.0 != re {
                    // Another reservation at that address now.
                    *entry = (re, vec![Block::default(); re - rs]);
                }
                let all = &mut entry.1;
                for block in from..to {
                    while w < written.len() && written[w] < block {
                        w += 1;
                    }
                    if w < written.len() && written[w] == block {
                        continue;
                    }
                    let s = &mut all[block - rs];
                    if s.cold_at != 0 {
                        continue;
                    }
                    s.quiet = s.quiet.saturating_add(1);
                    if !s.listed && s.quiet >= k.saturating_mul(1 << s.shift.min(MOST_SHIFT)) && !cold(block) {
                        s.listed = true;
                        self.candidates.insert(block);
                    }
                }
            }
        }
    }

    /// The runs of neighbouring candidates in one reservation, at most `most`
    /// blocks each: the `budget` longest, in order.
    pub(crate) fn runs(&self, budget: usize, most: usize) -> Vec<(usize, usize)> {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut end_of: Option<usize> = None;
        for &block in &self.candidates {
            let res_end = self.res.range(..=block).next_back().map_or(block + 1, |(_, (end, _))| *end);
            match runs.last_mut() {
                Some(run) if run.1 == block && Some(res_end) == end_of && run.1 - run.0 < most.max(1) => run.1 = block + 1,
                _ => {
                    runs.push((block, block + 1));
                    end_of = Some(res_end);
                }
            }
        }
        runs.sort_by_key(|r| std::cmp::Reverse(r.1 - r.0));
        runs.truncate(budget);
        runs.sort_unstable();
        runs
    }

    /// Blocks `[first, last)` went cold.
    pub(crate) fn went_cold(&mut self, first: usize, last: usize) {
        let now = self.asking.max(1);
        for block in first..last {
            if let Some(b) = self.get_mut(block) {
                b.cold_at = now;
                b.quiet = 0;
                b.listed = false;
            }
            self.candidates.remove(&block);
        }
    }

    /// Blocks that could not be made cold: counted again from none.
    pub(crate) fn failed(&mut self, blocks: impl IntoIterator<Item = usize>) {
        for block in blocks {
            if let Some(b) = self.get_mut(block) {
                b.quiet = 0;
                b.listed = false;
            }
            self.candidates.remove(&block);
        }
    }

    /// `block` went hot (a fault or an opening): whether its K was doubled.
    pub(crate) fn reheated(&mut self, block: usize) -> bool {
        let asking = self.asking;
        let k = self.k;
        let Some(b) = self.get_mut(block) else {
            return false;
        };
        let mut doubled = false;
        if b.cold_at != 0 {
            let k_of = k.saturating_mul(1 << b.shift.min(MOST_SHIFT));
            if asking.saturating_sub(b.cold_at) < k_of.saturating_mul(2) && b.shift < MOST_SHIFT {
                b.shift += 1;
                doubled = true;
            }
            b.cold_at = 0;
        }
        b.quiet = 0;
        let listed = std::mem::take(&mut b.listed);
        if listed {
            self.candidates.remove(&block);
        }
        doubled
    }

    /// Every block hot (the switch went off).
    pub(crate) fn all_hot(&mut self) {
        for (_, (_, all)) in self.res.iter_mut() {
            for b in all.iter_mut().filter(|b| b.cold_at != 0) {
                b.cold_at = 0;
                b.quiet = 0;
            }
        }
    }

    /// A page found by a kernel asking was lost (too many to keep): every
    /// block counted again from none.
    pub(crate) fn forget_quiet(&mut self) {
        for (_, (_, all)) in self.res.iter_mut() {
            for b in all.iter_mut() {
                b.quiet = 0;
                b.listed = false;
            }
        }
        self.candidates.clear();
    }

    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) fn candidates(&self) -> usize {
        self.candidates.len()
    }
}

/// `ranges` sorted and joined where they meet or overlap.
fn disjoint(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut all: Vec<(usize, usize)> = ranges.iter().copied().filter(|r| r.0 < r.1).collect();
    all.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(all.len());
    for (a, b) in all {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The automatic fall-back (R5).
#[derive(Default)]
pub(crate) struct Fallback {
    over: u32,
    until: Option<Instant>,
}

impl Fallback {
    /// A frame ended with `faults` cold faults: whether it fell back just now.
    pub(crate) fn frame(&mut self, faults: u64, limit: u64, now: Instant) -> bool {
        self.over = if faults > limit { self.over + 1 } else { 0 };
        if self.over >= OVER_FRAMES && !self.off(now) {
            self.until = Some(now + OFF_FOR);
            self.over = 0;
            return true;
        }
        false
    }

    pub(crate) fn off(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }
}

/// What the submission askings keep (only the asking thread, under its hold
/// of all askings, takes it).
pub(crate) struct State {
    pub(crate) table: Table,
    pub(crate) fallback: Fallback,
    frame: u64,
    spent: u32,
    /// Where the next look over cold blocks starts (`watch::adapt_audit`).
    pub(crate) cursor: usize,
}

impl State {
    /// A new frame (`frame`): the budget anew, and the last frame's cold
    /// faults looked at.
    pub(crate) fn frame(&mut self, frame: u64) {
        if frame == self.frame {
            return;
        }
        self.frame = frame;
        self.spent = 0;
        let faults = FAULTS_FRAME.swap(0, Relaxed);
        if self.fallback.frame(faults, params().faults, Instant::now()) {
            add(S_OFFS, 1);
            tracing::info!(
                target: "victory_gpu::host",
                faults,
                limit = params().faults,
                "lever2 ADAPTIVE: more cold faults a frame than the limit three frames in a row; no new cold blocks for 10 s"
            );
        }
    }

    /// Protections left this frame.
    pub(crate) fn budget_left(&self) -> u32 {
        params().budget.saturating_sub(self.spent)
    }

    pub(crate) fn spend(&mut self) {
        self.spent += 1;
    }

    pub(crate) fn off_now(&self) -> bool {
        self.fallback.off(Instant::now())
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    table: Table { res: BTreeMap::new(), candidates: BTreeSet::new(), asking: 0, k: 0 },
    fallback: Fallback { over: 0, until: None },
    frame: u64::MAX,
    spent: 0,
    cursor: 0,
});

/// [`State`] (its K set when first taken).
pub(crate) fn state() -> std::sync::MutexGuard<'static, State> {
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if s.table.k == 0 {
        s.table.k = params().k;
    }
    s
}

/// Blocks found written by kernel askings since the asking thread last took
/// them ([`found`], [`take_found`]).
static FOUND: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// More were found than are kept: all counted again from none.
static FOUND_LOST: AtomicBool = AtomicBool::new(false);
/// Blocks gone hot since the asking thread last took them.
static REHEATED: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Cold faults since the frame began.
static FAULTS_FRAME: AtomicU64 = AtomicU64::new(0);
/// Cold blocks now.
static COLD_NOW: AtomicI64 = AtomicI64::new(0);

/// A kernel asking found `pages` (64 KiB pages, with their parts) written.
pub(crate) fn found(pages: &[(usize, u16)]) {
    const MOST: usize = 1 << 20;
    if pages.is_empty() {
        return;
    }
    let mut all = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() + pages.len() > MOST {
        all.clear();
        FOUND_LOST.store(true, Relaxed);
        return;
    }
    all.extend(pages.iter().map(|p| p.0));
}

/// [`found`] since the last call, in order, each once; and whether some were
/// lost.
pub(crate) fn take_found() -> (Vec<usize>, bool) {
    let mut all = std::mem::take(&mut *FOUND.lock().unwrap_or_else(|e| e.into_inner()));
    all.sort_unstable();
    all.dedup();
    (all, FOUND_LOST.swap(false, Relaxed))
}

/// A cold block went hot: opened by a fault of the title's (`faulted`), or
/// by an opening of ours (memory freed, written by the kernel, ...). Called
/// with the guards held, from the fault handler too: a push and counts.
pub(crate) fn reheated(block: usize, faulted: bool) {
    COLD_NOW.fetch_sub(1, Relaxed);
    if faulted {
        FAULTS_FRAME.fetch_add(1, Relaxed);
        add(S_FAULTS, 1);
    } else {
        add(S_OPENS, 1);
    }
    REHEATED.lock().unwrap_or_else(|e| e.into_inner()).push(block);
}

/// [`reheated`] since the last call.
pub(crate) fn take_reheated() -> Vec<usize> {
    let mut all = std::mem::take(&mut *REHEATED.lock().unwrap_or_else(|e| e.into_inner()));
    all.sort_unstable();
    all.dedup();
    all
}

/// `n` blocks went cold.
pub(crate) fn went_cold(n: usize, found_pages: usize) {
    COLD_NOW.fetch_add(n as i64, Relaxed);
    add(S_PROTECTS, 1);
    add(S_MADE_COLD, n as u64);
    add(S_FOUND_AT_PROTECT, found_pages as u64);
}

/// `n` blocks went hot all at once (the switch off).
pub(crate) fn all_hot(n: usize) {
    COLD_NOW.fetch_sub(n as i64, Relaxed);
    add(S_ALL_HOT, n as u64);
}

pub(crate) fn cold_now() -> i64 {
    COLD_NOW.load(Relaxed)
}

/// Counts since the last line.
static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
pub(crate) const S_PROTECTS: usize = 0;
pub(crate) const S_MADE_COLD: usize = 1;
pub(crate) const S_FOUND_AT_PROTECT: usize = 2;
pub(crate) const S_FAULTS: usize = 3;
pub(crate) const S_OPENS: usize = 4;
pub(crate) const S_DOUBLED: usize = 5;
pub(crate) const S_OFFS: usize = 6;
pub(crate) const S_AUDITS: usize = 7;
pub(crate) const S_SILENT: usize = 8;
pub(crate) const S_ALL_HOT: usize = 9;

pub(crate) fn add(what: usize, n: u64) {
    STATS[what].fetch_add(n, Relaxed);
}

/// Diagnostics, for the frame lines (with the D2 askings line, same
/// frames): the counts per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let n: Vec<u64> = STATS.iter().map(|s| s.swap(0, Relaxed)).collect();
    let cold = cold_now().max(0);
    if !armed() && cold == 0 && n.iter().all(|&v| v == 0) {
        return;
    }
    let pf = |v: u64| v as f64 / frames;
    let candidates = STATE.try_lock().map_or(-1, |s| s.table.candidates() as i64);
    tracing::info!(
        target: "victory_gpu::host",
        "lever2 ADAPTIVE per frame: switch {}, {} cold blocks ({:.0} MiB cold), {} candidates; protects {:.2} ({:.1} blocks made cold, \
         {:.1} pages found written at the protect); cold faults {:.2}, other openings {:.2}, K doubled {:.2}; audit askings {:.2}, \
         cold blocks written without a fault {:.2}; auto-offs {:.2}; blocks opened for the switch off {:.1}",
        if on() { "on" } else { "off" },
        cold,
        cold as f64 * 64.0 / 1024.0,
        candidates,
        pf(n[S_PROTECTS]),
        pf(n[S_MADE_COLD]),
        pf(n[S_FOUND_AT_PROTECT]),
        pf(n[S_FAULTS]),
        pf(n[S_OPENS]),
        pf(n[S_DOUBLED]),
        pf(n[S_AUDITS]),
        pf(n[S_SILENT]),
        pf(n[S_OFFS]),
        pf(n[S_ALL_HOT]),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const RES: &[(usize, usize)] = &[(100, 200), (200, 260), (1000, 1100)];

    fn ask(t: &mut Table, asked: &[(usize, usize)], written: &[usize]) {
        t.asking(asked, written, RES, |_| false);
    }

    #[test]
    fn a_block_is_a_candidate_after_k_unwritten_askings_that_asked_it() {
        let mut t = Table::new(3);
        for _ in 0..2 {
            ask(&mut t, &[(100, 110)], &[]);
        }
        assert_eq!(t.candidates(), 0);
        // Not asked: no change.
        ask(&mut t, &[(150, 160)], &[]);
        assert_eq!(t.get(105).unwrap().quiet, 2);
        ask(&mut t, &[(100, 110)], &[104]);
        // Written: back to none; the others are candidates.
        assert_eq!(t.get(104).unwrap().quiet, 0);
        assert_eq!(t.candidates(), 9);
        // Found written later by any asking: out again.
        ask(&mut t, &[], &[105]);
        assert_eq!(t.candidates(), 8);
        assert!(!t.candidates.contains(&105));
    }

    #[test]
    fn blocks_outside_reservations_are_not_counted_and_overlaps_count_once() {
        let mut t = Table::new(2);
        // [50, 100) and [260, 300) are in no reservation.
        ask(&mut t, &[(50, 120), (110, 130), (255, 300)], &[]);
        assert!(t.get(60).is_none() && t.get(270).is_none());
        assert_eq!(t.get(115).unwrap().quiet, 1);
        assert_eq!(t.get(257).unwrap().quiet, 1);
        ask(&mut t, &[(50, 120), (110, 130), (255, 300)], &[]);
        assert_eq!(t.candidates(), 30 + 5);
    }

    #[test]
    fn cold_blocks_are_not_candidates() {
        let mut t = Table::new(1);
        t.asking(&[(100, 104)], &[], RES, |b| b == 101);
        assert_eq!(t.candidates.iter().copied().collect::<Vec<_>>(), vec![100, 102, 103]);
        t.went_cold(100, 101);
        ask(&mut t, &[(100, 104)], &[]);
        // Went cold in the table: not counted while so.
        assert_eq!(t.get(100).unwrap().quiet, 0);
        assert!(!t.candidates.contains(&100));
    }

    #[test]
    fn runs_join_neighbours_in_one_reservation_longest_first() {
        let mut t = Table::new(1);
        ask(&mut t, &[(190, 210), (1000, 1003), (150, 152)], &[195]);
        // 190..195, 196..200 | 200..210 (another reservation), 1000..1003, 150..152.
        assert_eq!(t.runs(10, 1024), vec![(150, 152), (190, 195), (196, 200), (200, 210), (1000, 1003)]);
        // The two longest, in order.
        assert_eq!(t.runs(2, 1024), vec![(190, 195), (200, 210)]);
        // At most 4 blocks a run.
        assert_eq!(t.runs(10, 4), vec![(150, 152), (190, 194), (194, 195), (196, 200), (200, 204), (204, 208), (208, 210), (1000, 1003)]);
    }

    #[test]
    fn a_block_hot_again_soon_has_its_k_doubled_up_to_64_times() {
        let mut t = Table::new(2);
        for round in 0..10 {
            let k = t.k_of(&t.get(100).unwrap_or_default());
            for _ in 0..k {
                ask(&mut t, &[(100, 101)], &[]);
            }
            assert_eq!(t.runs(1, 8), vec![(100, 101)], "round {round}");
            t.went_cold(100, 101);
            // Hot again at once.
            let doubled = t.reheated(100);
            assert_eq!(doubled, round < 6, "round {round}");
        }
        assert_eq!(t.get(100).unwrap().shift, MOST_SHIFT);
        assert_eq!(t.k_of(&t.get(100).unwrap()), 128);
        // One that stays cold long enough keeps its K.
        let mut t = Table::new(2);
        ask(&mut t, &[(100, 101)], &[]);
        ask(&mut t, &[(100, 101)], &[]);
        t.went_cold(100, 101);
        for _ in 0..4 {
            ask(&mut t, &[(150, 151)], &[]);
        }
        assert!(!t.reheated(100));
        assert_eq!(t.get(100).unwrap().shift, 0);
    }

    #[test]
    fn switch_off_makes_all_hot_and_a_lost_count_forgets_the_quiet() {
        let mut t = Table::new(1);
        ask(&mut t, &[(100, 104)], &[]);
        t.went_cold(100, 102);
        t.all_hot();
        assert!(t.get(100).unwrap().cold_at == 0 && t.get(101).unwrap().cold_at == 0);
        ask(&mut t, &[(100, 104)], &[]);
        assert_eq!(t.candidates(), 4);
        t.forget_quiet();
        assert_eq!(t.candidates(), 0);
        assert_eq!(t.get(103).unwrap().quiet, 0);
    }

    #[test]
    fn a_new_reservation_at_an_address_starts_anew() {
        let mut t = Table::new(1);
        ask(&mut t, &[(100, 104)], &[]);
        t.asking(&[(100, 104)], &[], &[(100, 150)], |_| false);
        assert_eq!(t.get(149).unwrap().quiet, 0);
        assert_eq!(t.get(101).unwrap().quiet, 1);
    }

    #[test]
    fn it_falls_back_after_three_frames_over_the_limit_for_ten_seconds() {
        let mut f = Fallback::default();
        let t0 = Instant::now();
        assert!(!f.frame(65, 64, t0));
        assert!(!f.frame(65, 64, t0));
        // A frame under it starts the count again.
        assert!(!f.frame(10, 64, t0));
        assert!(!f.frame(65, 64, t0));
        assert!(!f.frame(65, 64, t0));
        assert!(f.frame(100, 64, t0));
        assert!(f.off(t0 + Duration::from_secs(9)));
        assert!(!f.off(t0 + Duration::from_secs(11)));
        // While off, more such frames do not start it again.
        assert!(!f.frame(100, 64, t0));
        assert!(!f.frame(100, 64, t0));
        assert!(!f.frame(100, 64, t0));
    }

    #[test]
    fn disjoint_joins_overlaps() {
        assert_eq!(disjoint(&[(5, 9), (1, 3), (2, 4), (9, 10), (12, 12)]), vec![(1, 4), (5, 10)]);
    }
}
