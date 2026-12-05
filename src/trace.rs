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

use std::backtrace::Backtrace;
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, OnceLock, TryLockError};
use std::time::Duration;

struct TraceSink {
    path: PathBuf,
    file: Option<File>,
    written_bytes: u64,
}

static OUTPUT_SINK: OnceLock<Mutex<TraceSink>> = OnceLock::new();
static CRASH_LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static CRASH_HANDLERS_INSTALLED: Once = Once::new();
static TLS_TEARDOWN_CRASH_ENTERED: AtomicBool = AtomicBool::new(false);
static VERBOSE: OnceLock<bool> = OnceLock::new();

thread_local! {
    static IN_CRASH_REPORT: Cell<bool> = const { Cell::new(false) };
}

const MAX_TRACE_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_CRASH_LOG_BYTES: u64 = 8 * 1024 * 1024;

/// On Windows release builds (`windows_subsystem = "windows"`), attach to the
/// parent console (e.g. PowerShell or cmd) when stdout/stderr are not already
/// redirected to a pipe or file, so logs and crash reports appear in the
/// terminal that launched the app. Harmless no-op when launched from Explorer
/// or on non-Windows platforms.
pub fn attach_parent_console() {
    #[cfg(windows)]
    win_diag::attach_parent_console();
}

enum CrashReportGuard {
    ThreadLocal,
    FallbackGlobal,
}

impl CrashReportGuard {
    fn try_enter() -> Option<Self> {
        match IN_CRASH_REPORT.try_with(|flag| {
            if flag.get() {
                false
            } else {
                flag.set(true);
                true
            }
        }) {
            Ok(true) => Some(Self::ThreadLocal),
            Ok(false) => None,
            Err(_) => TLS_TEARDOWN_CRASH_ENTERED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .ok()
                .map(|_| Self::FallbackGlobal),
        }
    }
}

impl Drop for CrashReportGuard {
    fn drop(&mut self) {
        match self {
            Self::ThreadLocal => {
                let _ = IN_CRASH_REPORT.try_with(|flag| flag.set(false));
            }
            Self::FallbackGlobal => {
                TLS_TEARDOWN_CRASH_ENTERED.store(false, Ordering::Release);
            }
        }
    }
}

fn safe_thread_name() -> String {
    std::panic::catch_unwind(|| {
        std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_owned()
    })
    .unwrap_or_else(|_| "<teardown>".to_owned())
}

/// Installs the global panic hook and (on Windows) top-level SEH unhandled
/// exception filter so panics and native crashes always write a backtrace to
/// stderr, `trace.log`, and `crash.log`. Safe to call multiple times.
pub fn install_crash_handlers() {
    CRASH_HANDLERS_INSTALLED.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let Some(_guard) = CrashReportGuard::try_enter() else {
                return;
            };
            let thread_name = safe_thread_name();
            let location = info
                .location()
                .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
                .unwrap_or_else(|| "<unknown location>".to_owned());
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "<non-string panic payload>".to_owned()
            };
            let backtrace = Backtrace::force_capture();
            let report = format!(
                "=== PANIC at {} ===\nthread: {thread_name}\nlocation: {location}\nmessage: {payload}\nbacktrace:\n{backtrace}\n",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f")
            );
            write_crash_report(&report);
        }));

        #[cfg(windows)]
        win_diag::install_unhandled_exception_filter();
    });
}

/// Returns the active `crash.log` path (in the configured cache directory if
/// [`init`] has been called, otherwise in the system temp directory).
pub fn crash_log_path() -> PathBuf {
    CRASH_LOG_PATH
        .get()
        .cloned()
        .unwrap_or_else(|| std::env::temp_dir().join("rekesz-crash.log"))
}

/// Logs a fatal top-level `main()` error to stderr, `trace.log`, and
/// `crash.log` so errors are never silently lost on Windows GUI builds.
pub fn record_fatal_error(error: &anyhow::Error) {
    let Some(_guard) = CrashReportGuard::try_enter() else {
        return;
    };
    let report = format!(
        "=== FATAL ERROR at {} ===\n{error:?}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f")
    );
    write_crash_report(&report);
}

