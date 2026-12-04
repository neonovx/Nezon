//! `VICTORY_PRELOAD_PROGRESS=1` (set by the loading window, `VICTORY_LOADING_WINDOW`, on the preload it
//! starts): the preload says where it is in lines the window reads from its output, beside its own lines:
//!
//! - `@step <n> <of> <label>`: step n of `of` began.
//! - `@count <done> <total> <fraction>`: done so far of total (0 = not known yet), and the share of the
//!   step done (0..1; -1 = not known), which the bar shows and the time left is reckoned from.
//!
//! Without the switch nothing changes: no lines, no extra work.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Whether the preload was started by the loading window.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRELOAD_PROGRESS").is_some_and(|v| v == "1"))
}

/// Step `n` of `of` began.
pub fn step(n: u32, of: u32, label: &str) {
    if on() {
        println!("@step {n} {of} {label}");
    }
}

/// The share of the step done, said at most every [`Ticker::EVERY`].
pub struct Ticker {
    last: Mutex<Option<Instant>>,
}

impl Ticker {
    const EVERY: Duration = Duration::from_millis(100);

    pub const fn new() -> Self {
        Self {
            last: Mutex::new(None),
        }
    }

    /// `force`: say it even if one was said just now (the step's last count).
    pub fn tick(&self, done: u64, total: u64, fraction: f64, force: bool) {
        if !on() {
            return;
        }
        {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if !force && last.is_some_and(|t| now.duration_since(t) < Self::EVERY) {
                return;
            }
            *last = Some(now);
        }
        let fraction = if fraction.is_finite() {
            fraction.clamp(-1.0, 1.0)
        } else {
            -1.0
        };
        println!("@count {done} {total} {fraction:.4}");
    }
}
