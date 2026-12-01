# Repository Instructions

## Rust quality gates

After every source or configuration change:

1. Run `cargo fmt --all -- --check`.
2. Run `cargo clippy --all-targets --all-features -- -D warnings`.
3. Run the relevant tests. For changes affecting Rust behavior, run `cargo test`.

Do not consider the work complete while any required command fails. If formatting is
needed, run `cargo fmt --all` and then rerun the formatting check. Fix Clippy
warnings in the code; do not suppress them with broad `#[allow]` attributes unless
the exception is necessary and documented.

## UI work

UI changes follow `design/ui-guidelines.md` — design tokens, control idioms,
layout rules, keyboard conventions, `debug_selector` coverage, and the testing
requirements for every surface you touch (per-area matrix in
`ui-redesign-plan.md` § "UI testing strategy"). A UI change without tests for
the surfaces it modifies is incomplete.

## Concurrency & scheduling

All background work must respect the unified scheduling architecture:

1. **Use `ResourceBroker` and `TaskGuard`:** Heavy CPU, RAW decode, disk I/O, or
   SQLite background tasks must acquire permits from `ResourceBroker` at the
   appropriate `TaskPriority` tier and register a RAII `TaskGuard` via
   `broker.track_task(...)` so the Activity drawer stays accurate and cancellable.
2. **Do not add ad-hoc thread pools:** Reuse `scheduler::shared_compute_pool()`
   for bounded pure CPU compute (never acquiring `ResourceBroker` permits *inside*
   `shared_compute_pool().install(...)`). Adding a new `ThreadPoolBuilder` or
   `std::thread::Builder`/`spawn` outside the audited allowlist fails
   `thread_and_pool_spawns_stay_within_audited_allowlist`.
3. **Maintenance must yield promptly:** Durable maintenance tasks must run under
   `MaintenanceAdmission` and call `checkpoint()` in small batches (never
   multi-second un-checkpointed disk/CPU loops), and must not block GPUI's
   `background_executor` on `run_maintenance(...)`.
4. **Header-first metadata reads:** Directory-wide scans and metadata readers
   must use lightweight streaming header parsers (e.g. `exif_metadata`) before
   invoking full image/RAW decoders (`rawler`, `libheif`), and must not open the
   same file twice in a hot loop.
5. **Preserve `Interactive` responsiveness:** Any new `RenderScheduler` scope
   must define its priority tier, eviction/pinning policy, and cleanup on view
   or mode exit. Keep background tiers (`< Visible`) yielding to active
   `Interactive` work.
