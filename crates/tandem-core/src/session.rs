//! Recording session state machine and the pause-aware active clock.
//!
//! `Idle → Preparing → Countdown → Recording ↔ Paused → Finalizing → Completed`.
//! Preparing and Countdown can return to Idle. Any active state can enter `Failed`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum SessionPhase {
    Idle,
    Preparing,
    Countdown,
    Recording,
    Paused,
    Finalizing,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionInput {
    Prepare,
    Prepared,
    CountdownFinished,
    Cancel,
    Pause,
    Resume,
    Stop,
    Finalized,
    Fail,
    Reset,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot {input:?} while {phase:?}")]
pub struct InvalidTransition {
    pub phase: SessionPhase,
    pub input: SessionInput,
}

impl SessionPhase {
    pub fn is_capturing(self) -> bool {
        matches!(self, SessionPhase::Recording | SessionPhase::Paused)
    }

    /// Devices are open or media is being written.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            SessionPhase::Preparing
                | SessionPhase::Countdown
                | SessionPhase::Recording
                | SessionPhase::Paused
                | SessionPhase::Finalizing
        )
    }

    pub fn next(self, input: SessionInput) -> Result<SessionPhase, InvalidTransition> {
        use SessionInput as I;
        use SessionPhase as P;
        let next = match (self, input) {
            (P::Idle | P::Completed | P::Failed, I::Prepare) => P::Preparing,
            (P::Preparing, I::Prepared) => P::Countdown,
            (P::Preparing | P::Countdown, I::Cancel) => P::Idle,
            (P::Countdown, I::CountdownFinished) => P::Recording,
            (P::Recording, I::Pause) => P::Paused,
            (P::Paused, I::Resume) => P::Recording,
            (P::Recording | P::Paused, I::Stop) => P::Finalizing,
            (P::Finalizing, I::Finalized) => P::Completed,
            (p, I::Fail) if p.is_active() => P::Failed,
            (P::Completed | P::Failed, I::Reset) => P::Idle,
            (phase, input) => return Err(InvalidTransition { phase, input }),
        };
        Ok(next)
    }
}

/// Pause-aware clock over a monotonic nanosecond source supplied by the caller.
#[derive(Debug, Clone, Default)]
pub struct ActiveClock {
    started_at: Option<i64>,
    paused_at: Option<i64>,
    paused_total: i64,
    /// `(active time at pause, wall duration of pause)`.
    pauses: Vec<(i64, i64)>,
}

impl ActiveClock {
    pub fn start(&mut self, now: i64) {
        if self.started_at.is_none() {
            self.started_at = Some(now);
        }
    }

    pub fn pause(&mut self, now: i64) {
        if self.started_at.is_some() && self.paused_at.is_none() {
            self.paused_at = Some(now);
        }
    }

    pub fn resume(&mut self, now: i64) {
        if let Some(p) = self.paused_at.take() {
            let active = self.active_at(p);
            let d = (now - p).max(0);
            self.paused_total += d;
            self.pauses.push((active, d));
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Recorded (pause-free) time at `now`.
    pub fn active(&self, now: i64) -> i64 {
        self.active_at(self.paused_at.unwrap_or(now))
    }

    fn active_at(&self, t: i64) -> i64 {
        match self.started_at {
            Some(s) => (t - s - self.paused_total).max(0),
            None => 0,
        }
    }

    pub fn pauses(&self) -> &[(i64, i64)] {
        &self.pauses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionInput as I;
    use SessionPhase as P;

    #[test]
    fn happy_path() {
        let mut p = P::Idle;
        for i in [I::Prepare, I::Prepared, I::CountdownFinished, I::Pause, I::Resume, I::Stop, I::Finalized] {
            p = p.next(i).unwrap();
        }
        assert_eq!(p, P::Completed);
        assert_eq!(p.next(I::Prepare).unwrap(), P::Preparing);
    }

    #[test]
    fn countdown_cancel_and_invalid_moves() {
        assert_eq!(P::Countdown.next(I::Cancel).unwrap(), P::Idle);
        assert!(P::Recording.next(I::Cancel).is_err(), "Escape must never stop a recording");
        assert!(P::Idle.next(I::Stop).is_err());
        assert!(P::Paused.next(I::Pause).is_err());
        assert!(P::Idle.next(I::Fail).is_err());
        assert_eq!(P::Paused.next(I::Fail).unwrap(), P::Failed);
    }

    #[test]
    fn clock_excludes_pauses() {
        let mut c = ActiveClock::default();
        assert_eq!(c.active(50), 0);
        c.start(100);
        assert_eq!(c.active(160), 60);
        c.pause(200);
        assert_eq!(c.active(900), 100, "frozen while paused");
        c.resume(1_000);
        assert_eq!(c.active(1_050), 150);
        c.pause(1_100);
        c.pause(1_200); // double pause is ignored
        c.resume(1_300);
        assert_eq!(c.active(1_300), 200);
        assert_eq!(c.pauses(), &[(100, 800), (200, 200)]);
    }
}
