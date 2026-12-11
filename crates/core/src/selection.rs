//! Pure policy for multi-host tunnels: which host to use, when to switch,
//! how long to back off, and when a stream may start. No I/O.

use std::time::Duration;

/// A candidate must be at most 80% of the active RTT (20% faster)...
pub const SWITCH_NUM: u32 = 4;
pub const SWITCH_DEN: u32 = 5;
/// ...for this many consecutive probes before the tunnel switches.
pub const SWITCH_STREAK: u32 = 3;

/// Consecutive probes in which the same candidate was faster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Streak {
    pub target: usize,
    pub count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub streak: Option<Streak>,
    pub switch_to: Option<usize>,
}

/// The healthy host with the lowest measured RTT.
/// `hosts` holds `(rtt, healthy)` per target, in configuration order.
pub fn pick_candidate(hosts: &[(Option<Duration>, bool)]) -> Option<usize> {
    hosts
        .iter()
        .enumerate()
        .filter_map(|(i, (rtt, healthy))| match (rtt, healthy) {
            (Some(rtt), true) => Some((i, *rtt)),
            _ => None,
        })
        .min_by_key(|(_, rtt)| *rtt)
        .map(|(i, _)| i)
}

/// One probe cycle of the hysteresis rule.
///
/// * No usable candidate, or the candidate is the active host: nothing to do.
/// * The active host has no usable RTT: switch at once, the old one is not working.
/// * Otherwise the candidate must be at least 20% faster on `SWITCH_STREAK`
///   consecutive probes before the tunnel switches. A break in the streak resets it.
pub fn hysteresis_step(
    prev: Option<Streak>,
    active: usize,
    active_rtt: Option<Duration>,
    candidate: Option<(usize, Duration)>,
) -> Decision {
    let none = Decision {
        streak: None,
        switch_to: None,
    };
    let Some((cand, cand_rtt)) = candidate else {
        return none;
    };
    if cand == active {
        return none;
    }
    let Some(active_rtt) = active_rtt else {
        return Decision {
            streak: None,
            switch_to: Some(cand),
        };
    };
    if cand_rtt * SWITCH_DEN > active_rtt * SWITCH_NUM {
        return none;
    }
    let count = match prev {
        Some(p) if p.target == cand => p.count + 1,
        _ => 1,
    };
    if count >= SWITCH_STREAK {
        Decision {
            streak: None,
            switch_to: Some(cand),
        }
    } else {
        Decision {
            streak: Some(Streak {
                target: cand,
                count,
            }),
            switch_to: None,
        }
    }
}

/// Exponential backoff with jitter: `base * 2^round`, capped at `max`, then
/// scaled into [50%, 100%] of that value by `jitter` in [0, 1].
pub fn backoff_delay(round: u32, base: Duration, max: Duration, jitter: f64) -> Duration {
    let exp = base
        .checked_mul(2u32.saturating_pow(round.min(20)))
        .unwrap_or(max)
        .min(max);
    let factor = 0.5 + 0.5 * jitter.clamp(0.0, 1.0);
    exp.mul_f64(factor)
}

/// Whether one more stream may start on a tunnel with `current` open streams.
pub fn may_start_stream(current: u32, max: u32) -> bool {
    current < max
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn candidate_is_lowest_rtt_among_healthy() {
        let hosts = [
            (Some(ms(30)), true),
            (Some(ms(10)), false),
            (Some(ms(20)), true),
        ];
        assert_eq!(
            pick_candidate(&hosts),
            Some(2),
            "10 ms host is unhealthy, 20 ms wins"
        );
        assert_eq!(
            pick_candidate(&[(None, true), (Some(ms(5)), true)]),
            Some(1)
        );
        assert_eq!(pick_candidate(&[(None, true), (None, false)]), None);
    }

    #[test]
    fn two_faster_probes_do_not_switch() {
        let active = (0usize, Some(ms(100)));
        let mut streak = None;
        for _ in 0..2 {
            let d = hysteresis_step(streak, active.0, active.1, Some((1, ms(50))));
            assert_eq!(d.switch_to, None);
            streak = d.streak;
        }
    }

    #[test]
    fn three_faster_probes_switch() {
        let mut streak = None;
        let mut switched = None;
        for _ in 0..3 {
            let d = hysteresis_step(streak, 0, Some(ms(100)), Some((1, ms(50))));
            streak = d.streak;
            switched = d.switch_to;
        }
        assert_eq!(switched, Some(1));
    }

    #[test]
    fn less_than_twenty_percent_faster_never_switches() {
        let mut streak = None;
        for _ in 0..10 {
            let d = hysteresis_step(streak, 0, Some(ms(100)), Some((1, ms(85))));
            assert_eq!(d.switch_to, None, "15% faster is below the 20% margin");
            streak = d.streak;
        }
    }

    #[test]
    fn a_break_in_the_streak_resets_it() {
        let d1 = hysteresis_step(None, 0, Some(ms(100)), Some((1, ms(50))));
        let d2 = hysteresis_step(d1.streak, 0, Some(ms(100)), Some((1, ms(95))));
        assert_eq!(d2.streak, None);
        let d3 = hysteresis_step(d2.streak, 0, Some(ms(100)), Some((1, ms(50))));
        assert_eq!(d3.streak.unwrap().count, 1, "count starts again from 1");
    }

    #[test]
    fn a_different_candidate_restarts_the_count() {
        let d1 = hysteresis_step(None, 0, Some(ms(100)), Some((1, ms(50))));
        let d2 = hysteresis_step(d1.streak, 0, Some(ms(100)), Some((2, ms(40))));
        assert_eq!(
            d2.streak,
            Some(Streak {
                target: 2,
                count: 1
            })
        );
    }

    #[test]
    fn unusable_active_host_switches_immediately() {
        let d = hysteresis_step(None, 0, None, Some((1, ms(50))));
        assert_eq!(d.switch_to, Some(1));
    }

    #[test]
    fn backoff_grows_then_caps_with_jitter_band() {
        let base = ms(500);
        let max = Duration::from_secs(30);
        // Full jitter keeps the value at the top of the band, zero jitter at half.
        assert_eq!(backoff_delay(0, base, max, 1.0), ms(500));
        assert_eq!(backoff_delay(0, base, max, 0.0), ms(250));
        assert_eq!(backoff_delay(1, base, max, 1.0), ms(1000));
        assert_eq!(backoff_delay(2, base, max, 1.0), ms(2000));
        for round in 6..40 {
            let d = backoff_delay(round, base, max, 1.0);
            assert!(d <= max, "round {round}: {d:?} above cap");
            assert!(d >= max / 2 || round < 6, "round {round}: {d:?} too small");
        }
    }

    #[test]
    fn stream_limit_is_strict() {
        assert!(may_start_stream(0, 2));
        assert!(may_start_stream(1, 2));
        assert!(!may_start_stream(2, 2));
    }
}
