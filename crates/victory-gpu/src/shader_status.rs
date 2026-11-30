//! Whether the shaders are ready, said in the window's caption beside the
//! frame rate (`VICTORY_SHADER_STATUS`, on unless `0`). The count is the
//! runtime's own queue: host pipelines queued and not made yet
//! ([`crate::pipeline::making`], the frame line's "being made"); making one
//! translates its shaders and has the driver compile it, so it counts both.
//!
//! Only a wave is said, not a trickle: `PREPARING SHADERS (n left)` once more
//! than [`ABOVE`] have waited for [`HOLD`] on end, then its count down to 0;
//! then `SHADERS READY` for [`READY_FOR`]; then nothing. In play the queue
//! takes one or two new pipelines every few seconds and makes them in about a
//! second, so a status that followed every one of them would flip between
//! preparing and ready all the time; those say nothing, and neither do they
//! take a ready away. (Ported from Whiplash NVIDIA's `host/menu/status.rs`,
//! where it is said on the F1 menu's frame-rate chip and the window's top bar.)

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long `SHADERS READY` stays.
const READY_FOR: Duration = Duration::from_secs(5);

/// More waiting than this is a wave; this many or fewer is a trickle.
const ABOVE: u64 = 8;

/// How long a wave has stayed above [`ABOVE`] before it is said.
const HOLD: Duration = Duration::from_secs(2);

/// Where the status is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Status {
    /// No wave, and none finished in the last [`READY_FOR`].
    #[default]
    Hidden,
    /// A wave: that many pipelines wait.
    Preparing(u64),
    /// The wave came down to nothing at that moment.
    Ready(Instant),
}

impl Status {
    /// What is said, if anything.
    fn words(self) -> Option<String> {
        match self {
            Status::Hidden => None,
            Status::Preparing(n) => Some(format!("PREPARING SHADERS ({n} left)")),
            Status::Ready(_) => Some("SHADERS READY".to_owned()),
        }
    }
}

/// The status said, and since when the queue has been above [`ABOVE`].
#[derive(Clone, Copy, Debug)]
struct Steady {
    said: Status,
    above_since: Option<Instant>,
}

impl Steady {
    const NEW: Steady = Steady { said: Status::Hidden, above_since: None };

    /// The status with `left` pipelines waiting at `now`.
    fn next(&mut self, left: u64, now: Instant) -> Status {
        self.above_since = (left > ABOVE).then(|| self.above_since.unwrap_or(now));
        let wave = self.above_since.is_some_and(|since| now.duration_since(since) >= HOLD);
        self.said = match self.said {
            // A wave said is followed down to its end.
            Status::Preparing(_) if left > 0 => Status::Preparing(left),
            Status::Preparing(_) => Status::Ready(now),
            _ if wave => Status::Preparing(left),
            // A trickle neither shows nor takes a ready away.
            Status::Ready(since) if now.duration_since(since) < READY_FOR => self.said,
            _ => Status::Hidden,
        };
        self.said
    }
}

/// Whether the caption says the status (`VICTORY_SHADER_STATUS=0`: not).
fn on() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("VICTORY_SHADER_STATUS").is_none_or(|v| v != "0"));
    *ON
}

/// What the status says now, from the queue as it is now, if anything (and
/// nothing with the switch off). Asked once a caption update (a second).
pub(crate) fn line() -> Option<String> {
    if !on() {
        return None;
    }
    static STEADY: Mutex<Steady> = Mutex::new(Steady::NEW);
    let mut steady = STEADY.lock().unwrap_or_else(|e| e.into_inner());
    steady.next(crate::pipeline::making(), Instant::now()).words()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trickle_says_nothing_a_wave_is_said_down_to_ready_then_nothing() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut steady = Steady::NEW;
        let mut next = |left: u64, s: f64| steady.next(left, at(s));
        // Nothing, then a trickle of one or two: nothing said.
        assert_eq!(next(0, 0.0), Status::Hidden);
        assert_eq!(next(2, 0.5), Status::Hidden);
        assert_eq!(next(1, 1.0), Status::Hidden);
        assert_eq!(next(0, 1.5), Status::Hidden);
        // Above eight for less than the hold, then down: nothing said.
        assert_eq!(next(12, 2.0), Status::Hidden);
        assert_eq!(next(12, 3.9), Status::Hidden);
        assert_eq!(next(3, 4.0), Status::Hidden);
        // A dip to eight starts the hold again.
        assert_eq!(next(400, 5.0), Status::Hidden);
        assert_eq!(next(8, 6.0), Status::Hidden);
        assert_eq!(next(1200, 6.5), Status::Hidden);
        assert_eq!(next(1200, 8.4), Status::Hidden);
        // Held above eight for two seconds: said, with its count, down to its last one.
        assert_eq!(next(1100, 8.5).words().as_deref(), Some("PREPARING SHADERS (1100 left)"));
        assert_eq!(next(3, 30.0).words().as_deref(), Some("PREPARING SHADERS (3 left)"));
        assert_eq!(next(1, 31.0), Status::Preparing(1));
        // Down to nothing: ready for five seconds, a trickle meanwhile changing nothing.
        assert_eq!(next(0, 32.0), Status::Ready(at(32.0)));
        assert_eq!(next(2, 33.0), Status::Ready(at(32.0)));
        assert_eq!(next(0, 36.9).words().as_deref(), Some("SHADERS READY"));
        assert_eq!(next(1, 37.0), Status::Hidden);
        assert_eq!(next(0, 60.0), Status::Hidden);
        // A later wave is said again, and ends the same way.
        assert_eq!(next(40, 61.0), Status::Hidden);
        assert_eq!(next(30, 63.0), Status::Preparing(30));
        assert_eq!(next(0, 64.0), Status::Ready(at(64.0)));
        // A wave that comes during "ready" is said once it has held.
        assert_eq!(next(50, 65.0), Status::Ready(at(64.0)));
        assert_eq!(next(50, 67.0), Status::Preparing(50));
    }
}
