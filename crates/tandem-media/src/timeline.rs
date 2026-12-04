//! Session timeline: origin at start, pauses removed. Mirrors `SessionTimeline` in the macOS
//! helper. All times are nanoseconds on one monotonic host clock.

#[derive(Clone, Debug, Default)]
pub struct SessionTimeline {
    origin: Option<i64>,
    /// `(start, end)`; only the last can be open.
    pauses: Vec<(i64, Option<i64>)>,
}

impl SessionTimeline {
    pub fn new() -> Self {
        Self::default()
    }
    /// Set the origin (first call only).
    pub fn start(&mut self, now: i64) {
        if self.origin.is_none() {
            self.origin = Some(now);
        }
    }
    pub fn is_started(&self) -> bool {
        self.origin.is_some()
    }
    pub fn is_paused(&self) -> bool {
        matches!(self.pauses.last(), Some((_, None)))
    }
    /// Open a pause (ignored before start or while paused).
    pub fn pause(&mut self, now: i64) {
        if self.origin.is_some() && !self.is_paused() {
            self.pauses.push((now, None));
        }
    }
    /// Close the open pause (ignored when not paused).
    pub fn resume(&mut self, now: i64) {
        if let Some((start, end @ None)) = self.pauses.last_mut() {
            *end = Some(now.max(*start));
        }
    }
    /// Session time for host time `t`; `None` before start or inside a pause (open or closed).
    pub fn map(&self, t: i64) -> Option<i64> {
        let origin = self.origin.filter(|&o| t >= o)?;
        let mut removed = 0;
        for &(start, end) in &self.pauses {
            if t < start {
                break;
            }
            match end {
                Some(end) if t >= end => removed += end - start,
                _ => return None,
            }
        }
        Some(t - origin - removed)
    }
    /// Active (recorded) time at host time `now`, ≥ 0.
    pub fn active(&self, now: i64) -> i64 {
        let Some(origin) = self.origin else { return 0 };
        let removed: i64 = self.pauses.iter().map(|&(start, end)| (end.unwrap_or(now).min(now) - start).max(0)).sum();
        (now - origin - removed).max(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn before_start() {
        let mut t = SessionTimeline::new();
        assert!(!t.is_started());
        assert_eq!(t.map(5), None);
        assert_eq!(t.active(5), 0);
        t.pause(1); // ignored before start
        assert!(!t.is_paused());
        t.start(100);
        t.start(200); // first call only
        assert!(t.is_started());
        assert_eq!(t.map(99), None);
        assert_eq!(t.map(100), Some(0));
        assert_eq!(t.map(250), Some(150));
        assert_eq!(t.active(250), 150);
        assert_eq!(t.active(50), 0);
    }

    #[test]
    fn pauses_are_removed() {
        let mut t = SessionTimeline::new();
        t.start(1_000);
        t.pause(2_000);
        assert!(t.is_paused());
        t.pause(2_500); // ignored while paused
        assert_eq!(t.map(1_999), Some(999));
        assert_eq!(t.map(2_000), None, "open pause");
        assert_eq!(t.map(9_000), None, "open pause");
        assert_eq!(t.active(2_600), 1_000);
        t.resume(3_000);
        assert!(!t.is_paused());
        t.resume(4_000); // ignored when not paused
        assert_eq!(t.map(2_999), None, "closed pause");
        assert_eq!(t.map(3_000), Some(1_000));
        assert_eq!(t.map(3_500), Some(1_500));
        assert_eq!(t.active(3_500), 1_500);
        t.pause(5_000);
        t.resume(5_400);
        assert_eq!(t.map(5_200), None);
        assert_eq!(t.map(6_000), Some(6_000 - 1_000 - 1_000 - 400));
        assert_eq!(t.active(6_000), 3_600);
        // Mid-pause, active stops growing.
        t.pause(7_000);
        assert_eq!(t.active(7_000), t.active(8_000));
        assert_eq!(t.active(8_000), 4_600);
    }

    #[test]
    fn resume_before_pause_start_is_empty_pause() {
        let mut t = SessionTimeline::new();
        t.start(0);
        t.pause(100);
        t.resume(50);
        assert_eq!(t.map(100), Some(100));
        assert_eq!(t.active(200), 200);
    }
}
