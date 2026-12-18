//! The pace of what is written in MXL, and what is counted of it.
//!
//! A frame goes in the grain of its instant, on MXL's grid: frame N in grain N, at its time (the
//! Core reads every output three frames behind now). With the programme's flow open,
//! `strata_mxl::Pacer` waits for each grain's instant and gives its index, `write_uyvy_at` puts
//! the frame there. Without the flow (MXL not there, the flow being made again) the mixer still
//! makes a frame every period, so that the source goes on being read: [`Idle`], the same rule on
//! the system's clock.
//!
//! The rule, in both: each grain has an absolute deadline (nothing drifts, a late turn does not
//! make the next one late); a frame up to two late is made at once, in its own grain; beyond, the
//! grains gone by are skipped (counted) and the next frame is the one of now. Never a burst that
//! would be written ahead of its time, never a lead that stays.
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use serde::Serialize;
use serde_json::{json, Value};

/// A clock and its sleep (the system's; a test's).
pub trait Clock {
    fn now_ns(&self) -> u64;
    fn sleep_ns(&self, ns: u64);
}

/// The system's clock (ns since 1970).
#[derive(Default)]
pub struct System;

impl Clock for System {
    fn now_ns(&self) -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)
    }
    fn sleep_ns(&self, ns: u64) {
        std::thread::sleep(Duration::from_nanos(ns));
    }
}

/// The grid of a flow at `rate` grains a second: the grain of an instant, the instant of a grain
/// (as `strata_mxl::grain_at` and `VideoWriter::time_of` count them).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub rate: (u64, u64),
}

impl Grid {
    pub fn new(num: u32, den: u32) -> Grid {
        Grid { rate: (num.max(1) as u64, den.max(1) as u64) }
    }
    /// The grain whose period holds the instant.
    pub fn index_at(&self, ns: u64) -> u64 {
        strata_mxl::grain_at(ns, self.rate, false)
    }
    /// When the grain begins.
    pub fn time_of(&self, index: u64) -> u64 {
        (index as u128 * 1_000_000_000 * self.rate.1 as u128).div_ceil(self.rate.0 as u128) as u64
    }
    /// The grain's samples of sound at 48 kHz: from its instant to the next one's (where
    /// `VideoWriter::last_frame_audio_index` puts them), so that nothing overlaps and nothing is
    /// left empty at 29.97 or 59.94.
    pub fn samples(&self, index: u64) -> usize {
        let at = |g: u64| g as u128 * 48_000 * self.rate.1 as u128 / self.rate.0 as u128;
        (at(index + 1) - at(index)) as usize
    }
}

/// A turn of the pace: the grain to write, and how late the turn begins after the grain's
/// instant (ns).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub at: u64,
    pub late_ns: u64,
}

/// The pace without a flow: `strata_mxl::Pacer`'s rule on a clock of ours.
pub struct Idle<C: Clock = System> {
    pub clock: C,
    grid: Grid,
    /// The next grain.
    at: Option<u64>,
    skipped: u64,
}

impl<C: Clock> Idle<C> {
    pub fn new(grid: Grid, clock: C) -> Idle<C> {
        Idle { clock, grid, at: None, skipped: 0 }
    }

    /// Waits for the next grain's instant. More than two frames late: the grains gone by are
    /// skipped (counted), the one of now is given.
    pub fn wait(&mut self) -> Slot {
        let g = self.grid;
        let now = self.clock.now_ns();
        let mut at = self.at.unwrap_or_else(|| g.index_at(now) + 1);
        // The clock went back: from now again.
        if g.time_of(at) > now + 1_000_000_000 {
            at = g.index_at(now) + 1;
        }
        let due = g.time_of(at);
        if due > now {
            self.clock.sleep_ns(due - now);
        } else if g.index_at(now) > at + 2 {
            self.skipped += g.index_at(now) - at;
            at = g.index_at(now);
        }
        self.at = Some(at + 1);
        Slot { at, late_ns: self.clock.now_ns().saturating_sub(g.time_of(at)) }
    }

    /// Grains skipped because the turn came more than two frames late.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }
}

/// The mixer's frame of a grain: one more for each grain of the grid, whatever the grid (MXL's
/// with the flow, the system's without: [`Ticks::rebase`] when it changes).
#[derive(Default)]
pub struct Ticks {
    last: Option<(u64, u64)>,
    rebased: bool,
}

impl Ticks {
    /// The frame of grain `at`: grains skipped are frames skipped (the source's pictures of those
    /// frames are not played later: nothing piles up).
    pub fn of(&mut self, at: u64) -> u64 {
        let tick = match self.last {
            None => 0,
            Some((a, t)) if at > a && !self.rebased => t + (at - a),
            // Another grid, or a clock that went back: the next frame.
            Some((_, t)) => t + 1,
        };
        self.rebased = false;
        self.last = Some((at, tick));
        tick
    }

    /// The grid changes (the flow opened, or lost): the frames go on, one after the other.
    pub fn rebase(&mut self) {
        self.rebased = true;
    }
}

