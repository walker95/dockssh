//! Process counters, rendered as Prometheus text on request (`dockssh metrics`).
//!
//! Metrics are served over `ctl.sock`, which is a local Unix socket with the same access
//! rules as the rest of the CLI. No HTTP port is opened.

use std::sync::atomic::{AtomicU64, Ordering};

pub static STREAMS_SERVED: AtomicU64 = AtomicU64::new(0);
pub static STREAMS_REFUSED: AtomicU64 = AtomicU64::new(0);
pub static PROBES_OK: AtomicU64 = AtomicU64::new(0);
pub static PROBES_FAILED: AtomicU64 = AtomicU64::new(0);
pub static OWNER_REFUSALS: AtomicU64 = AtomicU64::new(0);
pub static SSH_CONNECTS_WAKE: AtomicU64 = AtomicU64::new(0);
pub static SSH_CONNECTS_RECONNECT: AtomicU64 = AtomicU64::new(0);
pub static SSH_CONNECTS_FAILOVER: AtomicU64 = AtomicU64::new(0);
pub static SSH_CONNECTS_VERIFY: AtomicU64 = AtomicU64::new(0);

pub fn inc(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// One counter in Prometheus text format.
pub fn counter(out: &mut String, name: &str, help: &str, value: u64) {
    out.push_str(&format!(
        "# HELP {name} {help}\n# TYPE {name} counter\n{name} {value}\n"
    ));
}

/// Escapes a label value for the Prometheus text format.
pub fn label(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_renders_in_prometheus_text() {
        let mut out = String::new();
        counter(&mut out, "dockssh_x_total", "help text", 7);
        assert!(out.contains("# TYPE dockssh_x_total counter"));
        assert!(out.contains("dockssh_x_total 7\n"));
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(label(r#"a"b\c"#), r#"a\"b\\c"#);
    }
}
