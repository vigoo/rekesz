//! Lightweight tracing for background scheduling, for post-hoc analysis of
//! "why does nothing move" reports.
//!
//! Two levels:
//! - **Slow events** are always logged (stderr + `trace.log` in the cache
//!   directory): admission waits longer than a few seconds, foreground
//!   gating, inventory passes, face jobs that take or fail abnormally.
//!   Healthy operation produces almost none of these, so the log stays
//!   near-empty until something is actually wrong.
//! - **Verbose events** (stage transitions, acquisitions) are logged only
//!   when `REKESZ_TRACE=1` is set; they are per-file chatty.
//!
//! Lines are `HH:MM:SS.mmm [thread] facility: message`.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

struct TraceSink {
    path: PathBuf,
    file: Option<File>,
    written_bytes: u64,
}

static OUTPUT_SINK: OnceLock<Mutex<TraceSink>> = OnceLock::new();
static VERBOSE: OnceLock<bool> = OnceLock::new();

const MAX_TRACE_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// Point tracing at the cache directory and read the verbosity flag. Safe to
/// call once at startup; without it, tracing goes to stderr only.
pub fn init(cache_root: &std::path::Path) {
    let _ = std::fs::create_dir_all(cache_root);
    let path = cache_root.join("trace.log");
    let _ = VERBOSE.set(
        std::env::var("REKESZ_TRACE")
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false),
    );
    let _ = OUTPUT_SINK.set(Mutex::new(open_sink(path)));
}

fn open_sink(path: PathBuf) -> TraceSink {
    let existing_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let truncate = existing_len > MAX_TRACE_FILE_BYTES;
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(!truncate)
        .truncate(truncate)
        .open(&path)
        .ok();
    TraceSink {
        path,
        file,
        written_bytes: if truncate { 0 } else { existing_len },
    }
}

fn verbose_enabled() -> bool {
    VERBOSE.get().copied().unwrap_or(false)
}

/// Verbose-only event; empty unless `REKESZ_TRACE=1`.
pub fn event(message: &str) {
    if verbose_enabled() {
        emit(message);
    }
}

/// Always-logged event: reserved for slow or anomalous behavior.
pub fn slow_event(message: &str) {
    emit(message);
}

fn emit(message: &str) {
    let thread = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_owned();
    let line = format!(
        "{} [{thread}] {message}\n",
        chrono::Local::now().format("%H:%M:%S%.3f")
    );
    eprint!("{line}");
    if let Some(sink) = OUTPUT_SINK.get() {
        let mut sink = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let line_bytes = line.as_bytes();
        if sink.written_bytes.saturating_add(line_bytes.len() as u64) > MAX_TRACE_FILE_BYTES {
            sink.file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&sink.path)
                .ok();
            sink.written_bytes = 0;
        } else if sink.file.is_none() {
            sink.file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&sink.path)
                .ok();
        }
        if let Some(file) = sink.file.as_mut()
            && file.write_all(line_bytes).is_ok()
        {
            sink.written_bytes = sink.written_bytes.saturating_add(line_bytes.len() as u64);
        }
    }
}

/// Human duration for trace lines ("0.4s", "12.3s", "4m2.0s").
pub fn secs(duration: Duration) -> String {
    let tenths = (duration.as_secs_f64() * 10.0).round() as u64;
    if tenths >= 600 {
        let minutes = tenths / 600;
        let rem = tenths % 600;
        format!("{minutes}m{}.{}s", rem / 10, rem % 10)
    } else {
        format!("{}.{}s", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
