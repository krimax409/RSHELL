use std::time::{Duration, Instant};

const EARLY_AFTER: Duration = Duration::from_millis(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Control,
    Direct,
    Early,
    Hot,
}

#[derive(Clone, Copy)]
pub struct Policy {
    pub mode: Mode,
    dwell: Duration,
}

#[derive(Debug, Eq, PartialEq)]
pub enum EdgeLaunch {
    Prepare,
    Commit,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Preparation {
    Wait,
    Cancel,
    CommitEdge,
    CommitIpc,
}

impl Policy {
    pub fn parse(mode: Option<&str>, dwell: Option<&str>) -> Result<Self, &'static str> {
        let mode = match mode.unwrap_or("control") {
            "control" => Mode::Control,
            "direct" => Mode::Direct,
            "early" => Mode::Early,
            "hot" => Mode::Hot,
            _ => return Err("unknown live sleep policy; use control/direct/early/hot"),
        };
        let dwell = match dwell.unwrap_or("80") {
            "40" => 40,
            "60" => 60,
            "80" => 80,
            _ => return Err("live sleep dwell must be 40, 60 or 80 ms"),
        };
        if mode == Mode::Hot && dwell != 80 {
            return Err("the resident worker controls its ordinary 80 ms dwell");
        }
        Ok(Self {
            mode,
            dwell: Duration::from_millis(dwell),
        })
    }

    pub fn next_edge(self, enter: Option<Instant>, preparing: bool) -> Option<Instant> {
        let wait = if self.mode == Mode::Early && !preparing {
            EARLY_AFTER
        } else {
            self.dwell
        };
        enter.map(|t| t + wait)
    }

    pub fn edge_launch(self, enter: Option<Instant>, now: Instant) -> Option<EdgeLaunch> {
        let elapsed = now.checked_duration_since(enter?)?;
        if elapsed >= self.dwell {
            Some(EdgeLaunch::Commit)
        } else if self.mode == Mode::Early && elapsed >= EARLY_AFTER {
            Some(EdgeLaunch::Prepare)
        } else {
            None
        }
    }

    pub fn preparation(
        self,
        started_for: Instant,
        enter: Option<Instant>,
        ipc: bool,
        now: Instant,
    ) -> Preparation {
        if ipc {
            Preparation::CommitIpc
        } else if enter != Some(started_for) {
            Preparation::Cancel
        } else if now >= started_for + self.dwell {
            Preparation::CommitEdge
        } else {
            Preparation::Wait
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn at(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn stock_waits_the_full_eighty_ms() {
        let start = Instant::now();
        let p = Policy::parse(None, None).unwrap();
        assert_eq!(p.mode, Mode::Control);
        assert_eq!(p.edge_launch(Some(start), at(start, 79)), None);
        assert_eq!(
            p.edge_launch(Some(start), at(start, 80)),
            Some(EdgeLaunch::Commit)
        );
    }

    #[test]
    fn early_filters_brushes_and_never_commits_before_dwell() {
        let start = Instant::now();
        let p = Policy::parse(Some("early"), Some("80")).unwrap();
        assert_eq!(p.edge_launch(Some(start), at(start, 29)), None);
        assert_eq!(
            p.edge_launch(Some(start), at(start, 30)),
            Some(EdgeLaunch::Prepare)
        );
        assert_eq!(
            p.preparation(start, Some(start), false, at(start, 79)),
            Preparation::Wait
        );
        assert_eq!(
            p.preparation(start, Some(start), false, at(start, 80)),
            Preparation::CommitEdge
        );
    }

    #[test]
    fn leave_or_reenter_cancels_the_previous_generation() {
        let start = Instant::now();
        let p = Policy::parse(Some("early"), None).unwrap();
        assert_eq!(
            p.preparation(start, None, false, at(start, 50)),
            Preparation::Cancel
        );
        assert_eq!(
            p.preparation(start, Some(at(start, 45)), false, at(start, 50)),
            Preparation::Cancel
        );
        assert_eq!(
            p.preparation(start, None, true, at(start, 50)),
            Preparation::CommitIpc
        );
    }

    #[test]
    fn only_labelled_dwell_values_are_accepted() {
        let start = Instant::now();
        let p = Policy::parse(Some("direct"), Some("40")).unwrap();
        assert_eq!(
            p.edge_launch(Some(start), at(start, 40)),
            Some(EdgeLaunch::Commit)
        );
        for value in ["0", "20", "79", "-40", "100000"] {
            assert!(Policy::parse(Some("direct"), Some(value)).is_err());
        }
        assert!(Policy::parse(Some("typo"), Some("80")).is_err());
    }
}
