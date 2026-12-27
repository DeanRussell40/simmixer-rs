//! Notices when an exclusive output has slowed down for good, and says what
//! to try next.
//!
//! Seen on the G733 (23 Dec 2026): the driver's queue slips from two buffers to
//! one, after which it asks for a 3 ms buffer only every 8 ms and never
//! catches up, so most of the sound is lost ("robot voice"). A late mixer
//! doesn't cause it, and it happens with the battery reader off.

/// This many requests in a row, each well over the period, is a slowdown and
/// not a hiccup: about 65 ms at 8 ms each.
const LATE_IN_A_ROW: u32 = 8;
/// After this long at the right pace, the next slowdown is a new one.
const HEALTHY_SECS: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Repair {
    /// write the missing buffer; the stream keeps playing
    TopUp,
    /// stop, reset and start the same stream
    Restart,
    /// close the device and open it again
    Reopen,
}

#[derive(Default)]
pub struct Watchdog {
    late: u32,
    tried: u32,
    healthy: f64,
}

impl Watchdog {
    /// `gap` is the time since the last request, both in seconds.
    pub fn request(&mut self, gap: f64, period: f64) -> Option<Repair> {
        if gap <= 1.5 * period {
            self.late = 0;
            self.healthy += gap;
            if self.healthy >= HEALTHY_SECS {
                self.tried = 0;
            }
            return None;
        }
        self.late += 1;
        // nothing has helped so far: try less and less often, down to every 2 s
        if self.late < LATE_IN_A_ROW << self.tried.saturating_sub(2).min(5) {
            return None;
        }
        self.late = 0;
        self.healthy = 0.0;
        self.tried += 1;
        Some(match self.tried {
            1 => Repair::TopUp,
            2 => Repair::Restart,
            _ => Repair::Reopen,
        })
    }
}

/// Our own queue on an exclusive output (0.2.16). Instead of waiting for the
/// driver to ask for each block, which is what slips on the G733, we look at
/// how much is still queued every millisecond and top it up to `target`
/// frames ourselves. How many to write, and whether the queue ran low.
pub struct OwnQueue {
    pub target: u32,
    pub low_mark: u32,
    /// ticks in a row with nothing left queued
    pub empty_run: u32,
}

#[derive(Debug, PartialEq)]
pub enum Tick {
    /// write this many frames (0 = still full enough)
    Write(u32),
    /// the queue has been empty for this many ticks in a row: the device is
    /// not taking what we give it
    Stuck(u32),
}

impl OwnQueue {
    pub fn new(target: u32, low_mark: u32) -> OwnQueue {
        OwnQueue { target, low_mark, empty_run: 0 }
    }

    /// `queued` is GetCurrentPadding, `room` the buffer size minus queued.
    pub fn tick(&mut self, queued: u32, room: u32) -> Tick {
        if queued == 0 {
            self.empty_run += 1;
            if self.empty_run >= 30 {
                return Tick::Stuck(self.empty_run);
            }
        } else {
            self.empty_run = 0;
        }
        Tick::Write(self.target.saturating_sub(queued).min(room))
    }

    pub fn is_low(&self, queued: u32) -> bool {
        queued < self.low_mark
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: f64 = 0.003;

    fn feed(w: &mut Watchdog, gap: f64, n: usize) -> Vec<Repair> {
        (0..n).filter_map(|_| w.request(gap, P)).collect()
    }

    #[test]
    fn own_queue_tops_up_to_target_and_never_overfills() {
        let mut q = OwnQueue::new(336, 144);
        assert_eq!(q.tick(0, 432), Tick::Write(336));
        assert_eq!(q.tick(300, 132), Tick::Write(36));
        assert_eq!(q.tick(336, 96), Tick::Write(0));
        assert_eq!(q.tick(400, 32), Tick::Write(0));
        assert_eq!(q.tick(10, 20), Tick::Write(20)); // limited by room
        assert!(q.is_low(100) && !q.is_low(200));
    }

    #[test]
    fn own_queue_says_stuck_after_30_empty_ticks() {
        let mut q = OwnQueue::new(336, 144);
        for _ in 0..29 {
            assert!(matches!(q.tick(0, 432), Tick::Write(_)));
        }
        assert_eq!(q.tick(0, 432), Tick::Stuck(30));
        assert_eq!(q.tick(100, 332), Tick::Write(236));
        assert_eq!(q.empty_run, 0);
    }

    #[test]
    fn a_steady_stream_and_single_hiccups_are_left_alone() {
        let mut w = Watchdog::default();
        for _ in 0..1000 {
            assert_eq!(feed(&mut w, 0.003, 50), []);
            assert_eq!(feed(&mut w, 0.030, 1), []);
        }
    }

    #[test]
    fn a_slowdown_is_noticed_and_repairs_escalate() {
        let mut w = Watchdog::default();
        feed(&mut w, 0.003, 100);
        assert_eq!(feed(&mut w, 0.008, 8), [Repair::TopUp]);
        assert_eq!(feed(&mut w, 0.008, 8), [Repair::Restart]);
        assert_eq!(feed(&mut w, 0.008, 8), [Repair::Reopen]);
        // hopeless: a try every 256 requests (2 s) at most
        let n = feed(&mut w, 0.008, 256 * 100).len();
        assert!((100..110).contains(&n), "{n}");
    }

    #[test]
    fn a_new_slowdown_starts_with_the_gentlest_repair() {
        let mut w = Watchdog::default();
        assert_eq!(feed(&mut w, 0.008, 16), [Repair::TopUp, Repair::Restart]);
        // fixed only for a moment: carry on from where we were
        feed(&mut w, 0.003, 100);
        assert_eq!(feed(&mut w, 0.008, 8), [Repair::Reopen]);
        feed(&mut w, 0.003, 4000);
        assert_eq!(feed(&mut w, 0.008, 8), [Repair::TopUp]);
    }
}