//! How often an agent's garbage is swept (D70): a sweep looks at the whole
//! heap, whatever little it frees, so the next one is due only after the
//! page has worked [`SHARE`] times as long as the last one took, or once
//! the heap has grown by a quarter since, 64 MB at least ([`Pace::full`]).

use std::cell::Cell;
use std::time::{Duration, Instant};

/// How many times a sweep's own time the page works before the next: a
/// sweep takes no more than a fiftieth of that, two percent.
const SHARE: u32 = 50;

/// The least the heap grows by before its size asks for a sweep.
const GROWTH: usize = 64 << 20;

/// An agent's: its realms share the heap, so a sweep for one costs all.
#[derive(Debug, Default)]
pub(crate) struct Pace {
    /// How long the last sweep took, and the runs since.
    last: Cell<Duration>,
    worked: Cell<Duration>,
    /// When the run under way began.
    began: Cell<Option<Instant>>,
    /// The heap as the last sweep left it, in bytes.
    left: Cell<usize>,
}

impl Pace {
    pub(crate) fn begin(&self) {
        self.began.set(Some(Instant::now()));
    }

    pub(crate) fn end(&self) {
        if let Some(began) = self.began.take() {
            self.work(began.elapsed());
        }
    }

    fn work(&self, time: Duration) {
        self.worked.set(self.worked.get().saturating_add(time));
    }

    /// Whether the page has worked long enough for another sweep.
    pub(crate) fn due(&self) -> bool {
        self.worked.get() >= self.last.get().saturating_mul(SHARE)
    }

    /// A sweep took `time`, none of it the page's work.
    pub(crate) fn swept(&self, time: Duration) {
        self.last.set(time);
        self.worked.set(Duration::ZERO);
    }

    /// Whether the heap, which holds `held` bytes, has grown by a quarter
    /// since the last sweep, and by [`GROWTH`] at least: what a page drops
    /// may be few trees of many bytes, dropped in little time.
    pub(crate) fn full(&self, held: usize) -> bool {
        let left = self.left.get();
        held >= left.saturating_add(GROWTH.max(left / 4))
    }

    /// The heap holds `held` bytes, swept.
    pub(crate) fn left(&self, held: usize) {
        self.left.set(held);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweeps_take_a_fiftieth_of_the_work_however_long_each_is() {
        let pace = Pace::default();
        let (mut work, mut swept, mut longest) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        // Tasks of 1 to 7 ms; sweeps of 1 to 90 ms, as the heap grows and
        // shrinks.
        for n in 0..100_000u64 {
            let task = Duration::from_millis(1 + n % 7);
            pace.work(task);
            work += task;
            if pace.due() {
                let time = Duration::from_millis(1 + n * 31 % 90);
                pace.swept(time);
                swept += time;
                longest = longest.max(time);
            }
        }
        assert!(swept <= work / SHARE + longest, "{swept:?} of {work:?}");
        // And they do come: no less than half of what they may take.
        assert!(swept >= work / SHARE / 2, "{swept:?} of {work:?}");
    }

    #[test]
    fn a_heap_grown_by_a_quarter_and_64_mb_is_full() {
        let pace = Pace::default();
        for (left, full) in [(0, 64), (100, 164), (256, 320), (400, 500), (800, 1000)] {
            pace.left(left << 20);
            assert!(!pace.full((full << 20) - 1), "{left} MB left");
            assert!(pace.full(full << 20), "{left} MB left");
        }
    }

    #[test]
    fn a_run_counts_as_work_once_and_a_sweep_not_at_all() {
        let pace = Pace::default();
        pace.swept(Duration::from_nanos(1));
        assert!(!pace.due());
        pace.end();
        assert!(!pace.due(), "no run was under way");
        pace.begin();
        std::thread::sleep(Duration::from_millis(1));
        pace.end();
        assert!(pace.due());
        pace.swept(Duration::from_secs(3600));
        assert!(!pace.due());
    }
}
