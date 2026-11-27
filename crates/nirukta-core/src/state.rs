//! Pure state machine of one translate/proofread run.

use serde::Serialize;

use crate::domain::{ErrorKind, Mode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    /// Reading the selection or capturing the region.
    Reading,
    /// Request sent, nothing received yet.
    Requesting,
    Streaming,
    /// Answer complete and visible in the popup.
    Shown,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A hotkey or CLI command; restarts the run from any phase.
    Command(Mode),
    InputReady,
    /// Selection empty or region unreadable.
    InputFailed(ErrorKind),
    FirstDelta,
    /// The user asked a follow-up question about a shown answer.
    FollowUp,
    Done,
    Failed(ErrorKind),
    /// Popup closed (Esc, click away, auto-hide) or run cancelled.
    Dismiss,
}

impl Phase {
    /// Next phase; events that make no sense in the current phase are ignored.
    pub fn on(self, event: Event) -> Phase {
        use Phase::*;
        match (self, event) {
            (_, Event::Command(_)) => Reading,
            (_, Event::Dismiss) => Idle,
            (Reading, Event::InputReady) => Requesting,
            (Reading, Event::InputFailed(_)) => Error,
            (Requesting, Event::FirstDelta) => Streaming,
            (Shown, Event::FollowUp) => Requesting,
            (Requesting | Streaming, Event::Done) => Shown,
            (Requesting | Streaming, Event::Failed(_)) => Error,
            (phase, _) => phase,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path() {
        let steps = [
            (Event::Command(Mode::Translate), Phase::Reading),
            (Event::InputReady, Phase::Requesting),
            (Event::FirstDelta, Phase::Streaming),
            (Event::Done, Phase::Shown),
            (Event::Dismiss, Phase::Idle),
        ];
        let mut p = Phase::Idle;
        for (e, want) in steps {
            p = p.on(e);
            assert_eq!(p, want);
        }
    }

    #[test]
    fn errors_and_restart() {
        let no_sel = Event::InputFailed(ErrorKind::NoSelection);
        assert_eq!(Phase::Reading.on(no_sel), Phase::Error);
        assert_eq!(Phase::Requesting.on(Event::Failed(ErrorKind::Network)), Phase::Error);
        assert_eq!(Phase::Streaming.on(Event::Failed(ErrorKind::QuotaAllKeys)), Phase::Error);
        assert_eq!(Phase::Streaming.on(Event::Command(Mode::Proofread)), Phase::Reading);
        assert_eq!(Phase::Error.on(Event::Command(Mode::Region)), Phase::Reading);
        assert_eq!(Phase::Error.on(Event::Dismiss), Phase::Idle);
        assert_eq!(Phase::Requesting.on(Event::Done), Phase::Shown);
    }

    #[test]
    fn follow_up_reopens_a_shown_answer() {
        assert_eq!(Phase::Shown.on(Event::FollowUp), Phase::Requesting);
        assert_eq!(Phase::Idle.on(Event::FollowUp), Phase::Idle);
        assert_eq!(Phase::Streaming.on(Event::FollowUp), Phase::Streaming);
    }

    #[test]
    fn stray_events_are_ignored() {
        assert_eq!(Phase::Idle.on(Event::Done), Phase::Idle);
        assert_eq!(Phase::Idle.on(Event::FirstDelta), Phase::Idle);
        assert_eq!(Phase::Shown.on(Event::InputReady), Phase::Shown);
        assert_eq!(Phase::Reading.on(Event::Done), Phase::Reading);
    }
}
