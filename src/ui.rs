//! Shared UI design tokens and `winio` palette / typography helpers.
//!
//! Native OS controls (menus, toolbars, tree, splitters, dialogs, popovers)
//! inherit OS-native light/dark chrome via [`SystemColors`]. Photo surfaces
//! (thumbnail grid, 1:1 viewer, people triage, scanner platen) always render
//! over neutral dark photo mats ([`CANVAS_DEEP`] / [`CANVAS`]) so tonal and
//! color judgment stays unbiased across OS themes.

use winio::prelude::*;

pub use crate::controller::format_bytes;

/// Photo canvas (the darkest background; images sit on this).
pub const CANVAS_DEEP: u32 = 0x0b0d10;
/// Secondary photo canvas background (tile mat, subtle grid backdrop).
pub const CANVAS: u32 = 0x101318;
/// Dark surface for photo tiles & canvas overlays.
pub const PANEL: u32 = 0x171b22;
/// Inset dark panel background.
pub const PANEL_SUNK: u32 = 0x14171d;
/// Subtle dark border on photo surfaces.
pub const BORDER: u32 = 0x23262e;
pub const BORDER_STRONG: u32 = 0x2c3340;
/// Photo-canvas text tokens.
pub const TEXT: u32 = 0xcdd3dc;
pub const TEXT_DIM: u32 = 0x8b93a0;
pub const TEXT_FAINT: u32 = 0x5c6470;
pub const TEXT_EMPHASIS: u32 = 0xeef2f8;
/// Semantic status colors.
pub const ACCENT: u32 = 0x4f7cd9;
pub const SUCCESS: u32 = 0x3e7d4f;
pub const DANGER: u32 = 0xa04b42;
pub const CAPACITY_WARN: u32 = 0xc06052;
pub const ERROR_TEXT: u32 = 0xe8a598;
/// Translucent dark overlay badge on photos.
pub const FLOATING_BAR: u32 = 0x202630ee;
/// Translucent dark scrim behind the hold-to-preview photo card.
pub const PREVIEW_SCRIM: u32 = 0x0b0d10cc;
/// Subtle outer drop-shadow halo behind elevated canvas preview cards.
pub const PREVIEW_SHADOW: u32 = 0x00000066;

/// Standard header row height in logical pixels.
pub const HEADER_HEIGHT: f64 = 44.0;

/// Converts a 24-bit `0xRRGGBB` hex token to an opaque [`Color`].
#[inline]
pub const fn rgb(hex: u32) -> Color {
    Color::new(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
        255,
    )
}

/// Converts a 32-bit `0xRRGGBBAA` hex token to a [`Color`].
#[inline]
pub const fn rgba(hex: u32) -> Color {
    Color::new(
        ((hex >> 24) & 0xff) as u8,
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

/// Live OS palette combined with Rekesz's dark photo-canvas tokens.
#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub system: SystemColors,
    pub dark: bool,
}

impl ThemePalette {
    pub fn current() -> Self {
        let dark = ColorTheme::current()
            .map(|theme| theme == ColorTheme::Dark)
            .unwrap_or(true);
        let system = SystemColors::current().unwrap_or_else(|_| {
            if dark {
                SystemColors::dark_default(rgb(ACCENT))
            } else {
                SystemColors::light_default(rgb(ACCENT))
            }
        });
        Self { system, dark }
    }

    pub fn accent(&self) -> Color {
        self.system.accent
    }

    pub fn selection_fill(&self) -> Color {
        let mut c = self.system.accent;
        c.a = 52;
        c
    }

    pub fn photo_canvas_bg(&self) -> Color {
        rgb(CANVAS_DEEP)
    }

    pub fn tile_surface(&self) -> Color {
        rgb(PANEL)
    }

    pub fn tile_border(&self) -> Color {
        rgb(BORDER_STRONG)
    }

    /// Theme-aware high-contrast validation/error text color (works on both
    /// dark and light native OS chrome).
    pub fn error_text(&self) -> Color {
        if self.dark {
            rgb(ERROR_TEXT)
        } else {
            rgb(0xb3261e)
        }
    }

    /// Theme-aware muted/secondary text color for canvas chrome.
    pub fn dim_text(&self) -> Color {
        if self.dark {
            rgb(TEXT_DIM)
        } else {
            self.system.secondary_text
        }
    }

    /// Theme-aware progress bar track background.
    pub fn track_bg(&self) -> Color {
        if self.dark {
            rgb(0x262c36)
        } else {
            rgb(0xd4d8df)
        }
    }
}

/// Constructs a `Margin` with explicit `(left, top, right, bottom)` offsets.
/// Note that `winio::prelude::Margin` (`euclid::SideOffsets2D`) uses CSS
/// `(top, right, bottom, left)` order internally.
#[inline]
pub const fn margin_ltrb(left: f64, top: f64, right: f64, bottom: f64) -> Margin {
    Margin::new(top, right, bottom, left)
}

/// Constructs a symmetric `Margin` with `v` vertical and `h` horizontal pixels.
#[inline]
pub const fn margin_vh(v: f64, h: f64) -> Margin {
    Margin::new(v, h, v, h)
}

/// Returns the platform's preferred system UI sans-serif font family for canvas
/// drawing (`design/ui-guidelines.md` §7).
pub fn system_font_family() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Helvetica Neue"
    }
    #[cfg(windows)]
    {
        "Segoe UI"
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        "Sans"
    }
}

pub fn canvas_font(size: f64, weight: FontWeight) -> Font {
    Font::builder()
        .family(system_font_family())
        .size(size)
        .weight(weight)
        .build()
}
