//! When a recording's video capture fails -- most often the graphics driver
//! resetting (a TDR, a driver update) and taking the capture's Direct3D
//! device with it -- the capture is opened again on a new device instead of
//! the rest of the recording going black. Black frames fill the wait, a few
//! tries are made with growing pauses, and only when they've all failed is
//! the video given up as lost (`CaptureControl::video_source_lost`).

use std::time::{Duration, Instant};

/// Tries per failure, and the pause before the first: each pause after
/// doubles it (0.5 s, 1 s, 2 s).
const TRIES: u32 = 3;
const FIRST_PAUSE: Duration = Duration::from_millis(500);
/// Failures one recording recovers from at most: a device that fails again
/// at once after every reopen isn't going to get better.
const MAX_RECOVERIES: u32 = 5;

/// Where reopening the capture stands -- see the module doc.
#[derive(Debug, Default)]
pub struct Reopen {
    /// Tries made for the current failure.
    tries: u32,
    /// Failures recovered from so far.
    recoveries: u32,
    /// When to try next, while a failure is being recovered from.
    next_at: Option<Instant>,
}

/// What to do after the capture failed, or a reopen did.
#[derive(Debug, PartialEq, Eq)]
pub enum AfterFailure {
    /// Try opening again at this time; black frames meanwhile.
    RetryAt(Instant),
    /// Out of tries: the video is lost for the rest of the recording.
    GiveUp,
}

impl Reopen {
    /// The capture failed at `now` (`is_retry`: it was a reopen that did).
    pub fn failed(&mut self, now: Instant, is_retry: bool) -> AfterFailure {
        if !is_retry {
            self.tries = 0;
        }
        if self.tries >= TRIES || self.recoveries >= MAX_RECOVERIES {
            self.next_at = None;
            return AfterFailure::GiveUp;
        }
        let at = now + FIRST_PAUSE * 2u32.pow(self.tries);
        self.tries += 1;
        self.next_at = Some(at);
        AfterFailure::RetryAt(at)
    }

    /// Whether a try is due at `now`.
    pub fn due(&self, now: Instant) -> bool {
        self.next_at.is_some_and(|at| now >= at)
    }

    /// The capture opened again.
    pub fn succeeded(&mut self) {
        self.next_at = None;
        self.tries = 0;
        self.recoveries += 1;
    }

    /// Tries made for the current failure.
    pub fn tries(&self) -> u32 {
        self.tries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_tries_with_growing_pauses_then_give_up() {
        let t0 = Instant::now();
        let mut reopen = Reopen::default();
        assert!(!reopen.due(t0));
        assert_eq!(
            reopen.failed(t0, false),
            AfterFailure::RetryAt(t0 + Duration::from_millis(500))
        );
        assert!(!reopen.due(t0));
        assert!(reopen.due(t0 + Duration::from_millis(500)));
        let t1 = t0 + Duration::from_millis(500);
        assert_eq!(
            reopen.failed(t1, true),
            AfterFailure::RetryAt(t1 + Duration::from_secs(1))
        );
        let t2 = t1 + Duration::from_secs(1);
        assert_eq!(
            reopen.failed(t2, true),
            AfterFailure::RetryAt(t2 + Duration::from_secs(2))
        );
        assert_eq!(reopen.failed(t2, true), AfterFailure::GiveUp);
        assert!(!reopen.due(t2 + Duration::from_secs(60)));
    }

    #[test]
    fn a_reopen_that_works_starts_the_tries_over() {
        let t0 = Instant::now();
        let mut reopen = Reopen::default();
        reopen.failed(t0, false);
        reopen.failed(t0, true);
        reopen.succeeded();
        assert_eq!(reopen.tries(), 0);
        assert_eq!(
            reopen.failed(t0, false),
            AfterFailure::RetryAt(t0 + Duration::from_millis(500))
        );
    }

    #[test]
    fn a_device_that_keeps_failing_is_given_up_on() {
        let t0 = Instant::now();
        let mut reopen = Reopen::default();
        for _ in 0..MAX_RECOVERIES {
            assert!(matches!(reopen.failed(t0, false), AfterFailure::RetryAt(_)));
            reopen.succeeded();
        }
        assert_eq!(reopen.failed(t0, false), AfterFailure::GiveUp);
    }
}