/// What is counted of a programme's fluidity, since it started (read by the API as it runs).
#[derive(Default)]
pub struct Fluidity {
    /// Frames written in MXL, each in the grain of its instant.
    pub written: AtomicU64,
    /// Frames whose turn began more than a frame after their instant (written late in their own
    /// grain: the Core still reads them, up to two frames late).
    pub late: AtomicU64,
    /// The latest a turn began after its instant, µs.
    pub late_max_us: AtomicU64,
    /// Frames with the source's picture held (the next one had not come): a picture repeated.
    pub repeated: AtomicU64,
    /// Frames not made: the mixer more than two frames late, their grains skipped.
    pub skipped: AtomicU64,
    /// Grains left empty in MXL between two frames written (the Core repeats the one before).
    pub holes: AtomicU64,
    /// Frames not written: they would have been put ahead of their instant.
    pub dropped: AtomicU64,
    /// The source's pictures waiting to be played: now, and the fewest and the most of the last
    /// ten seconds.
    pub queue: AtomicU64,
    pub queue_min: AtomicU64,
    pub queue_max: AtomicU64,
    /// The source read in MXL (a source the Core encodes).
    pub capture: Arc<Capture>,
}

impl Fluidity {
    pub fn json(&self) -> Value {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        json!({
            "written": get(&self.written),
            "late": get(&self.late),
            "lateMaxMs": (get(&self.late_max_us) as f64 / 100.0).round() / 10.0,
            "repeated": get(&self.repeated),
            "skipped": get(&self.skipped),
            "holes": get(&self.holes),
            "dropped": get(&self.dropped),
            "queue": get(&self.queue),
            "queueMin": get(&self.queue_min),
            "queueMax": get(&self.queue_max),
            "capture": self.capture.json(),
        })
    }
}

/// What is counted of a source read in MXL (`recorder::core_in::pump`), since it started.
#[derive(Default)]
pub struct Capture {
    /// Pictures read, each with its sound.
    pub pictures: AtomicU64,
    /// Pictures gone from MXL before they were read (a hole of the writer, or the reader late):
    /// the one before repeated.
    pub repeated: AtomicU64,
    /// Pictures whose sound was not there in time: silence.
    pub silent: AtomicU64,
    /// Times the reading was set on the Core's writer again (more than a second away from it:
    /// pictures skipped).
    pub resynced: AtomicU64,
    /// Pictures waiting for the encoder (or the decoder), now.
    pub queue: AtomicU64,
    /// When something last went wrong (server time, ms; 0: never).
    pub fault_at: AtomicU64,
}

/// What went wrong reading a source in MXL, since the app started (a recorder's state gives it:
/// counters that only move when something goes wrong).
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Faults {
    pub repeated: u64,
    pub silent: u64,
    pub resynced: u64,
    /// Something went wrong in the last ten minutes.
    pub recent: bool,
}

impl Capture {
    /// Something went wrong (`which`: what), now.
    pub fn fault(&self, which: &AtomicU64) {
        which.fetch_add(1, Ordering::Relaxed);
        self.fault_at.store(crate::util::now_ms().max(0) as u64, Ordering::Relaxed);
    }

    /// What went wrong, as of `now` (server time, ms); none: nothing was read in MXL.
    pub fn faults(&self, now: i64) -> Option<Faults> {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let at = get(&self.fault_at) as i64;
        (get(&self.pictures) > 0).then(|| Faults { repeated: get(&self.repeated), silent: get(&self.silent), resynced: get(&self.resynced), recent: at > 0 && now - at < 600_000 })
    }

