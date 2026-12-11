use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Runtime state of one tunnel. Persisted nowhere: it is rebuilt on startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelState {
    Idle,
    Connecting,
    Active,
    Draining,
    Backoff,
    Failed,
}

/// Everything that can happen to a tunnel. Only `transition` changes state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// User asked to bring the tunnel up (from `Idle`).
    Wake,
    /// User asked to bring a `Failed` tunnel up again.
    ManualWake,
    /// SSH session established.
    Connected,
    /// SSH connect or handshake failed.
    ConnectFailed,
    /// Backoff timer elapsed; retry.
    BackoffElapsed,
    /// Every retry and every target host has been exhausted.
    RetriesExhausted,
    /// A Docker stream arrived.
    StreamOpened,
    /// The last active stream closed.
    StreamsZero,
    /// Idle TTL expired while draining; close the SSH session.
    TtlExpired,
    /// An established SSH session dropped.
    Disconnected,
    /// User asked to stop the tunnel (closes the SSH session).
    Sleep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid transition: {event:?} in state {from:?}")]
pub struct TransitionError {
    pub from: TunnelState,
    pub event: Event,
}

/// Pure transition function. Every legal (state, event) pair is listed here;
/// anything else is an error.
pub fn transition(from: TunnelState, event: Event) -> Result<TunnelState, TransitionError> {
    use Event::*;
    use TunnelState::*;
    let to = match (from, event) {
        (Idle, Wake) => Connecting,
        (Failed, ManualWake) => Connecting,
        (Connecting, Connected) => Active,
        (Connecting, ConnectFailed) => Backoff,
        (Backoff, BackoffElapsed) => Connecting,
        (Backoff, RetriesExhausted) => Failed,
        (Active, StreamOpened) => Active,
        (Draining, StreamOpened) => Active,
        (Active, StreamsZero) => Draining,
        (Draining, TtlExpired) => Idle,
        (Active, Disconnected) => Backoff,
        (Draining, Disconnected) => Backoff,
        (Idle, Sleep) => Idle,
        (Connecting | Active | Draining | Backoff | Failed, Sleep) => Idle,
        _ => return Err(TransitionError { from, event }),
    };
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use Event::*;
    use TunnelState::*;

    const ALL_STATES: [TunnelState; 6] = [Idle, Connecting, Active, Draining, Backoff, Failed];
    const ALL_EVENTS: [Event; 11] = [
        Wake,
        ManualWake,
        Connected,
        ConnectFailed,
        BackoffElapsed,
        RetriesExhausted,
        StreamOpened,
        StreamsZero,
        TtlExpired,
        Disconnected,
        Sleep,
    ];

    #[test]
    fn documented_happy_path() {
        let s = transition(Idle, Wake).unwrap();
        assert_eq!(s, Connecting);
        let s = transition(s, Connected).unwrap();
        assert_eq!(s, Active);
        let s = transition(s, StreamsZero).unwrap();
        assert_eq!(s, Draining);
        let s = transition(s, TtlExpired).unwrap();
        assert_eq!(s, Idle);
    }

    #[test]
    fn stream_during_draining_returns_to_active_without_reconnect() {
        assert_eq!(transition(Draining, StreamOpened), Ok(Active));
    }

    #[test]
    fn failure_path_goes_through_backoff_then_failed() {
        let s = transition(Connecting, ConnectFailed).unwrap();
        assert_eq!(s, Backoff);
        assert_eq!(transition(s, BackoffElapsed), Ok(Connecting));
        assert_eq!(transition(s, RetriesExhausted), Ok(Failed));
        assert_eq!(transition(Failed, ManualWake), Ok(Connecting));
    }

    #[test]
    fn disallowed_transitions_are_errors() {
        assert!(transition(Idle, Connected).is_err());
        assert!(transition(Active, Wake).is_err());
        assert!(transition(Failed, Wake).is_err(), "Failed needs ManualWake");
        assert!(transition(Draining, StreamsZero).is_err());
        assert!(transition(Idle, TtlExpired).is_err());
    }

    proptest! {
        /// Any event sequence from any state either errors or lands in a state
        /// reachable by the table. It never panics.
        #[test]
        fn random_event_sequences_never_panic(
            start in 0usize..6,
            events in proptest::collection::vec(0usize..11, 0..200),
        ) {
            let mut s = ALL_STATES[start];
            for e in events {
                if let Ok(next) = transition(s, ALL_EVENTS[e]) {
                    s = next;
                }
            }
            prop_assert!(ALL_STATES.contains(&s));
        }

        /// Sleep always ends in Idle, from every state.
        #[test]
        fn sleep_always_reaches_idle(start in 0usize..6) {
            prop_assert_eq!(transition(ALL_STATES[start], Sleep), Ok(Idle));
        }

        /// Active is entered only from Connecting (session up) or Draining
        /// (a stream arrived). Never from Idle, Backoff or Failed directly.
        #[test]
        fn active_entered_only_from_connecting_or_draining(
            events in proptest::collection::vec(0usize..11, 1..200),
        ) {
            let mut s = Idle;
            for e in events {
                if let Ok(next) = transition(s, ALL_EVENTS[e]) {
                    if next == Active && s != Active {
                        prop_assert!(s == Connecting || s == Draining, "entered Active from {:?}", s);
                    }
                    s = next;
                }
            }
        }
    }
}
