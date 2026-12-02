//! Logging setup.
//!
//! stdout carries the MCP JSON-RPC stream, so every log line goes to stderr
//! and, optionally, to a rolling file in the executable's directory (as the
//! project conventions require). Logging never aborts start-up: if the log
//! file cannot be created, the server continues with stderr only.

use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::config::{Config, LOG_FILTER_ENV};

/// Guard that keeps the file-appender thread alive for the process lifetime.
pub type LogGuard = Option<WorkerGuard>;

/// Installs the global tracing subscriber.
pub fn init(config: &Config, exe_dir: &Path) -> LogGuard {
    let filter = match std::env::var(LOG_FILTER_ENV) {
        Ok(value) if !value.trim().is_empty() => EnvFilter::new(value),
        _ => EnvFilter::new(format!("{},pdfium_render=warn,rmcp=warn", config.log_level)),
    };

    let stderr_layer = fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(false);

    if !config.log_to_file {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .try_init();
        return None;
    }

    let log_dir = exe_dir.join("logs");
    if let Err(err) = std::fs::create_dir_all(&log_dir) {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .try_init();
        tracing::warn!(
            directory = %log_dir.display(),
            error = %err,
            "cannot create the log directory; logging to stderr only"
        );
        return None;
    }

    let appender = rolling::daily(&log_dir, "pdf-reader.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let file_layer = fmt::layer()
        .with_writer(writer)
        .with_target(false)
        .with_ansi(false);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    Some(guard)
}
