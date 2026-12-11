//! Log levels and the `notice` event class.
//!
//! Levels, from quiet to noisy: `error`, `warn`, `notice`, `info`, `debug`, `trace`.
//! `notice` sits between `warn` and `info`. It holds the lifecycle changes and refusals an
//! operator should always see, such as a tunnel created or refused, a host key problem,
//! a tunnel entering `failed`, or a shutdown. They are emitted at INFO under the target
//! `dockssh::notice`, so `notice` shows only them, while `info` shows everything at info.

/// Logs an event at the `notice` level. See the module docs.
macro_rules! notice {
    ($($arg:tt)+) => {
        tracing::info!(target: "dockssh::notice", $($arg)+)
    };
}
pub(crate) use notice;

/// `EnvFilter` directives for a level. Dependencies stay at `warn` so that
/// `debug` and `trace` show dockssh's own detail, not library noise.
pub fn directive(level: crate::cli::LogLevel) -> &'static str {
    use crate::cli::LogLevel::*;
    match level {
        Error => "error",
        Warn => "warn,dockssh=warn",
        Notice => "warn,dockssh=warn,dockssh::notice=info",
        Info => "warn,dockssh=info",
        Debug => "warn,dockssh=debug",
        Trace => "warn,dockssh=trace",
    }
}

#[cfg(test)]
mod tests {
    use super::directive;
    use crate::cli::LogLevel;

    #[test]
    fn each_level_maps_to_a_filter_that_keeps_notice_separate() {
        assert_eq!(directive(LogLevel::Info), "warn,dockssh=info");
        assert!(directive(LogLevel::Notice).contains("dockssh::notice=info"));
        assert_eq!(directive(LogLevel::Trace), "warn,dockssh=trace");
        assert_eq!(directive(LogLevel::Error), "error");
    }
}