    pub fn json(&self) -> Value {
        let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
        json!({
            "pictures": get(&self.pictures),
            "repeated": get(&self.repeated),
            "silent": get(&self.silent),
            "resynced": get(&self.resynced),
            "queue": get(&self.queue),
        })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::Cell;

    /// A clock a test moves: a sleep ends exactly at its deadline.
    pub struct Fake(pub Cell<u64>);

    impl Fake {
        pub fn at(ns: u64) -> Fake {
            Fake(Cell::new(ns))
        }
        /// Time passes (a stall, the time a frame takes).
        pub fn pass(&self, ns: u64) {
            self.0.set(self.0.get() + ns);
        }
    }

    impl Clock for Fake {
        fn now_ns(&self) -> u64 {
            self.0.get()
        }
        fn sleep_ns(&self, ns: u64) {
            self.pass(ns);
        }
    }

    const MS: u64 = 1_000_000;

    #[test]
    fn the_grid_is_mxls() {
        let g = Grid::new(25, 1);
        assert_eq!((g.index_at(1_000 * MS), g.index_at(1_039 * MS + 999_999), g.index_at(1_040 * MS)), (25, 25, 26));
        assert_eq!(g.time_of(26), 1_040 * MS);
        assert_eq!(g.samples(26), 1920);
        // 29.97: the grain of an instant is the one whose period holds it; 1601 or 1602 samples,
        // 48048 every 30, each grain's from its own instant to the next one's.
        let g = Grid::new(30000, 1001);
        assert_eq!(g.index_at(g.time_of(1234)), 1234);
        assert_eq!(g.index_at(g.time_of(1234) - 1), 1233);
        assert_eq!((1000..1030).map(|i| g.samples(i)).sum::<usize>(), 48048);
        assert!((1000..1030).all(|i| (1601..=1602).contains(&g.samples(i))));
    }

    #[test]
    fn each_frame_at_the_instant_of_its_grain() {
        // 1 000 000 s and 7 ms: inside grain 25 000 000.
        let mut p = Idle::new(Grid::new(25, 1), Fake::at(1_000_000_000 * 1000 * MS / 1000 + 7 * MS));
        let first = p.wait();
        assert_eq!(first, Slot { at: 25_000_001, late_ns: 0 });
        // A frame that takes 5 ms, 35 ms, 39 ms: the next one is on the grid all the same.
        for (k, work) in [5, 35, 39, 1].into_iter().enumerate() {
            p.clock.pass(work * MS);
            let s = p.wait();
            assert_eq!(s, Slot { at: first.at + 1 + k as u64, late_ns: 0 });
            assert_eq!(p.clock.now_ns(), Grid::new(25, 1).time_of(s.at));
        }
        assert_eq!(p.skipped(), 0);
    }

    #[test]
    fn up_to_two_frames_late_nothing_is_skipped() {
        let g = Grid::new(25, 1);
        let mut p = Idle::new(g, Fake::at(g.time_of(1000)));
        assert_eq!(p.wait().at, 1001);
        // 95 ms lost: grains 1002 and 1003 are due, 1004 not yet. Each is made at once, in its own
        // grain, late; then the grid again.
        p.clock.pass(95 * MS);
        assert_eq!(p.wait(), Slot { at: 1002, late_ns: 55 * MS });
        assert_eq!(p.wait(), Slot { at: 1003, late_ns: 15 * MS });
        assert_eq!(p.wait(), Slot { at: 1004, late_ns: 0 });
        assert_eq!(p.skipped(), 0);
    }

    #[test]
    fn a_stall_skips_its_grains_and_leaves_no_lead() {
        let g = Grid::new(25, 1);
        let mut p = Idle::new(g, Fake::at(g.time_of(1000)));
        assert_eq!(p.wait().at, 1001);
        // A stall of 10 frames (400 ms) and a bit.
        p.clock.pass(400 * MS + 3 * MS);
        let s = p.wait();
        // The grain of now, not the ten gone by in a burst.
        assert_eq!(s.at, g.index_at(p.clock.now_ns()));
        assert_eq!(s.at, 1011);
        assert_eq!(p.skipped(), 9);
        // And from there one grain a period, each at its instant: never ahead of the clock.
        for k in 1..50 {
            let s = p.wait();
            assert_eq!(s, Slot { at: 1011 + k, late_ns: 0 });
            assert_eq!(g.index_at(p.clock.now_ns()), s.at);
        }
        assert_eq!(p.skipped(), 9);
    }

    #[test]
    fn a_clock_that_goes_back_starts_from_now() {
        let g = Grid::new(50, 1);
        let mut p = Idle::new(g, Fake::at(g.time_of(5000)));
        assert_eq!(p.wait().at, 5001);
        // 10 s back.
        p.clock.0.set(g.time_of(4500) + MS);
        assert_eq!(p.wait().at, 4501);
        assert_eq!(p.clock.now_ns(), g.time_of(4501));
    }

    #[test]
    fn what_is_counted_is_said() {
        let f = Fluidity::default();
        assert_eq!(f.capture.faults(0), None);
        f.late_max_us.store(41_260, Ordering::Relaxed);
        f.holes.store(3, Ordering::Relaxed);
        f.capture.pictures.store(100, Ordering::Relaxed);
        f.capture.fault(&f.capture.silent);
        f.capture.fault(&f.capture.silent);
        let v = f.json();
        assert_eq!((v["lateMaxMs"].as_f64(), v["holes"].as_u64(), v["capture"]["silent"].as_u64()), (Some(41.3), Some(3), Some(2)));
        let now = crate::util::now_ms();
        assert_eq!(f.capture.faults(now), Some(Faults { repeated: 0, silent: 2, resynced: 0, recent: true }));
        // Ten minutes later: counted still, no longer recent.
        assert_eq!(f.capture.faults(now + 601_000), Some(Faults { repeated: 0, silent: 2, resynced: 0, recent: false }));
    }

    #[test]
    fn frames_follow_the_grid() {
        let mut t = Ticks::default();
        assert_eq!((t.of(700), t.of(701), t.of(702)), (0, 1, 2));
        // Five grains skipped: five frames skipped.
        assert_eq!(t.of(708), 8);
        // Another grid (the flow opened: MXL's time), far away: the next frame.
        t.rebase();
        assert_eq!((t.of(90_000), t.of(90_001)), (9, 10));
        // The clock back: the next frame.
        assert_eq!((t.of(80_000), t.of(80_001)), (11, 12));
    }
}
