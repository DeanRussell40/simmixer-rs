//! Notices when an exclusive output has slowed down for good, and says what
//! to try next.
//!
//! Seen on the G733 (23 Dec 2026): the driver's queue slips from two buffers to
//! one, after which it asks for a 3 ms buffer only every 8 ms and never
//! catches up, so most of the sound is lost ("robot voice"). A late mixer
//! doesn't cause it.

/// This many requests in a row, each well over the period, get the first
/// repair: about 25 ms at 8 ms each. It can be this quick because the top-up
/// keeps the stream playing and is refused if the queue is full after all.
const LATE_BEFORE_TOP_UP: u32 = 3;
/// The other repairs interrupt the sound, so they wait for this many: about
/// 65 ms.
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
        let wait = match self.tried {
            0 => LATE_BEFORE_TOP_UP,
            // nothing has helped so far: try less and less often, down to every 2 s
            n => LATE_IN_A_ROW << n.saturating_sub(2).min(5),
        };
        if self.late < wait {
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

#[cfg(test)]
mod tests {
    use super::*;

    const P: f64 = 0.003;

    fn feed(w: &mut Watchdog, gap: f64, n: usize) -> Vec<Repair> {
        (0..n).filter_map(|_| w.request(gap, P)).collect()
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
    fn only_the_top_up_comes_after_three_late_requests() {
        let mut w = Watchdog::default();
        // two in a row is still a hiccup, however often it happens
        for _ in 0..1000 {
            assert_eq!(feed(&mut w, 0.008, 2), []);
            assert_eq!(feed(&mut w, 0.003, 1), []);
        }
        assert_eq!(feed(&mut w, 0.008, 3), [Repair::TopUp]);
        // right after a top-up (needed or not) three more don't interrupt the sound
        feed(&mut w, 0.003, 100);
        assert_eq!(feed(&mut w, 0.008, 7), []);
        assert_eq!(feed(&mut w, 0.008, 1), [Repair::Restart]);
    }

    #[test]
    fn a_slowdown_is_noticed_and_repairs_escalate() {
        let mut w = Watchdog::default();
        feed(&mut w, 0.003, 100);
        assert_eq!(feed(&mut w, 0.008, 3), [Repair::TopUp]);
        assert_eq!(feed(&mut w, 0.008, 7), []);
        assert_eq!(feed(&mut w, 0.008, 1), [Repair::Restart]);
        assert_eq!(feed(&mut w, 0.008, 7), []);
        assert_eq!(feed(&mut w, 0.008, 1), [Repair::Reopen]);
        // hopeless: a try every 256 requests (2 s) at most
        let n = feed(&mut w, 0.008, 256 * 100).len();
        assert!((100..110).contains(&n), "{n}");
    }

    #[test]
    fn a_new_slowdown_starts_with_the_gentlest_repair() {
        let mut w = Watchdog::default();
        assert_eq!(feed(&mut w, 0.008, 3 + 8), [Repair::TopUp, Repair::Restart]);
        // fixed only for a moment: carry on from where we were
        feed(&mut w, 0.003, 100);
        assert_eq!(feed(&mut w, 0.008, 8), [Repair::Reopen]);
        feed(&mut w, 0.003, 4000);
        assert_eq!(feed(&mut w, 0.008, 3), [Repair::TopUp]);
    }
}