fn append_crash_log_file(crash_path: &Path, text: &str, allow_truncate: bool) {
    if let Some(parent) = crash_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let existing_len = std::fs::metadata(crash_path).map(|m| m.len()).unwrap_or(0);
    let truncate =
        allow_truncate && existing_len.saturating_add(text.len() as u64) > MAX_CRASH_LOG_BYTES;
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .write(true)
        .append(!truncate)
        .truncate(truncate)
        .open(crash_path)
    {
        let _ = file.write_all(text.as_bytes());
        let _ = file.flush();
    }
}

fn write_crash_report(report: &str) {
    let crash_path = crash_log_path();
    append_crash_log_file(&crash_path, report, true);
    emit_inner(report.trim_end(), true, true);
    let notice = format!("[rekesz] crash report saved to {}\n", crash_path.display());
    write_stderr_nonblocking(notice.as_bytes(), true);
}

fn write_stderr_nonblocking(bytes: &[u8], nonblocking: bool) {
    #[cfg(windows)]
    if nonblocking {
        win_diag::write_stderr_raw(bytes);
        return;
    }
    #[cfg(not(windows))]
    let _ = nonblocking;
    let _ = std::io::stderr().write_all(bytes);
    let _ = std::io::stderr().flush();
}

/// Point tracing at the cache directory and read the verbosity flag. Safe to
/// call once at startup; without it, tracing goes to stderr only.
pub fn init(cache_root: &Path) {
    let _ = std::fs::create_dir_all(cache_root);
    let path = cache_root.join("trace.log");
    let _ = CRASH_LOG_PATH.set(cache_root.join("crash.log"));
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
        emit_inner(message, false, false);
    }
}

/// Always-logged event: reserved for slow or anomalous behavior.
pub fn slow_event(message: &str) {
    emit_inner(message, true, false);
}

