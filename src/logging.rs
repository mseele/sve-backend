use tracing_subscriber::EnvFilter;

/// Filter used when `RUST_LOG` is unset or invalid.
const DEFAULT_FILTER: &str = "info";

/// For a Lambda, `info` is the useful level: one line per request and one line
/// per task run. Anything more is mostly third-party chatter.
///
/// These directives are applied *after* `RUST_LOG`, so they win even when the
/// environment asks for `debug`. That is deliberate: two of these targets log
/// secrets verbatim, and a filter that depends on console configuration is a
/// filter that regresses the next time someone debugs a problem.
const GUARDED_TARGETS: &[(&str, &str)] = &[
    // Logs the raw SMTP dialogue, `AUTH PLAIN <base64>` included. That base64
    // is the mail account password.
    ("lettre", "warn"),
    // Logs every statement it executes, bind parameters included.
    ("sqlx", "warn"),
    // Logs request headers, `Authorization: Bearer ...` included.
    ("reqwest", "warn"),
    // SDK orchestration states: dozens of lines per call, no signal for us.
    ("aws_config", "warn"),
    ("aws_runtime", "warn"),
    ("aws_sdk_secretsmanager", "warn"),
    ("aws_sdk_sts", "warn"),
    ("aws_smithy_http_client", "warn"),
    ("aws_smithy_runtime", "warn"),
    ("aws_smithy_runtime_api", "warn"),
    ("aws_smithy_types", "warn"),
    ("google_calendar3", "warn"),
    // Wire-level noise; we already log the request and its outcome.
    ("h2", "info"),
    ("hyper", "info"),
    ("hyper_util", "info"),
    ("rustls", "info"),
    // The request/response events are logged at INFO by our own trace layer;
    // everything these emit at DEBUG is per-byte stream chatter.
    ("lambda_runtime", "info"),
    ("tower_http", "info"),
];

/// Build the `EnvFilter` for a given `RUST_LOG` value.
fn build_filter(rust_log: Option<&str>) -> EnvFilter {
    let base = rust_log
        .and_then(|value| EnvFilter::try_new(value).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT_FILTER));

    GUARDED_TARGETS
        .iter()
        .fold(base, |filter, (target, level)| {
            filter.add_directive(
                format!("{target}={level}")
                    .parse()
                    .expect("guarded target directives are valid"),
            )
        })
}

fn env_filter() -> EnvFilter {
    build_filter(std::env::var("RUST_LOG").ok().as_deref())
}

pub(crate) fn init() {
    tracing_subscriber::fmt()
        .with_env_filter(env_filter())
        .without_time(/* cloudwatch does that */)
        .json()
        .flatten_event(true)
        .init();

    tracing::info!(version = env!("CARGO_PKG_VERSION"), "sve-backend started");
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    /// Collects everything the formatting layer writes.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Capture {
        fn contents(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl std::io::Write for Capture {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Runs `emit` behind the real subscriber and returns what reached the log.
    fn capture(rust_log: Option<&str>, emit: impl FnOnce()) -> String {
        let capture = Capture::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(super::build_filter(rust_log))
            .with_writer(move || writer.clone())
            .without_time()
            .json()
            .flatten_event(true)
            .finish();

        tracing::subscriber::with_default(subscriber, emit);
        capture.contents()
    }

    #[test]
    fn smtp_protocol_logging_is_dropped_even_when_env_asks_for_debug() {
        let output = capture(Some("debug"), || {
            tracing::debug!(
                target: "lettre::transport::smtp::client::async_connection",
                "Wrote: AUTH PLAIN c2VjcmV0"
            );
        });

        assert!(output.is_empty(), "lettre debug output leaked: {output}");
    }

    #[test]
    fn sql_and_http_libraries_stay_quiet_at_debug() {
        let output = capture(Some("debug"), || {
            tracing::debug!(target: "sqlx::query", "SELECT secret FROM accounts");
            tracing::debug!(target: "reqwest::connect", "Authorization: Bearer token");
            tracing::debug!(
                target: "aws_smithy_runtime::client::orchestrator",
                "entering 'transmit' phase"
            );
        });

        assert!(
            output.is_empty(),
            "third-party debug output leaked: {output}"
        );
    }

    #[test]
    fn our_own_debug_logs_still_honour_rust_log() {
        let output = capture(Some("debug"), || {
            tracing::debug!(target: "sve_backend::logic::events", "booking accepted");
        });

        assert!(output.contains("booking accepted"), "missing: {output}");
    }

    #[test]
    fn default_filter_is_info() {
        let debug = capture(None, || {
            tracing::debug!(target: "sve_backend::api", "noisy");
        });
        let info = capture(None, || {
            tracing::info!(target: "sve_backend::api", "useful");
        });

        assert!(debug.is_empty(), "debug leaked at the default level");
        assert!(info.contains("useful"));
    }

    #[test]
    fn invalid_rust_log_falls_back_to_info() {
        let debug = capture(Some("nonsense=="), || {
            tracing::debug!(target: "sve_backend::api", "noisy");
        });
        let info = capture(Some("nonsense=="), || {
            tracing::info!(target: "sve_backend::api", "useful");
        });

        assert!(debug.is_empty());
        assert!(info.contains("useful"));
    }

    /// `main` must not grow a second, unguarded subscriber.
    #[test]
    fn main_initialises_logging_through_this_module() {
        assert!(include_str!("main.rs").contains("logging::init()"));
    }

    /// Keeps the real subscriber type-checked.
    #[test]
    fn subscriber_builds() {
        tracing_subscriber::fmt()
            .with_env_filter(super::build_filter(Some("debug")))
            .with_writer(std::io::sink)
            .without_time()
            .json()
            .flatten_event(true)
            .try_init()
            .ok();
    }
}
