//! Native `winio` desktop frontend for Rekesz.
//!
//! ## Qt 6 Destructor Ordering Invariant
//! Every `Component` struct that owns a parent `Window`, `Dialog`, or container
//! declares child widgets **before** the parent widget so Rust drops children
//! first.

pub mod activity_drawer;
pub mod app_window;
pub mod async_bridge;
pub mod canvas_cache;
pub mod develop_inspector;
pub mod develop_view;
pub mod dialogs;
pub mod image_viewer;
pub mod import_view;
pub mod map_view;
pub mod menu_bar;
pub mod people_view;
pub mod scanner_platen;
#[cfg(feature = "screenshot-tour")]
pub mod screenshot_tour;
pub mod stories_view;
pub mod thumbnail_grid;

use anyhow::Result;
use winio::prelude::*;

use rekesz::config::Config;

pub fn run_app(config: Config) -> Result<()> {
    let app = App::builder().name("rekesz").build()?;
    app.block_on(app_window::AppWindow::run_until_event(config))?;
    Ok(())
}