fn emit_inner(message: &str, flush: bool, nonblocking_sink: bool) {
    let thread = safe_thread_name();
    let line = format!(
        "{} [{thread}] {message}\n",
        chrono::Local::now().format("%H:%M:%S%.3f")
    );
    if nonblocking_sink {
        write_stderr_nonblocking(line.as_bytes(), true);
    } else {
        let _ = std::io::stderr().write_all(line.as_bytes());
        if flush {
            let _ = std::io::stderr().flush();
        }
    }
    if let Some(sink) = OUTPUT_SINK.get() {
        let mut sink = if nonblocking_sink {
            match sink.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            }
        } else {
            sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
        };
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
            if flush {
                let _ = file.flush();
            }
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

#[cfg(windows)]
mod win_diag {
    use std::backtrace::Backtrace;
    use std::ffi::c_void;

    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
    const FILE_TYPE_UNKNOWN: u32 = 0;
    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    #[repr(C)]
    struct ExceptionRecord {
        exception_code: u32,
        exception_flags: u32,
        exception_record: *const ExceptionRecord,
        exception_address: *const c_void,
        number_parameters: u32,
        exception_information: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        exception_record: *const ExceptionRecord,
        context_record: *const c_void,
    }

    type TopLevelExceptionFilter =
        unsafe extern "system" fn(exception_info: *const ExceptionPointers) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn GetCurrentThreadId() -> u32;
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn GetFileType(h_file: *mut c_void) -> u32;
        fn WriteFile(
            h_file: *mut c_void,
            lp_buffer: *const u8,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn SetThreadStackGuarantee(stack_size_in_bytes: *mut u32) -> i32;
        fn SetUnhandledExceptionFilter(
            lp_top_level_exception_filter: Option<TopLevelExceptionFilter>,
        ) -> Option<TopLevelExceptionFilter>;
    }

    pub(super) fn write_stderr_raw(bytes: &[u8]) {
        // SAFETY: Direct `WriteFile` to `STD_ERROR_HANDLE` bypasses Rust's
        // `std::io::stderr()` mutex so crash reporting cannot deadlock if
        // another thread owns the stderr lock.
        unsafe {
            let handle = GetStdHandle(STD_ERROR_HANDLE);
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return;
            }
            let mut offset = 0usize;
            while offset < bytes.len() {
                let chunk = (bytes.len() - offset).min(u32::MAX as usize) as u32;
                let mut written = 0u32;
                if WriteFile(
                    handle,
                    bytes.as_ptr().add(offset),
                    chunk,
                    &mut written,
                    std::ptr::null_mut(),
                ) == 0
                    || written == 0
                {
                    break;
                }
                offset += written as usize;
            }
        }
    }

    fn is_unattached(std_handle_id: u32) -> bool {
        // SAFETY: `GetStdHandle` and `GetFileType` are thread-safe kernel32
        // queries for standard handle validity.
        unsafe {
            let handle = GetStdHandle(std_handle_id);
            handle.is_null()
                || handle == INVALID_HANDLE_VALUE
                || GetFileType(handle) == FILE_TYPE_UNKNOWN
        }
    }

    pub(super) fn attach_parent_console() {
        if is_unattached(STD_OUTPUT_HANDLE) || is_unattached(STD_ERROR_HANDLE) {
            // SAFETY: `AttachConsole(ATTACH_PARENT_PROCESS)` safely returns 0
            // when there is no parent console and preserves redirected handles.
            unsafe {
                let _ = AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
    }

    pub(super) fn install_unhandled_exception_filter() {
        // Reserve 64 KiB of emergency stack on the main thread so even a
        // `STACK_OVERFLOW` (`0xC00000FD`) has enough room to flush a crash
        // report and capture a backtrace before terminating.
        let mut guarantee_bytes: u32 = 64 * 1024;
        // SAFETY: `SetThreadStackGuarantee` takes a valid mutable `u32` pointer
        // and registers a process-wide SEH fallback handler with static lifetime.
        unsafe {
            let _ = SetThreadStackGuarantee(&mut guarantee_bytes);
            let _ = SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
        }
    }

    pub(super) fn exception_name(code: u32) -> &'static str {
        match code {
            0xC000_0005 => "ACCESS_VIOLATION",
            0xC000_001D => "ILLEGAL_INSTRUCTION",
            0xC000_0094 => "INTEGER_DIVIDE_BY_ZERO",
            0xC000_00FD => "STACK_OVERFLOW",
            0xC000_0409 => "STACK_BUFFER_OVERRUN",
            0xC000_041D => "FATAL_USER_CALLBACK_EXCEPTION",
            0x8000_0003 => "BREAKPOINT",
            _ => "UNKNOWN",
        }
    }

    unsafe extern "system" fn unhandled_exception_filter(
        exception_info: *const ExceptionPointers,
    ) -> i32 {
        // Prevent recursive re-entry on this thread if formatting or backtrace
        // symbolication faults again during a corrupted-state crash.
        let Some(_guard) = super::CrashReportGuard::try_enter() else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let (code, flags, address) = if exception_info.is_null() {
            (0, 0, std::ptr::null())
        } else {
            // SAFETY: Windows guarantees `exception_info` points to valid
            // `EXCEPTION_POINTERS` during the filter callback.
            let record_ptr = unsafe { (*exception_info).exception_record };
            if record_ptr.is_null() {
                (0, 0, std::ptr::null())
            } else {
                // SAFETY: Non-null `EXCEPTION_RECORD` provided by Windows SEH.
                let record = unsafe { &*record_ptr };
                (
                    record.exception_code,
                    record.exception_flags,
                    record.exception_address,
                )
            }
        };
        // SAFETY: `GetCurrentThreadId` requires no TLS and cannot panic.
        let tid = unsafe { GetCurrentThreadId() };
        // Flush the minimal crash header BEFORE capturing a backtrace so the
        // exception code and fault address survive even if unwinding faults.
        let header = format!(
            "=== WINDOWS UNHANDLED EXCEPTION at {} ===\nthread_id: {tid}\ncode: 0x{code:08X} ({})\nflags: 0x{flags:08X}\naddress: {address:p}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            exception_name(code),
        );
        let crash_path = super::crash_log_path();
        super::append_crash_log_file(&crash_path, &header, true);
        super::emit_inner(header.trim_end(), true, true);

        let backtrace = Backtrace::force_capture();
        let bt_section = format!("backtrace:\n{backtrace}\n");
        // Never truncate between the header and backtrace of the same crash.
        super::append_crash_log_file(&crash_path, &bt_section, false);
        super::emit_inner(bt_section.trim_end(), true, true);
        let notice = format!("[rekesz] crash report saved to {}\n", crash_path.display());
        write_stderr_raw(notice.as_bytes());
        EXCEPTION_CONTINUE_SEARCH
    }
}

#[cfg(test)]
#[path = "trace_tests.rs"]
mod tests;
