//! How long a pool runner waits before its next pass (item 5f7fd06c).
//!
//! A pass whose read failed waits twice as long as the wait before it, up
//! to the ceiling, so a runner does not press a record that is not
//! answering. Any other pass, a hold included, waits the row's own
//! interval again. This only says a length: it sleeps for nothing.

use std::time::Duration;

use crate::build_pool_runner::Tick;

/// A runner's wait between passes and the longest it may grow to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pause {
    interval: Duration,
    ceiling: Duration,
}

impl Pause {
    /// Refuses an interval of nothing, which would never grow, and a
    /// ceiling under it.
    pub fn new(interval: Duration, ceiling: Duration) -> Result<Self, String> {
        if interval.is_zero() {
            return Err("the interval between passes must be positive".into());
        }
        if ceiling < interval {
            return Err(format!(
                "the longest wait ({ceiling:?}) is shorter than the interval ({interval:?})"
            ));
        }
        Ok(Self { interval, ceiling })
    }

    /// The wait after `tick`, where `last` is the wait before it, or
    /// nothing on a runner's first pass.
    pub fn after(self, tick: &Tick, last: Option<Duration>) -> Duration {
        if !tick.read_failed() {
            return self.interval;
        }
        self.grown(last)
    }

    /// The wait after something that failed, where `last` is the wait
    /// before it.
    pub fn grown(self, last: Option<Duration>) -> Duration {
        last.unwrap_or(self.interval)
            .max(self.interval)
            .saturating_mul(2)
            .min(self.ceiling)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_pool_plan::Hold;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn a_failed_read_doubles_the_wait_to_the_ceiling_and_a_pass_that_reads_resets_it() {
        let pause = Pause::new(seconds(60), seconds(600)).unwrap();
        let mut last = None;
        let mut waits = Vec::new();
        for _ in 0..5 {
            let wait = pause.after(&Tick::ReservationUnread, last);
            waits.push(wait.as_secs());
            last = Some(wait);
        }
        assert_eq!(waits, [120, 240, 480, 600, 600]);
        assert_eq!(pause.after(&Tick::Held(Hold::FeedFull), last), seconds(60));
    }

    #[test]
    fn every_unread_answer_backs_off_and_every_answered_hold_does_not() {
        for tick in [
            Tick::ReservationUnread,
            Tick::RobotsUnread("fixture".into()),
            Tick::Held(Hold::AccountUnread),
            Tick::Held(Hold::FeedUnread),
        ] {
            assert!(tick.read_failed(), "{tick:?}");
        }
        for tick in [
            Tick::Held(Hold::FeedFull),
            Tick::Held(Hold::AccountFull),
            Tick::Held(Hold::AccountOff),
            Tick::Raced,
            Tick::JournalLost,
        ] {
            assert!(!tick.read_failed(), "{tick:?}");
        }
    }

    #[test]
    fn a_wait_that_could_not_grow_or_would_shrink_is_refused() {
        assert!(Pause::new(Duration::ZERO, seconds(60)).is_err());
        assert!(Pause::new(seconds(60), seconds(59)).is_err());
        assert!(Pause::new(seconds(60), seconds(60)).is_ok());
    }
}
