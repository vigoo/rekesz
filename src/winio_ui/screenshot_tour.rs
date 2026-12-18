//! Screenshot tour harness (`#[cfg(feature = "screenshot-tour")]`) for
//! `scripts/screenshot-tour.sh` AND unattended in-process Qt self-capture
//! (`REKESZ_SHOT_SELF_CAPTURE=/path/to/dir`).
//!
//! - Interactive script mode (`REKESZ_SHOT_TOUR=1`): emits
//!   `REKESZ_SHOT_READY:<id>` + `REKESZ_SHOT_SETTLE:<ms>` (or
//!   `REKESZ_SHOT_SKIP:<id>`) on stdout and parks on a `NEXT` line from stdin
//!   via `compio::runtime::spawn_blocking`.
//! - Self-capture mode (`REKESZ_SHOT_SELF_CAPTURE=<dir>`): automatically
//!   steps through every main-window surface, waits `settle_ms` for Qt layout
//!   and thumbnail/map renders, saves each window via `Window::grab_png`, and
//!   captures every modal `Dialog` via `App::grab_active_dialog_png` with zero
//!   focus stealing.

use std::{
    io::{BufRead, Write},
    path::PathBuf,
    time::Duration,
};

use futures::channel::mpsc;

/// Directory for unattended in-process PNG self-capture, if configured.
pub fn self_capture_dir() -> Option<PathBuf> {
    std::env::var_os("REKESZ_SHOT_SELF_CAPTURE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Whether the screenshot tour harness is active for this process.
pub fn tour_enabled() -> bool {
    self_capture_dir().is_some()
        || std::env::var_os("REKESZ_SHOT_TOUR")
            .map(|value| value == "1")
            .unwrap_or(false)
}

fn suite() -> &'static str {
    match std::env::var("REKESZ_SHOT_SUITE").as_deref() {
        Ok("scratch") => "scratch",
        _ => "real",
    }
}

/// While the tour runs against the real library, write actions that copy files
/// into the library or create folders in it are refused so the catalog stays
/// provably untouched.
pub fn real_suite_tour_active() -> bool {
    tour_enabled() && suite() == "real"
}

#[derive(Clone, Debug, Default)]
pub struct TourContext {
    pub demo_dir: Option<PathBuf>,
    pub empty_dir: Option<PathBuf>,
}

impl TourContext {
    pub fn from_env() -> Self {
        Self {
            demo_dir: env_dir("REKESZ_SHOT_DIR"),
            empty_dir: env_dir("REKESZ_SHOT_EMPTY_DIR"),
        }
    }
}

fn env_dir(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TourStepKind {
    GridInitial,
    GridDemo,
    GridEmptyFolders,
    GridSelection,
    ViewerFit,
    ViewerOneToOne,
    DevelopInspector,
    ImportSources,
    ImportListing,
    ScannerPanel,
    MapView,
    PeopleOverview,
    StoriesIndex,
    StoryStudio,
    JobQueuePanel,
    GridFinal,
    CaptureDialogs,
}

#[derive(Clone, Copy, Debug)]
pub struct TourStep {
    pub id: &'static str,
    pub kind: TourStepKind,
    pub settle_ms: u64,
}

pub struct TourRunner {
    pub context: TourContext,
    pub capture_dir: Option<PathBuf>,
    steps: Vec<TourStep>,
    index: usize,
}

impl TourRunner {
    pub fn new() -> Self {
        let capture_dir = self_capture_dir();
        if capture_dir.is_some() {
            winio::prelude::App::enable_window_capture();
        }
        let steps = if capture_dir.is_some() {
            self_capture_steps()
        } else {
            match suite() {
                "scratch" => scratch_steps(),
                _ => real_steps(),
            }
        };
        Self {
            context: TourContext::from_env(),
            capture_dir,
            steps,
            index: 0,
        }
    }

    pub fn next_step(&mut self) -> Option<TourStep> {
        let step = self.steps.get(self.index).copied()?;
        self.index += 1;
        Some(step)
    }
}

fn self_capture_steps() -> Vec<TourStep> {
    vec![
        TourStep {
            id: "grid-initial",
            kind: TourStepKind::GridInitial,
            settle_ms: 900,
        },
        TourStep {
            id: "grid-selection",
            kind: TourStepKind::GridSelection,
            settle_ms: 400,
        },
        TourStep {
            id: "grid-empty-folders",
            kind: TourStepKind::GridEmptyFolders,
            settle_ms: 400,
        },
        TourStep {
            id: "viewer-fit",
            kind: TourStepKind::ViewerFit,
            settle_ms: 900,
        },
        TourStep {
            id: "viewer-1to1",
            kind: TourStepKind::ViewerOneToOne,
            settle_ms: 500,
        },
        TourStep {
            id: "develop-inspector",
            kind: TourStepKind::DevelopInspector,
            settle_ms: 400,
        },
        TourStep {
            id: "import-open",
            kind: TourStepKind::ImportSources,
            settle_ms: 400,
        },
        TourStep {
            id: "import-listing",
            kind: TourStepKind::ImportListing,
            settle_ms: 900,
        },
        TourStep {
            id: "scanner-panel",
            kind: TourStepKind::ScannerPanel,
            settle_ms: 400,
        },
        TourStep {
            id: "map-view",
            kind: TourStepKind::MapView,
            settle_ms: 900,
        },
        TourStep {
            id: "people-overview",
            kind: TourStepKind::PeopleOverview,
            settle_ms: 600,
        },
        TourStep {
            id: "stories-index",
            kind: TourStepKind::StoriesIndex,
            settle_ms: 500,
        },
        TourStep {
            id: "story-studio",
            kind: TourStepKind::StoryStudio,
            settle_ms: 700,
        },
        TourStep {
            id: "job-queue-panel",
            kind: TourStepKind::JobQueuePanel,
            settle_ms: 400,
        },
        TourStep {
            id: "grid-final",
            kind: TourStepKind::GridFinal,
            settle_ms: 400,
        },
        TourStep {
            id: "dialogs",
            kind: TourStepKind::CaptureDialogs,
            settle_ms: 150,
        },
    ]
}

fn real_steps() -> Vec<TourStep> {
    vec![
        TourStep {
            id: "grid-initial",
            kind: TourStepKind::GridInitial,
            settle_ms: 1500,
        },
        TourStep {
            id: "grid-demo",
            kind: TourStepKind::GridDemo,
            settle_ms: 4000,
        },
        TourStep {
            id: "grid-selection",
            kind: TourStepKind::GridSelection,
            settle_ms: 1500,
        },
        TourStep {
            id: "viewer-fit",
            kind: TourStepKind::ViewerFit,
            settle_ms: 2000,
        },
        TourStep {
            id: "viewer-1to1",
            kind: TourStepKind::ViewerOneToOne,
            settle_ms: 1500,
        },
        TourStep {
            id: "develop-inspector",
            kind: TourStepKind::DevelopInspector,
            settle_ms: 800,
        },
        TourStep {
            id: "import-sources",
            kind: TourStepKind::ImportSources,
            settle_ms: 800,
        },
        TourStep {
            id: "import-listing",
            kind: TourStepKind::ImportListing,
            settle_ms: 1500,
        },
        TourStep {
            id: "scanner-panel",
            kind: TourStepKind::ScannerPanel,
            settle_ms: 800,
        },
        TourStep {
            id: "map-view",
            kind: TourStepKind::MapView,
            settle_ms: 2000,
        },
        TourStep {
            id: "people-triage-queue",
            kind: TourStepKind::PeopleOverview,
            settle_ms: 1500,
        },
        TourStep {
            id: "stories-index",
            kind: TourStepKind::StoriesIndex,
            settle_ms: 1000,
        },
        TourStep {
            id: "story-studio",
            kind: TourStepKind::StoryStudio,
            settle_ms: 1200,
        },
        TourStep {
            id: "job-queue-panel",
            kind: TourStepKind::JobQueuePanel,
            settle_ms: 800,
        },
        TourStep {
            id: "grid-final",
            kind: TourStepKind::GridFinal,
            settle_ms: 800,
        },
    ]
}

fn scratch_steps() -> Vec<TourStep> {
    vec![
        TourStep {
            id: "grid-initial",
            kind: TourStepKind::GridInitial,
            settle_ms: 1000,
        },
        TourStep {
            id: "grid-empty-folders",
            kind: TourStepKind::GridEmptyFolders,
            settle_ms: 800,
        },
        TourStep {
            id: "import-sources",
            kind: TourStepKind::ImportSources,
            settle_ms: 800,
        },
        TourStep {
            id: "import-listing",
            kind: TourStepKind::ImportListing,
            settle_ms: 1200,
        },
        TourStep {
            id: "scanner-panel",
            kind: TourStepKind::ScannerPanel,
            settle_ms: 800,
        },
        TourStep {
            id: "map-view",
            kind: TourStepKind::MapView,
            settle_ms: 1200,
        },
        TourStep {
            id: "people-triage-queue",
            kind: TourStepKind::PeopleOverview,
            settle_ms: 1000,
        },
        TourStep {
            id: "stories-index",
            kind: TourStepKind::StoriesIndex,
            settle_ms: 900,
        },
        TourStep {
            id: "story-studio",
            kind: TourStepKind::StoryStudio,
            settle_ms: 1000,
        },
        TourStep {
            id: "job-queue-panel",
            kind: TourStepKind::JobQueuePanel,
            settle_ms: 800,
        },
        TourStep {
            id: "grid-final",
            kind: TourStepKind::GridFinal,
            settle_ms: 600,
        },
    ]
}

pub fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

/// Schedules a delayed message back to the UI component.
pub fn schedule_after<M: Send + 'static>(tx: mpsc::UnboundedSender<M>, delay: Duration, msg: M) {
    compio::runtime::spawn(async move {
        compio::time::sleep(delay).await;
        let _ = tx.unbounded_send(msg);
    })
    .detach();
}

/// Waits for a `NEXT` line on stdin on `compio`'s blocking pool, then posts
/// `msg` back to the UI component. If stdin closes, posts `eof_msg`.
pub fn wait_for_next<M: Send + 'static>(tx: mpsc::UnboundedSender<M>, msg: M, eof_msg: M) {
    compio::runtime::spawn(async move {
        let got_next = compio::runtime::spawn_blocking(|| {
            let stdin = std::io::stdin();
            let mut lock = stdin.lock();
            let mut buf = String::new();
            loop {
                buf.clear();
                match lock.read_line(&mut buf) {
                    Ok(0) | Err(_) => return false,
                    Ok(_) => {
                        if buf.trim().eq_ignore_ascii_case("next") {
                            return true;
                        }
                    }
                }
            }
        })
        .await
        .unwrap_or(false);
        let _ = tx.unbounded_send(if got_next { msg } else { eof_msg });
    })
    .detach();
}
