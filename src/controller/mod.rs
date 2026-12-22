//! UI-framework-agnostic controller layer for Rekesz.
//!
//! All state machines, selection math, demand scheduling helpers, validation
//! rules, and coordinate projections live here with zero `gpui` or `winio`
//! dependencies so both UI frontends (and fast pure-Rust unit tests) share
//! identical behavior.

pub mod album_move;
pub mod develop;
pub mod ensure_thumbnails;
pub mod grid;
pub mod import;
pub mod library;
pub mod maintenance;
pub mod map;
pub mod people;
pub mod selections;
pub mod settings;
pub mod stories;

use crate::scheduler::DemandScopeId;

pub const IMAGE_SCOPE: DemandScopeId = DemandScopeId(1);
pub const GRID_SCOPE: DemandScopeId = DemandScopeId(2);
pub const NEAR_GRID_SCOPE: DemandScopeId = DemandScopeId(3);
pub const IDLE_PREFETCH_SCOPE: DemandScopeId = DemandScopeId(4);
pub const FOCUSED_PREFETCH_SCOPE: DemandScopeId = DemandScopeId(5);
pub const IMAGE_PREFETCH_SCOPE: DemandScopeId = DemandScopeId(6);
pub const MAP_CARD_SCOPE: DemandScopeId = DemandScopeId(7);
pub const PEOPLE_SCOPE: DemandScopeId = DemandScopeId(8);
pub const IMPORT_SCOPE: DemandScopeId = DemandScopeId(9);
pub const TRIAGE_SCOPE: DemandScopeId = DemandScopeId(10);
pub const IMPORT_IDLE_SCOPE: DemandScopeId = DemandScopeId(11);
pub const STORY_PICKER_SCOPE: DemandScopeId = DemandScopeId(12);
pub const STORY_STRIP_SCOPE: DemandScopeId = DemandScopeId(13);
pub const ENSURE_THUMBNAILS_SCOPE: DemandScopeId = DemandScopeId(14);
/// Demand scope for the press-and-hold quick preview overlay in selection
/// editor mode. Runs at `JobPriority::INTERACTIVE`, pins its active preview
/// key in `PreviewCache` while visible, and is cleared immediately on mouse
/// release, `Esc`, or any view/selection-mode transition.
pub const QUICK_PREVIEW_SCOPE: DemandScopeId = DemandScopeId(15);
/// Demand scope for the active photo (and baseline comparison) in Develop mode.
/// Runs at `JobPriority::INTERACTIVE`; cleared on mode exit.
pub const DEVELOP_IMAGE_SCOPE: DemandScopeId = DemandScopeId(16);
/// Demand scope for visible/nearby thumbnails in the Develop mode bottom filmstrip.
/// Runs at `JobPriority::VISIBLE`; cleared on mode exit.
pub const DEVELOP_STRIP_SCOPE: DemandScopeId = DemandScopeId(17);

pub const ACTIVITY_DOCK_HEIGHT: f32 = 27.0;
pub const ACTIVITY_DRAWER_BOTTOM_OFFSET: f32 = 30.0;
pub const ACTIVITY_DRAWER_HEIGHT: f32 = 368.0;

pub use album_move::*;
pub use develop::*;
pub use ensure_thumbnails::*;
pub use grid::*;
pub use import::*;
pub use library::*;
pub use maintenance::*;
pub use map::*;
pub use people::*;
pub use selections::*;
pub use settings::*;
pub use stories::*;

#[cfg(test)]
mod tests;
