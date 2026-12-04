use super::secs;
use std::time::Duration;
use test_r::test;

#[test]
fn durations_format_for_trace_lines() {
    assert_eq!(secs(Duration::from_millis(400)), "0.4s");
    assert_eq!(secs(Duration::from_millis(12_340)), "12.3s");
    assert_eq!(secs(Duration::from_secs(242)), "4m2.0s");
    assert_eq!(secs(Duration::from_millis(59_960)), "1m0.0s");
    assert_eq!(secs(Duration::from_millis(119_960)), "2m0.0s");
}

#[cfg(windows)]
#[test]
fn windows_exception_names_cover_callback_and_access_violations() {
    assert_eq!(
        super::win_diag::exception_name(0xC000_0005),
        "ACCESS_VIOLATION"
    );
    assert_eq!(
        super::win_diag::exception_name(0xC000_041D),
        "FATAL_USER_CALLBACK_EXCEPTION"
    );
    assert_eq!(super::win_diag::exception_name(0x1234_5678), "UNKNOWN");
}

#[test]
fn append_crash_log_file_creates_appends_and_respects_size_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("nested").join("crash.log");

    super::append_crash_log_file(&path, "first\n", true);
    super::append_crash_log_file(&path, "second\n", true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\nsecond\n");

    // Simulate a log right near the cap: writing a header with `allow_truncate:
    // true` followed by a backtrace with `allow_truncate: false` must NOT wipe
    // out the header when the backtrace crosses the cap boundary.
    let near_cap = "x".repeat((super::MAX_CRASH_LOG_BYTES as usize) - 16);
    std::fs::write(&path, &near_cap).unwrap();
    super::append_crash_log_file(&path, "hdr\n", true);
    super::append_crash_log_file(&path, "backtrace-exceeding-cap\n", false);
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.ends_with("hdr\nbacktrace-exceeding-cap\n"));

    // The next new crash entry with `allow_truncate: true` rotates cleanly.
    super::append_crash_log_file(&path, "after-cap\n", true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "after-cap\n");
}

#[test]
fn crash_report_guard_is_per_thread() {
    let _main_guard = super::CrashReportGuard::try_enter().expect("main enters");
    // Same thread re-entry is blocked.
    assert!(super::CrashReportGuard::try_enter().is_none());
    // A concurrent thread is NOT blocked by another thread's crash report.
    let other_entered = std::thread::spawn(|| super::CrashReportGuard::try_enter().is_some())
        .join()
        .unwrap();
    assert!(other_entered);
}
