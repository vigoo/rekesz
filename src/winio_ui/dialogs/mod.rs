//! Native modal `Dialog` components (`winio` M5).
//!
//! All dialogs place `dialog: Child<Dialog>` as their **last** struct field so
//! child widgets drop before the parent `QDialog` / `HWND` / `NSWindow`.

pub mod album_move;
pub mod cache_stats;
pub mod export;
pub mod import_dialogs;
pub mod lightroom;
pub mod people_ops;
pub mod selection_crud;
pub mod settings;
pub mod story_dialogs;
