//! Pure policy for multi-host tunnels: which host to fail over to, how long to
//! back off, and when a stream may start. No I/O.

use std::time::Duration;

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
