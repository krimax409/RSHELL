//! Keep initial configuration and pointer departure as distinct deadlines.
use std::time::{Duration, Instant};

pub(crate) struct PopupTiming {
    ready_by: Option<Instant>,
    stay_until: Option<Instant>,
}

impl PopupTiming {
    pub(crate) fn new(now: Instant, prepare: Duration) -> Self {
        Self {
            ready_by: Some(now + prepare),
            stay_until: None,
        }
    }

    pub(crate) fn attached(&mut self) {
        self.ready_by = None;
    }

    pub(crate) fn enter(&mut self) {
        self.stay_until = None;
    }

    /// If the first popup hasn't been attached, cancel on departure rather
    /// than mapping it later under an unrelated active application.
    pub(crate) fn leave(&mut self, now: Instant, grace: Duration) -> bool {
        if self.ready_by.is_some() {
            true
        } else {
            self.stay_until = Some(now + grace);
            false
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.ready_by.into_iter().chain(self.stay_until).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_enter_cannot_cancel_preparation_timeout() {
        let t = Instant::now();
        let second = Duration::from_secs(1);
        let mut p = PopupTiming::new(t, second);
        p.enter();
        assert_eq!(p.deadline(), Some(t + second));
        assert!(p.leave(t, second));
    }

    #[test]
    fn attachment_cannot_erase_a_leave_deadline() {
        let t = Instant::now();
        let grace = Duration::from_millis(290);
        let mut p = PopupTiming::new(t, Duration::from_secs(1));
        p.attached();
        assert!(!p.leave(t, grace));
        p.attached();
        assert_eq!(p.deadline(), Some(t + grace));
        p.enter();
        assert_eq!(p.deadline(), None);
    }
}
