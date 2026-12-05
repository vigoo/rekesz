#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(test, allow(dead_code, unused_imports))]

mod winio_ui;

#[cfg(not(test))]
fn main() -> std::process::ExitCode {
    use rekesz::trace;

    trace::attach_parent_console();
    trace::install_crash_handlers();

    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            trace::record_fatal_error(&error);
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(test))]
fn run() -> anyhow::Result<()> {
    use rekesz::{config, rendering, trace};
    let config = config::from_env()?;
    trace::init(&config.settings.cache_root);
    trace::slow_event(&format!(
        "startup (winio): library {} · render workers {} · raw workers {} · face workers {} · logs {} (crashes: {})",
        config.settings.root.display(),
        config.settings.job_parallelism,
        config.settings.raw_parallelism,
        config.settings.face_workers,
        config.settings.cache_root.join("trace.log").display(),
        trace::crash_log_path().display(),
    ));
    rendering::assert_hevc_decoder_available()?;
    winio_ui::run_app(config)
}

#[cfg(test)]
test_r::enable!();
