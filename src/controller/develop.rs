//! Develop recipe formatting, inspector section grouping, and framework-agnostic
//! Develop Mode state machine, parameter registry, and crop interaction math.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use crate::{
    catalog::{
        self, Crop, DetailRecipe, DevelopRecipe, GrainRecipe, MonochromeRecipe, VignetteRecipe,
        WhiteBalance, WhiteBalanceIncrement, develop_history::DevelopHistoryState,
    },
    controller::grid::ZoomLevel,
    rendering::{
        RenderIdentity, RenderMode,
        develop::auto::{display_box_to_stored_crop, inscribed_crop_for_angle},
    },
};

pub const DEVELOP_PANEL_WIDTH: f32 = 320.0;
pub const DEVELOP_STRIP_HEIGHT: f32 = 96.0;

pub fn has_develop_recipe(
    recipes: Option<&HashMap<PathBuf, catalog::RecipeEntry>>,
    path: &Path,
) -> bool {
    recipes.is_some_and(|recipes| recipes.contains_key(path))
}

pub fn render_identity_for_path(
    path: &Path,
    developed: bool,
    recipes: Option<&HashMap<PathBuf, catalog::RecipeEntry>>,
) -> RenderIdentity {
    if developed && let Some(entry) = recipes.and_then(|map| map.get(path)) {
        return RenderIdentity {
            mode: RenderMode::Developed,
            recipe_digest: entry.digest,
            renderer_model: catalog::RENDERER_MODEL_VERSION,
        };
    }
    RenderIdentity::default()
}

/// Collapsible section identifiers in the Develop right panel.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DevelopSection {
    Light,
    WhiteBalance,
    Color,
    Presence,
    ToneCurve,
    Detail,
    BlackAndWhite,
    Effects,
    Geometry,
    History,
}

impl DevelopSection {
    pub const ALL: &'static [Self] = &[
        Self::Light,
        Self::WhiteBalance,
        Self::Color,
        Self::Presence,
        Self::ToneCurve,
        Self::Detail,
        Self::BlackAndWhite,
        Self::Effects,
        Self::Geometry,
        Self::History,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::WhiteBalance => "White Balance",
            Self::Color => "Color",
            Self::Presence => "Presence",
            Self::ToneCurve => "Tone Curve",
            Self::Detail => "Detail",
            Self::BlackAndWhite => "Black & White",
            Self::Effects => "Effects",
            Self::Geometry => "Crop & Geometry",
            Self::History => "History",
        }
    }
}

/// Every continuous slider/numeric parameter editable in Develop Mode.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum DevelopParam {
    // Light
    Exposure,
    Contrast,
    Highlights,
    Shadows,
    Whites,
    Blacks,
    // White Balance
    WbTemperature,
    WbTint,
    // Color
    Vibrance,
    Saturation,
    // Presence
    Texture,
    Clarity,
    Dehaze,
    // Parametric Tone Curve
    CurveHighlights,
    CurveLights,
    CurveDarks,
    CurveShadows,
    // Detail
    Sharpening,
    SharpenRadius,
    SharpenDetail,
    EdgeMasking,
    LumaNr,
    LumaDetail,
    LumaContrast,
    ColorNr,
    ColorDetail,
    ColorSmoothness,
    // Black & White 8-channel mixer
    BwRed,
    BwOrange,
    BwYellow,
    BwGreen,
    BwAqua,
    BwBlue,
    BwPurple,
    BwMagenta,
    // Effects
    VignetteAmount,
    VignetteMidpoint,
    VignetteFeather,
    VignetteRoundness,
    GrainAmount,
    GrainSize,
    GrainRoughness,
    // Geometry & Lens
    StraightenAngle,
    LensDistortion,
}

#[derive(Clone, Copy, Debug)]
pub struct ParamSpec {
    pub label: &'static str,
    pub section: DevelopSection,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub step: f32,
    pub decimals: usize,
    pub suffix: &'static str,
    pub bidirectional: bool,
}

impl DevelopParam {
    pub fn section_params(section: DevelopSection) -> &'static [Self] {
        match section {
            DevelopSection::Light => &[
                Self::Exposure,
                Self::Contrast,
                Self::Highlights,
                Self::Shadows,
                Self::Whites,
                Self::Blacks,
            ],
            DevelopSection::WhiteBalance => &[Self::WbTemperature, Self::WbTint],
            DevelopSection::Color => &[Self::Vibrance, Self::Saturation],
            DevelopSection::Presence => &[Self::Texture, Self::Clarity, Self::Dehaze],
            DevelopSection::ToneCurve => &[
                Self::CurveHighlights,
                Self::CurveLights,
                Self::CurveDarks,
                Self::CurveShadows,
            ],
            DevelopSection::Detail => &[
                Self::Sharpening,
                Self::SharpenRadius,
                Self::SharpenDetail,
                Self::EdgeMasking,
                Self::LumaNr,
                Self::LumaDetail,
                Self::LumaContrast,
                Self::ColorNr,
                Self::ColorDetail,
                Self::ColorSmoothness,
            ],
            DevelopSection::BlackAndWhite => &[
                Self::BwRed,
                Self::BwOrange,
                Self::BwYellow,
                Self::BwGreen,
                Self::BwAqua,
                Self::BwBlue,
                Self::BwPurple,
                Self::BwMagenta,
            ],
            DevelopSection::Effects => &[
                Self::VignetteAmount,
                Self::VignetteMidpoint,
                Self::VignetteFeather,
                Self::VignetteRoundness,
                Self::GrainAmount,
                Self::GrainSize,
                Self::GrainRoughness,
            ],
            DevelopSection::Geometry => &[Self::StraightenAngle, Self::LensDistortion],
            DevelopSection::History => &[],
        }
    }

    /// Returns the slider metadata for this parameter given the current recipe
    /// (White Balance ranges depend on whether the recipe uses absolute Kelvin
    /// or incremental offset).
    pub fn spec(self, recipe: &DevelopRecipe) -> ParamSpec {
        let abs_wb = recipe.white_balance.is_some();
        match self {
            Self::Exposure => ParamSpec {
                label: "Exposure",
                section: DevelopSection::Light,
                min: -5.0,
                max: 5.0,
                default: 0.0,
                step: 0.05,
                decimals: 2,
                suffix: "",
                bidirectional: true,
            },
            Self::Contrast => ParamSpec {
                label: "Contrast",
                section: DevelopSection::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Highlights => ParamSpec {
                label: "Highlights",
                section: DevelopSection::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Shadows => ParamSpec {
                label: "Shadows",
                section: DevelopSection::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Whites => ParamSpec {
                label: "Whites",
                section: DevelopSection::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Blacks => ParamSpec {
                label: "Blacks",
                section: DevelopSection::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::WbTemperature if abs_wb => ParamSpec {
                label: "Temp",
                section: DevelopSection::WhiteBalance,
                min: 2_000.0,
                max: 50_000.0,
                default: 5_500.0,
                step: 50.0,
                decimals: 0,
                suffix: " K",
                bidirectional: false,
            },
            Self::WbTemperature => ParamSpec {
                label: "Temp",
                section: DevelopSection::WhiteBalance,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::WbTint if abs_wb => ParamSpec {
                label: "Tint",
                section: DevelopSection::WhiteBalance,
                min: -150.0,
                max: 150.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::WbTint => ParamSpec {
                label: "Tint",
                section: DevelopSection::WhiteBalance,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Vibrance => ParamSpec {
                label: "Vibrance",
                section: DevelopSection::Color,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Saturation => ParamSpec {
                label: "Saturation",
                section: DevelopSection::Color,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Texture => ParamSpec {
                label: "Texture",
                section: DevelopSection::Presence,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Clarity => ParamSpec {
                label: "Clarity",
                section: DevelopSection::Presence,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Dehaze => ParamSpec {
                label: "Dehaze",
                section: DevelopSection::Presence,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::CurveHighlights => ParamSpec {
                label: "Highlights",
                section: DevelopSection::ToneCurve,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::CurveLights => ParamSpec {
                label: "Lights",
                section: DevelopSection::ToneCurve,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::CurveDarks => ParamSpec {
                label: "Darks",
                section: DevelopSection::ToneCurve,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::CurveShadows => ParamSpec {
                label: "Shadows",
                section: DevelopSection::ToneCurve,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::Sharpening => ParamSpec {
                label: "Sharpening",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 150.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::SharpenRadius => ParamSpec {
                label: "Radius",
                section: DevelopSection::Detail,
                min: 0.5,
                max: 3.0,
                default: 1.0,
                step: 0.1,
                decimals: 1,
                suffix: "",
                bidirectional: false,
            },
            Self::SharpenDetail => ParamSpec {
                label: "Detail",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 25.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::EdgeMasking => ParamSpec {
                label: "Masking",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::LumaNr => ParamSpec {
                label: "Luminance NR",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::LumaDetail => ParamSpec {
                label: "Luma Detail",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::LumaContrast => ParamSpec {
                label: "Luma Contrast",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::ColorNr => ParamSpec {
                label: "Color NR",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::ColorDetail => ParamSpec {
                label: "Color Detail",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::ColorSmoothness => ParamSpec {
                label: "Smoothness",
                section: DevelopSection::Detail,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::BwRed => bw_spec("Red"),
            Self::BwOrange => bw_spec("Orange"),
            Self::BwYellow => bw_spec("Yellow"),
            Self::BwGreen => bw_spec("Green"),
            Self::BwAqua => bw_spec("Aqua"),
            Self::BwBlue => bw_spec("Blue"),
            Self::BwPurple => bw_spec("Purple"),
            Self::BwMagenta => bw_spec("Magenta"),
            Self::VignetteAmount => ParamSpec {
                label: "Vignette",
                section: DevelopSection::Effects,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::VignetteMidpoint => ParamSpec {
                label: "Midpoint",
                section: DevelopSection::Effects,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::VignetteFeather => ParamSpec {
                label: "Feather",
                section: DevelopSection::Effects,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::VignetteRoundness => ParamSpec {
                label: "Roundness",
                section: DevelopSection::Effects,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
            Self::GrainAmount => ParamSpec {
                label: "Grain",
                section: DevelopSection::Effects,
                min: 0.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::GrainSize => ParamSpec {
                label: "Grain Size",
                section: DevelopSection::Effects,
                min: 0.0,
                max: 100.0,
                default: 25.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::GrainRoughness => ParamSpec {
                label: "Roughness",
                section: DevelopSection::Effects,
                min: 0.0,
                max: 100.0,
                default: 50.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: false,
            },
            Self::StraightenAngle => ParamSpec {
                label: "Angle",
                section: DevelopSection::Geometry,
                min: -45.0,
                max: 45.0,
                default: 0.0,
                step: 0.1,
                decimals: 2,
                suffix: "°",
                bidirectional: true,
            },
            Self::LensDistortion => ParamSpec {
                label: "Distortion",
                section: DevelopSection::Geometry,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                suffix: "",
                bidirectional: true,
            },
        }
    }

    pub fn get(self, recipe: &DevelopRecipe) -> f32 {
        self.get_with_orientation(recipe, None)
    }

    pub fn get_with_orientation(
        self,
        recipe: &DevelopRecipe,
        orientation_applied: Option<u8>,
    ) -> f32 {
        let spec = self.spec(recipe);
        match self {
            Self::Exposure => recipe.exposure_ev.unwrap_or(spec.default),
            Self::Contrast => recipe.contrast.unwrap_or(spec.default),
            Self::Highlights => recipe.highlights.unwrap_or(spec.default),
            Self::Shadows => recipe.shadows.unwrap_or(spec.default),
            Self::Whites => recipe.whites.unwrap_or(spec.default),
            Self::Blacks => recipe.blacks.unwrap_or(spec.default),
            Self::WbTemperature => recipe
                .white_balance
                .map(|wb| wb.temperature)
                .or_else(|| recipe.white_balance_increment.map(|wb| wb.temperature))
                .unwrap_or(spec.default),
            Self::WbTint => recipe
                .white_balance
                .map(|wb| wb.tint)
                .or_else(|| recipe.white_balance_increment.map(|wb| wb.tint))
                .unwrap_or(spec.default),
            Self::Vibrance => recipe.vibrance.unwrap_or(spec.default),
            Self::Saturation => recipe.saturation.unwrap_or(spec.default),
            Self::Texture => recipe.texture.unwrap_or(spec.default),
            Self::Clarity => recipe.clarity.unwrap_or(spec.default),
            Self::Dehaze => recipe.dehaze.unwrap_or(spec.default),
            Self::CurveHighlights => recipe.parametric_curve.map(|c| c[0]).unwrap_or(0.0),
            Self::CurveLights => recipe.parametric_curve.map(|c| c[1]).unwrap_or(0.0),
            Self::CurveDarks => recipe.parametric_curve.map(|c| c[2]).unwrap_or(0.0),
            Self::CurveShadows => recipe.parametric_curve.map(|c| c[3]).unwrap_or(0.0),
            Self::Sharpening => recipe.detail.map(|d| d.sharpening).unwrap_or(spec.default),
            Self::SharpenRadius => recipe
                .detail
                .map(|d| d.sharpen_radius)
                .unwrap_or(spec.default),
            Self::SharpenDetail => recipe
                .detail
                .map(|d| d.sharpen_detail)
                .unwrap_or(spec.default),
            Self::EdgeMasking => recipe
                .detail
                .map(|d| d.edge_masking)
                .unwrap_or(spec.default),
            Self::LumaNr => recipe
                .detail
                .map(|d| d.luminance_noise_reduction)
                .unwrap_or(spec.default),
            Self::LumaDetail => recipe
                .detail
                .map(|d| d.luminance_detail)
                .unwrap_or(spec.default),
            Self::LumaContrast => recipe
                .detail
                .map(|d| d.luminance_contrast)
                .unwrap_or(spec.default),
            Self::ColorNr => recipe
                .detail
                .map(|d| d.color_noise_reduction)
                .unwrap_or(spec.default),
            Self::ColorDetail => recipe
                .detail
                .map(|d| d.color_detail)
                .unwrap_or(spec.default),
            Self::ColorSmoothness => recipe
                .detail
                .map(|d| d.color_smoothness)
                .unwrap_or(spec.default),
            Self::BwRed => recipe.monochrome.map(|m| m.mixer[0]).unwrap_or(0.0),
            Self::BwOrange => recipe.monochrome.map(|m| m.mixer[1]).unwrap_or(0.0),
            Self::BwYellow => recipe.monochrome.map(|m| m.mixer[2]).unwrap_or(0.0),
            Self::BwGreen => recipe.monochrome.map(|m| m.mixer[3]).unwrap_or(0.0),
            Self::BwAqua => recipe.monochrome.map(|m| m.mixer[4]).unwrap_or(0.0),
            Self::BwBlue => recipe.monochrome.map(|m| m.mixer[5]).unwrap_or(0.0),
            Self::BwPurple => recipe.monochrome.map(|m| m.mixer[6]).unwrap_or(0.0),
            Self::BwMagenta => recipe.monochrome.map(|m| m.mixer[7]).unwrap_or(0.0),
            Self::VignetteAmount => recipe.vignette.map(|v| v.amount).unwrap_or(spec.default),
            Self::VignetteMidpoint => recipe.vignette.map(|v| v.midpoint).unwrap_or(spec.default),
            Self::VignetteFeather => recipe.vignette.map(|v| v.feather).unwrap_or(spec.default),
            Self::VignetteRoundness => recipe.vignette.map(|v| v.roundness).unwrap_or(spec.default),
            Self::GrainAmount => recipe.grain.map(|g| g.amount).unwrap_or(spec.default),
            Self::GrainSize => recipe.grain.map(|g| g.size).unwrap_or(spec.default),
            Self::GrainRoughness => recipe.grain.map(|g| g.roughness).unwrap_or(spec.default),
            Self::StraightenAngle => {
                let stored = recipe.crop.map(|c| c.angle_degrees).unwrap_or(0.0);
                if matches!(orientation_applied, Some(2 | 4 | 5 | 7)) {
                    -stored
                } else {
                    stored
                }
            }
            Self::LensDistortion => recipe.lens_distortion.unwrap_or(0.0),
        }
    }

    pub fn format_value(self, recipe: &DevelopRecipe) -> String {
        self.format_value_with_orientation(recipe, None)
    }

    pub fn format_value_with_orientation(
        self,
        recipe: &DevelopRecipe,
        orientation_applied: Option<u8>,
    ) -> String {
        let spec = self.spec(recipe);
        let value = self.get_with_orientation(recipe, orientation_applied);
        let clean = if value.abs() < 1e-4 { 0.0 } else { value };
        let sign = if spec.bidirectional && clean > 0.0 {
            "+"
        } else {
            ""
        };
        match spec.decimals {
            0 => format!("{sign}{:.0}{}", clean, spec.suffix),
            1 => format!("{sign}{:.1}{}", clean, spec.suffix),
            _ => format!("{sign}{:.2}{}", clean, spec.suffix),
        }
    }

    pub fn format_edit_string(self, recipe: &DevelopRecipe) -> String {
        self.format_edit_string_with_orientation(recipe, None)
    }

    pub fn format_edit_string_with_orientation(
        self,
        recipe: &DevelopRecipe,
        orientation_applied: Option<u8>,
    ) -> String {
        let spec = self.spec(recipe);
        let value = self.get_with_orientation(recipe, orientation_applied);
        let clean = if value.abs() < 1e-4 { 0.0 } else { value };
        match spec.decimals {
            0 => format!("{clean:.0}"),
            1 => format!("{clean:.1}"),
            _ => format!("{clean:.2}"),
        }
    }

    /// Parses user-typed numeric text (stripping optional trailing units like
    /// `"K"`, `"°"`, `"EV"`), clamping to the parameter's valid range.
    pub fn parse_input(self, recipe: &DevelopRecipe, text: &str) -> Option<f32> {
        let trimmed = text
            .trim()
            .trim_end_matches(['°', 'K', 'k', 'E', 'V', 'e', 'v', '%', ' ']);
        let parsed: f32 = trimmed.parse().ok()?;
        if !parsed.is_finite() {
            return None;
        }
        let spec = self.spec(recipe);
        Some(parsed.clamp(spec.min, spec.max))
    }

    /// Updates `recipe` with `raw_value`, normalizing neutral values to `None`
    /// so `DevelopRecipe::is_empty()` remains accurate.
    ///
    /// For [`Self::StraightenAngle`], supply `(disp_w, disp_h, orientation_applied)`
    /// so the crop box stays inscribed inside the rotated image bounds.
    pub fn set(
        self,
        recipe: &mut DevelopRecipe,
        raw_value: f32,
        image_geom: Option<(u32, u32, Option<u8>)>,
    ) {
        if !raw_value.is_finite() {
            return;
        }
        let spec = self.spec(recipe);
        let value = raw_value.clamp(spec.min, spec.max);
        let opt_non_zero = |v: f32| (v.abs() >= 1e-4).then_some(v);

        match self {
            Self::Exposure => recipe.exposure_ev = opt_non_zero(value),
            Self::Contrast => recipe.contrast = opt_non_zero(value),
            Self::Highlights => recipe.highlights = opt_non_zero(value),
            Self::Shadows => recipe.shadows = opt_non_zero(value),
            Self::Whites => recipe.whites = opt_non_zero(value),
            Self::Blacks => recipe.blacks = opt_non_zero(value),
            Self::WbTemperature => {
                if let Some(wb) = &mut recipe.white_balance {
                    wb.temperature = value;
                } else {
                    let mut inc = recipe
                        .white_balance_increment
                        .unwrap_or(WhiteBalanceIncrement {
                            temperature: 0.0,
                            tint: 0.0,
                        });
                    inc.temperature = value;
                    recipe.white_balance_increment =
                        (inc.temperature.abs() >= 1e-4 || inc.tint.abs() >= 1e-4).then_some(inc);
                }
            }
            Self::WbTint => {
                if let Some(wb) = &mut recipe.white_balance {
                    wb.tint = value;
                } else {
                    let mut inc = recipe
                        .white_balance_increment
                        .unwrap_or(WhiteBalanceIncrement {
                            temperature: 0.0,
                            tint: 0.0,
                        });
                    inc.tint = value;
                    recipe.white_balance_increment =
                        (inc.temperature.abs() >= 1e-4 || inc.tint.abs() >= 1e-4).then_some(inc);
                }
            }
            Self::Vibrance => recipe.vibrance = opt_non_zero(value),
            Self::Saturation => recipe.saturation = opt_non_zero(value),
            Self::Texture => recipe.texture = opt_non_zero(value),
            Self::Clarity => recipe.clarity = opt_non_zero(value),
            Self::Dehaze => recipe.dehaze = opt_non_zero(value),
            Self::CurveHighlights | Self::CurveLights | Self::CurveDarks | Self::CurveShadows => {
                let mut curve = recipe.parametric_curve.unwrap_or([0.0; 4]);
                let idx = match self {
                    Self::CurveHighlights => 0,
                    Self::CurveLights => 1,
                    Self::CurveDarks => 2,
                    _ => 3,
                };
                curve[idx] = value;
                recipe.parametric_curve = curve.iter().any(|v| v.abs() >= 1e-4).then_some(curve);
            }
            Self::Sharpening
            | Self::SharpenRadius
            | Self::SharpenDetail
            | Self::EdgeMasking
            | Self::LumaNr
            | Self::LumaDetail
            | Self::LumaContrast
            | Self::ColorNr
            | Self::ColorDetail
            | Self::ColorSmoothness => {
                let mut d = recipe.detail.unwrap_or(default_detail_recipe());
                match self {
                    Self::Sharpening => d.sharpening = value,
                    Self::SharpenRadius => d.sharpen_radius = value,
                    Self::SharpenDetail => d.sharpen_detail = value,
                    Self::EdgeMasking => d.edge_masking = value,
                    Self::LumaNr => d.luminance_noise_reduction = value,
                    Self::LumaDetail => d.luminance_detail = value,
                    Self::LumaContrast => d.luminance_contrast = value,
                    Self::ColorNr => d.color_noise_reduction = value,
                    Self::ColorDetail => d.color_detail = value,
                    Self::ColorSmoothness => d.color_smoothness = value,
                    _ => {}
                }
                let def = default_detail_recipe();
                let active = (d.sharpening - def.sharpening).abs() >= 1e-4
                    || (d.sharpen_radius - def.sharpen_radius).abs() >= 1e-4
                    || (d.sharpen_detail - def.sharpen_detail).abs() >= 1e-4
                    || (d.edge_masking - def.edge_masking).abs() >= 1e-4
                    || (d.luminance_noise_reduction - def.luminance_noise_reduction).abs() >= 1e-4
                    || (d.luminance_detail - def.luminance_detail).abs() >= 1e-4
                    || (d.luminance_contrast - def.luminance_contrast).abs() >= 1e-4
                    || (d.color_noise_reduction - def.color_noise_reduction).abs() >= 1e-4
                    || (d.color_detail - def.color_detail).abs() >= 1e-4
                    || (d.color_smoothness - def.color_smoothness).abs() >= 1e-4;
                recipe.detail = active.then_some(d);
            }
            Self::BwRed
            | Self::BwOrange
            | Self::BwYellow
            | Self::BwGreen
            | Self::BwAqua
            | Self::BwBlue
            | Self::BwPurple
            | Self::BwMagenta => {
                let mut m = recipe
                    .monochrome
                    .unwrap_or(MonochromeRecipe { mixer: [0.0; 8] });
                let idx = match self {
                    Self::BwRed => 0,
                    Self::BwOrange => 1,
                    Self::BwYellow => 2,
                    Self::BwGreen => 3,
                    Self::BwAqua => 4,
                    Self::BwBlue => 5,
                    Self::BwPurple => 6,
                    _ => 7,
                };
                m.mixer[idx] = value;
                recipe.monochrome = Some(m);
            }
            Self::VignetteAmount
            | Self::VignetteMidpoint
            | Self::VignetteFeather
            | Self::VignetteRoundness => {
                let mut v = recipe.vignette.unwrap_or(VignetteRecipe {
                    amount: 0.0,
                    midpoint: 50.0,
                    feather: 50.0,
                    roundness: 0.0,
                });
                match self {
                    Self::VignetteAmount => v.amount = value,
                    Self::VignetteMidpoint => v.midpoint = value,
                    Self::VignetteFeather => v.feather = value,
                    Self::VignetteRoundness => v.roundness = value,
                    _ => {}
                }
                let active = v.amount.abs() >= 1e-4
                    || (v.midpoint - 50.0).abs() >= 1e-4
                    || (v.feather - 50.0).abs() >= 1e-4
                    || v.roundness.abs() >= 1e-4;
                recipe.vignette = active.then_some(v);
            }
            Self::GrainAmount | Self::GrainSize | Self::GrainRoughness => {
                let mut g = recipe.grain.unwrap_or(GrainRecipe {
                    amount: 0.0,
                    size: 25.0,
                    roughness: 50.0,
                    seed: 0x5245_4B45_535A_0001,
                });
                match self {
                    Self::GrainAmount => g.amount = value,
                    Self::GrainSize => g.size = value,
                    Self::GrainRoughness => g.roughness = value,
                    _ => {}
                }
                let active = g.amount >= 1e-4
                    || (g.size - 25.0).abs() >= 1e-4
                    || (g.roughness - 50.0).abs() >= 1e-4;
                recipe.grain = active.then_some(g);
            }
            Self::StraightenAngle => {
                let (w, h, orient) = image_geom.unwrap_or((1000, 1000, None));
                if let Some(existing) = recipe.crop
                    && let Some(resolved) =
                        crate::rendering::develop::resolve_display_crop_box(existing, w, h, orient)
                {
                    let existing_disp_angle =
                        resolved.axis_u().1.atan2(resolved.axis_u().0).to_degrees();
                    let full_inscribed =
                        inscribed_crop_for_angle(w, h, existing_disp_angle, orient)
                            .and_then(|ins| {
                                crate::rendering::develop::resolve_display_crop_box(
                                    ins, w, h, orient,
                                )
                            })
                            .is_some_and(|ins| {
                                (resolved.width() - ins.width()).abs() < 2.0
                                    && (resolved.height() - ins.height()).abs() < 2.0
                                    && (resolved.center().0 - ins.center().0).abs() < 2.0
                                    && (resolved.center().1 - ins.center().1).abs() < 2.0
                            });
                    let next_crop = if full_inscribed {
                        inscribed_crop_for_angle(w, h, value, orient)
                    } else {
                        display_box_to_stored_crop(
                            w as f32,
                            h as f32,
                            resolved.center(),
                            resolved.width(),
                            resolved.height(),
                            value,
                            orient,
                        )
                    };
                    if let Some(crop) = next_crop {
                        recipe.crop = (!is_identity_crop(crop)).then_some(crop);
                    }
                } else if let Some(crop) = inscribed_crop_for_angle(w, h, value, orient) {
                    recipe.crop = (!is_identity_crop(crop)).then_some(crop);
                }
            }
            Self::LensDistortion => recipe.lens_distortion = opt_non_zero(value),
        }
    }

    pub fn history_label(self, recipe: &DevelopRecipe) -> String {
        self.history_label_with_orientation(recipe, None)
    }

    pub fn history_label_with_orientation(
        self,
        recipe: &DevelopRecipe,
        orientation_applied: Option<u8>,
    ) -> String {
        let spec = self.spec(recipe);
        format!(
            "{} {}",
            spec.label,
            self.format_value_with_orientation(recipe, orientation_applied)
        )
    }
}

fn bw_spec(label: &'static str) -> ParamSpec {
    ParamSpec {
        label,
        section: DevelopSection::BlackAndWhite,
        min: -100.0,
        max: 100.0,
        default: 0.0,
        step: 1.0,
        decimals: 0,
        suffix: "",
        bidirectional: true,
    }
}

pub fn default_detail_recipe() -> DetailRecipe {
    DetailRecipe {
        sharpening: 0.0,
        sharpen_radius: 1.0,
        sharpen_detail: 25.0,
        edge_masking: 0.0,
        luminance_noise_reduction: 0.0,
        luminance_detail: 50.0,
        luminance_contrast: 0.0,
        color_noise_reduction: 0.0,
        color_detail: 50.0,
        color_smoothness: 50.0,
    }
}

pub fn is_identity_crop(crop: Crop) -> bool {
    crop.left <= 0.0005
        && crop.top <= 0.0005
        && crop.right >= 0.9995
        && crop.bottom >= 0.9995
        && crop.angle_degrees.abs() <= 0.005
}

/// Active tool on the Develop photo canvas.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DevelopTool {
    #[default]
    Adjust,
    Crop,
}

/// Tone-curve channel selector for the interactive point curve editor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ToneCurveChannel {
    #[default]
    Rgb,
    Red,
    Green,
    Blue,
}

/// Crop aspect ratio presets.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CropAspectPreset {
    #[default]
    Free,
    Original,
    Square,
    FourThree,
    ThreeTwo,
    SixteenNine,
}

impl CropAspectPreset {
    pub const ALL: &'static [Self] = &[
        Self::Free,
        Self::Original,
        Self::Square,
        Self::FourThree,
        Self::ThreeTwo,
        Self::SixteenNine,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Original => "Orig",
            Self::Square => "1:1",
            Self::FourThree => "4:3",
            Self::ThreeTwo => "3:2",
            Self::SixteenNine => "16:9",
        }
    }

    pub fn ratio(self, orig_w: f32, orig_h: f32) -> Option<f32> {
        let portrait = orig_h > orig_w;
        let base = match self {
            Self::Free => return None,
            Self::Original => return (orig_w > 0.0 && orig_h > 0.0).then_some(orig_w / orig_h),
            Self::Square => 1.0,
            Self::FourThree => 4.0 / 3.0,
            Self::ThreeTwo => 3.0 / 2.0,
            Self::SixteenNine => 16.0 / 9.0,
        };
        Some(if portrait { 1.0 / base } else { base })
    }
}

/// Active crop drag handle on the photo canvas.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CropHandle {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Top,
    Bottom,
    Left,
    Right,
    Move,
}

/// Display-space normalized crop box `[0..1]` used during interactive crop dragging.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayCropDraft {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub angle_degrees: f32,
}

impl Default for DisplayCropDraft {
    fn default() -> Self {
        Self {
            left: 0.0,
            top: 0.0,
            right: 1.0,
            bottom: 1.0,
            angle_degrees: 0.0,
        }
    }
}

impl DisplayCropDraft {
    pub fn from_stored_crop(
        crop: Option<Crop>,
        disp_w: u32,
        disp_h: u32,
        orientation_applied: Option<u8>,
    ) -> Self {
        let Some(crop) = crop else {
            return Self::default();
        };
        let Some(resolved) = crate::rendering::develop::resolve_display_crop_box(
            crop,
            disp_w,
            disp_h,
            orientation_applied,
        ) else {
            return Self::default();
        };
        let w = disp_w.max(1) as f32;
        let h = disp_h.max(1) as f32;
        let cx = resolved.center().0;
        let cy = resolved.center().1;
        let half_w = resolved.width() * 0.5;
        let half_h = resolved.height() * 0.5;
        let angle = resolved.axis_u().1.atan2(resolved.axis_u().0).to_degrees();
        Self {
            left: ((cx - half_w) / w).clamp(0.0, 0.98),
            top: ((cy - half_h) / h).clamp(0.0, 0.98),
            right: ((cx + half_w) / w).clamp(0.02, 1.0),
            bottom: ((cy + half_h) / h).clamp(0.02, 1.0),
            angle_degrees: angle,
        }
    }

    pub fn to_stored_crop(
        self,
        disp_w: u32,
        disp_h: u32,
        orientation_applied: Option<u8>,
    ) -> Option<Crop> {
        let w = disp_w.max(1) as f32;
        let h = disp_h.max(1) as f32;
        let cx = 0.5 * (self.left + self.right) * w;
        let cy = 0.5 * (self.top + self.bottom) * h;
        let bw = (self.right - self.left) * w;
        let bh = (self.bottom - self.top) * h;
        let crop = display_box_to_stored_crop(
            w,
            h,
            (cx, cy),
            bw,
            bh,
            self.angle_degrees,
            orientation_applied,
        )?;
        (!is_identity_crop(crop)).then_some(crop)
    }

    pub fn apply_drag(
        &mut self,
        handle: CropHandle,
        dx_norm: f32,
        dy_norm: f32,
        aspect_ratio: Option<f32>,
        disp_w: f32,
        disp_h: f32,
    ) {
        if !dx_norm.is_finite() || !dy_norm.is_finite() {
            return;
        }
        const MIN_SPAN: f32 = 0.05;
        let safe_clamp =
            |v: f32, lo: f32, hi: f32| -> f32 { if lo <= hi { v.clamp(lo, hi) } else { hi } };
        let min_w = MIN_SPAN.min((self.right - self.left).max(0.001));
        let min_h = MIN_SPAN.min((self.bottom - self.top).max(0.001));

        if handle == CropHandle::Move {
            let w = (self.right - self.left).clamp(0.001, 1.0);
            let h = (self.bottom - self.top).clamp(0.001, 1.0);
            let (sin, cos) = self.angle_degrees.to_radians().sin_cos();
            let aspect = if disp_w > 0.0 && disp_h > 0.0 {
                disp_w / disp_h
            } else {
                1.0
            };
            let half_bx = (0.5 * (w * cos.abs() + (h / aspect) * sin.abs())).max(w * 0.5);
            let half_by = (0.5 * ((w * aspect) * sin.abs() + h * cos.abs())).max(h * 0.5);
            let cx = 0.5 * (self.left + self.right) + dx_norm;
            let cy = 0.5 * (self.top + self.bottom) + dy_norm;
            let clamped_cx = safe_clamp(cx, half_bx.min(0.5), (1.0 - half_bx).max(0.5));
            let clamped_cy = safe_clamp(cy, half_by.min(0.5), (1.0 - half_by).max(0.5));
            self.left = (clamped_cx - w * 0.5).clamp(0.0, 1.0);
            self.right = (clamped_cx + w * 0.5).clamp(0.0, 1.0);
            self.top = (clamped_cy - h * 0.5).clamp(0.0, 1.0);
            self.bottom = (clamped_cy + h * 0.5).clamp(0.0, 1.0);
            return;
        }

        if let Some(target_ratio) = aspect_ratio
            && disp_w > 0.0
            && disp_h > 0.0
            && target_ratio.is_finite()
            && target_ratio > 0.0
        {
            // Ratio in normalized coordinates: (w_norm * disp_w) / (h_norm * disp_h) = target_ratio
            // => w_norm / h_norm = k
            let k = target_ratio * (disp_h / disp_w);
            match handle {
                CropHandle::Left | CropHandle::Right => {
                    let cy = 0.5 * (self.top + self.bottom);
                    let max_h = (2.0 * cy.min(1.0 - cy)).max(min_h);
                    let max_w = (max_h * k).min(if handle == CropHandle::Left {
                        self.right
                    } else {
                        1.0 - self.left
                    });
                    let cur_w = self.right - self.left;
                    let desired_w = if handle == CropHandle::Left {
                        cur_w - dx_norm
                    } else {
                        cur_w + dx_norm
                    };
                    let new_w = safe_clamp(desired_w, min_w.max(min_h * k), max_w);
                    let new_h = (new_w / k).clamp(min_h, max_h);
                    if handle == CropHandle::Left {
                        self.left = self.right - new_w;
                    } else {
                        self.right = self.left + new_w;
                    }
                    self.top = (cy - new_h * 0.5).clamp(0.0, 1.0);
                    self.bottom = (cy + new_h * 0.5).clamp(0.0, 1.0);
                }
                CropHandle::Top | CropHandle::Bottom => {
                    let cx = 0.5 * (self.left + self.right);
                    let max_w = (2.0 * cx.min(1.0 - cx)).max(min_w);
                    let max_h = (max_w / k).min(if handle == CropHandle::Top {
                        self.bottom
                    } else {
                        1.0 - self.top
                    });
                    let cur_h = self.bottom - self.top;
                    let desired_h = if handle == CropHandle::Top {
                        cur_h - dy_norm
                    } else {
                        cur_h + dy_norm
                    };
                    let new_h = safe_clamp(desired_h, min_h.max(min_w / k), max_h);
                    let new_w = (new_h * k).clamp(min_w, max_w);
                    if handle == CropHandle::Top {
                        self.top = self.bottom - new_h;
                    } else {
                        self.bottom = self.top + new_h;
                    }
                    self.left = (cx - new_w * 0.5).clamp(0.0, 1.0);
                    self.right = (cx + new_w * 0.5).clamp(0.0, 1.0);
                }
                CropHandle::TopLeft
                | CropHandle::TopRight
                | CropHandle::BottomLeft
                | CropHandle::BottomRight => {
                    let anchor_x = match handle {
                        CropHandle::TopLeft | CropHandle::BottomLeft => self.right,
                        _ => self.left,
                    };
                    let anchor_y = match handle {
                        CropHandle::TopLeft | CropHandle::TopRight => self.bottom,
                        _ => self.top,
                    };
                    let max_w = match handle {
                        CropHandle::TopLeft | CropHandle::BottomLeft => anchor_x,
                        _ => 1.0 - anchor_x,
                    };
                    let max_h = match handle {
                        CropHandle::TopLeft | CropHandle::TopRight => anchor_y,
                        _ => 1.0 - anchor_y,
                    };
                    let max_w_fit = max_w.min(max_h * k);
                    let cand_w = match handle {
                        CropHandle::TopLeft | CropHandle::BottomLeft => {
                            (self.right - self.left) - dx_norm
                        }
                        _ => (self.right - self.left) + dx_norm,
                    };
                    let cand_h = match handle {
                        CropHandle::TopLeft | CropHandle::TopRight => {
                            (self.bottom - self.top) - dy_norm
                        }
                        _ => (self.bottom - self.top) + dy_norm,
                    };
                    let desired_w = if dx_norm.abs() >= dy_norm.abs() {
                        cand_w
                    } else {
                        cand_h * k
                    };
                    let new_w = safe_clamp(desired_w, min_w.max(min_h * k), max_w_fit);
                    let new_h = new_w / k;
                    match handle {
                        CropHandle::TopLeft => {
                            self.left = anchor_x - new_w;
                            self.top = anchor_y - new_h;
                        }
                        CropHandle::TopRight => {
                            self.right = anchor_x + new_w;
                            self.top = anchor_y - new_h;
                        }
                        CropHandle::BottomLeft => {
                            self.left = anchor_x - new_w;
                            self.bottom = anchor_y + new_h;
                        }
                        CropHandle::BottomRight => {
                            self.right = anchor_x + new_w;
                            self.bottom = anchor_y + new_h;
                        }
                        _ => {}
                    }
                }
                CropHandle::Move => {}
            }
            return;
        }

        match handle {
            CropHandle::Left => {
                self.left = safe_clamp(self.left + dx_norm, 0.0, self.right - min_w);
            }
            CropHandle::Right => {
                self.right = safe_clamp(self.right + dx_norm, self.left + min_w, 1.0);
            }
            CropHandle::Top => {
                self.top = safe_clamp(self.top + dy_norm, 0.0, self.bottom - min_h);
            }
            CropHandle::Bottom => {
                self.bottom = safe_clamp(self.bottom + dy_norm, self.top + min_h, 1.0);
            }
            CropHandle::TopLeft => {
                self.left = safe_clamp(self.left + dx_norm, 0.0, self.right - min_w);
                self.top = safe_clamp(self.top + dy_norm, 0.0, self.bottom - min_h);
            }
            CropHandle::TopRight => {
                self.right = safe_clamp(self.right + dx_norm, self.left + min_w, 1.0);
                self.top = safe_clamp(self.top + dy_norm, 0.0, self.bottom - min_h);
            }
            CropHandle::BottomLeft => {
                self.left = safe_clamp(self.left + dx_norm, 0.0, self.right - min_w);
                self.bottom = safe_clamp(self.bottom + dy_norm, self.top + min_h, 1.0);
            }
            CropHandle::BottomRight => {
                self.right = safe_clamp(self.right + dx_norm, self.left + min_w, 1.0);
                self.bottom = safe_clamp(self.bottom + dy_norm, self.top + min_h, 1.0);
            }
            CropHandle::Move => {}
        }
    }
}

/// Framework-agnostic state for Develop Mode.
#[derive(Clone, Debug)]
pub struct DevelopModeState {
    /// Ordered image list inherited from the Grid / active selection on entry.
    pub filmstrip: Vec<PathBuf>,
    /// Index of the active image inside `filmstrip`.
    pub active_index: usize,
    /// Horizontal scroll offset of the bottom filmstrip in logical pixels.
    pub strip_scroll_x: f32,
    /// Current live-editing recipe for the active image (may differ from
    /// persisted recipe while dragging a slider).
    pub draft_recipe: DevelopRecipe,
    /// Persisted edit history for the active image.
    pub history: DevelopHistoryState,
    /// Zoom & pan state matching the full-screen viewer.
    pub zoom: ZoomLevel,
    pub pan: (f32, f32),
    pub pan_drag_last: Option<(f32, f32)>,
    /// True while user holds mouse button or `\` to compare against undeveloped original.
    pub comparing_original: bool,
    /// Active canvas tool (`Adjust` or `Crop`).
    pub tool: DevelopTool,
    /// Interactive crop box draft when `tool == DevelopTool::Crop`.
    pub crop_draft: DisplayCropDraft,
    pub crop_aspect: CropAspectPreset,
    pub active_crop_handle: Option<CropHandle>,
    /// Expanded accordion sections in the right Develop panel.
    pub expanded_sections: HashSet<DevelopSection>,
    /// Vertical scroll offset of the right Develop panel in logical pixels.
    pub panel_scroll_y: f32,
    /// Currently dragged slider parameter (if any).
    pub dragging_param: Option<DevelopParam>,
    /// Active tone-curve channel for point curve editing.
    pub curve_channel: ToneCurveChannel,
    /// Transient status hint (e.g. `"Auto Tone applied"`, `"No horizon detected"`).
    pub status_hint: Option<String>,
    /// Monotonic generation incremented on every live preview update to drop stale renders.
    pub preview_generation: u64,
}

impl Default for DevelopModeState {
    fn default() -> Self {
        let mut expanded = HashSet::new();
        expanded.insert(DevelopSection::Light);
        expanded.insert(DevelopSection::WhiteBalance);
        expanded.insert(DevelopSection::Color);
        expanded.insert(DevelopSection::Presence);
        expanded.insert(DevelopSection::Geometry);
        Self {
            filmstrip: Vec::new(),
            active_index: 0,
            strip_scroll_x: 0.0,
            draft_recipe: DevelopRecipe::default(),
            history: DevelopHistoryState::default(),
            zoom: ZoomLevel::FitWindow,
            pan: (0.0, 0.0),
            pan_drag_last: None,
            comparing_original: false,
            tool: DevelopTool::Adjust,
            crop_draft: DisplayCropDraft::default(),
            crop_aspect: CropAspectPreset::Free,
            active_crop_handle: None,
            expanded_sections: expanded,
            panel_scroll_y: 0.0,
            dragging_param: None,
            curve_channel: ToneCurveChannel::Rgb,
            status_hint: None,
            preview_generation: 0,
        }
    }
}

impl DevelopModeState {
    pub fn enter(
        &mut self,
        filmstrip: Vec<PathBuf>,
        active_path: Option<&Path>,
        recipe: DevelopRecipe,
        history: DevelopHistoryState,
    ) {
        self.filmstrip = filmstrip;
        self.active_index = active_path
            .and_then(|target| self.filmstrip.iter().position(|p| p == target))
            .unwrap_or(0)
            .min(self.filmstrip.len().saturating_sub(1));
        self.strip_scroll_x = 0.0;
        self.panel_scroll_y = 0.0;
        self.curve_channel = ToneCurveChannel::Rgb;
        self.load_active_photo(recipe, history);
    }

    pub fn active_path(&self) -> Option<&Path> {
        self.filmstrip.get(self.active_index).map(PathBuf::as_path)
    }

    pub fn load_active_photo(&mut self, recipe: DevelopRecipe, history: DevelopHistoryState) {
        self.draft_recipe = recipe;
        self.history = history;
        self.zoom = ZoomLevel::FitWindow;
        self.pan = (0.0, 0.0);
        self.pan_drag_last = None;
        self.comparing_original = false;
        self.tool = DevelopTool::Adjust;
        self.crop_draft = DisplayCropDraft::default();
        self.crop_aspect = CropAspectPreset::Free;
        self.active_crop_handle = None;
        self.dragging_param = None;
        self.status_hint = None;
        self.preview_generation = self.preview_generation.wrapping_add(1);
    }

    pub fn select_index(&mut self, index: usize) -> Option<PathBuf> {
        if index >= self.filmstrip.len() || index == self.active_index {
            return None;
        }
        self.active_index = index;
        Some(self.filmstrip[index].clone())
    }

    pub fn step_filmstrip(&mut self, delta: isize) -> Option<PathBuf> {
        if self.filmstrip.is_empty() {
            return None;
        }
        let next = (self.active_index as isize)
            .saturating_add(delta)
            .clamp(0, (self.filmstrip.len() - 1) as isize) as usize;
        self.select_index(next)
    }

    pub fn clear_upright_homography(&mut self) -> bool {
        self.draft_recipe.upright_homography.take().is_some()
    }

    pub fn clear_heal_spots(&mut self) -> bool {
        if self.draft_recipe.heal_spots.is_empty() {
            return false;
        }
        self.draft_recipe.heal_spots.clear();
        true
    }

    pub fn reset_white_balance(&mut self) -> bool {
        let had = self.draft_recipe.white_balance.is_some()
            || self.draft_recipe.white_balance_increment.is_some();
        self.draft_recipe.white_balance = None;
        self.draft_recipe.white_balance_increment = None;
        had
    }

    pub fn active_tone_curve(&self) -> Option<&[[f32; 2]]> {
        match self.curve_channel {
            ToneCurveChannel::Rgb => self.draft_recipe.tone_curve.as_deref(),
            ToneCurveChannel::Red => self.draft_recipe.tone_curve_red.as_deref(),
            ToneCurveChannel::Green => self.draft_recipe.tone_curve_green.as_deref(),
            ToneCurveChannel::Blue => self.draft_recipe.tone_curve_blue.as_deref(),
        }
    }

    pub fn reset_active_tone_curve(&mut self) -> bool {
        let mut changed = match self.curve_channel {
            ToneCurveChannel::Rgb => self.draft_recipe.tone_curve.take().is_some(),
            ToneCurveChannel::Red => self.draft_recipe.tone_curve_red.take().is_some(),
            ToneCurveChannel::Green => self.draft_recipe.tone_curve_green.take().is_some(),
            ToneCurveChannel::Blue => self.draft_recipe.tone_curve_blue.take().is_some(),
        };
        if self.curve_channel == ToneCurveChannel::Rgb
            && self.draft_recipe.parametric_curve.take().is_some()
        {
            changed = true;
        }
        changed
    }

    /// Inserts or updates a control point `(x, y)` in `[0, 1]` on the active
    /// point-curve channel, keeping strictly increasing `x` order.
    pub fn upsert_tone_curve_point(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let x = x.clamp(0.0, 1.0);
        let y = y.clamp(0.0, 1.0);
        let slot = match self.curve_channel {
            ToneCurveChannel::Rgb => &mut self.draft_recipe.tone_curve,
            ToneCurveChannel::Red => &mut self.draft_recipe.tone_curve_red,
            ToneCurveChannel::Green => &mut self.draft_recipe.tone_curve_green,
            ToneCurveChannel::Blue => &mut self.draft_recipe.tone_curve_blue,
        };
        let points = slot.get_or_insert_with(|| vec![[0.0, 0.0], [1.0, 1.0]]);
        if let Some(existing) = points.iter_mut().find(|p| (p[0] - x).abs() < 0.03) {
            existing[1] = y;
        } else {
            points.push([x, y]);
            points.sort_by(|a, b| a[0].total_cmp(&b[0]));
        }
    }

    pub fn toggle_section(&mut self, section: DevelopSection) {
        if !self.expanded_sections.remove(&section) {
            self.expanded_sections.insert(section);
        }
    }

    pub fn toggle_zoom(&mut self) {
        self.zoom = match self.zoom {
            ZoomLevel::FitWindow => ZoomLevel::ActualSize,
            ZoomLevel::ActualSize => ZoomLevel::FitWindow,
        };
        self.pan = (0.0, 0.0);
        self.pan_drag_last = None;
    }

    pub fn toggle_monochrome(&mut self) {
        if self.draft_recipe.monochrome.is_some() {
            self.draft_recipe.monochrome = None;
        } else {
            self.draft_recipe.monochrome = Some(MonochromeRecipe { mixer: [0.0; 8] });
        }
    }

    pub fn ensure_white_balance_mode(&mut self, absolute: bool) {
        if absolute {
            if self.draft_recipe.white_balance.is_none() {
                self.draft_recipe.white_balance_increment = None;
                self.draft_recipe.white_balance = Some(WhiteBalance {
                    temperature: 5_500.0,
                    tint: 0.0,
                });
            }
        } else if self.draft_recipe.white_balance.is_some() {
            self.draft_recipe.white_balance = None;
        }
    }
}

/// The inspector section an edit name belongs to. Unknown names fall through to
/// "Other" so new recipe fields always render.
pub fn develop_section(name: &str) -> &'static str {
    let mixer = name.strip_prefix("Monochrome ");
    match name {
        "Exposure" | "Contrast" | "Highlights" | "Shadows" | "Whites" | "Blacks" => "Light",
        "Saturation" | "Vibrance" | "White balance" | "White balance offset" => "Color",
        "Clarity" | "Texture" | "Dehaze" => "Presence",
        "Sharpening"
        | "Sharpen radius"
        | "Sharpen detail"
        | "Edge masking"
        | "Luminance noise reduction"
        | "Luminance detail"
        | "Luminance contrast"
        | "Colour noise reduction"
        | "Colour detail"
        | "Colour smoothness" => "Detail",
        "Tone curve" | "Red tone curve" | "Green tone curve" | "Blue tone curve" => "Tone curve",
        "Crop" => "Geometry",
        _ if mixer.is_some_and(|channel| {
            matches!(
                channel,
                "Red" | "Orange" | "Yellow" | "Green" | "Aqua" | "Blue" | "Purple" | "Magenta"
            )
        }) =>
        {
            "Black & white"
        }
        _ => "Other",
    }
}

pub fn format_develop_edits(recipe: &catalog::DevelopRecipe) -> Vec<(String, String)> {
    let mut edits = Vec::new();
    macro_rules! push_value {
        ($name:literal, $value:expr) => {
            if let Some(value) = $value {
                edits.push(($name.to_owned(), format!("{value:.2}")));
            }
        };
    }
    push_value!("Exposure", recipe.exposure_ev);
    push_value!("Contrast", recipe.contrast);
    push_value!("Highlights", recipe.highlights);
    push_value!("Shadows", recipe.shadows);
    push_value!("Whites", recipe.whites);
    push_value!("Blacks", recipe.blacks);
    push_value!("Saturation", recipe.saturation);
    push_value!("Vibrance", recipe.vibrance);
    push_value!("Clarity", recipe.clarity);
    push_value!("Texture", recipe.texture);
    push_value!("Dehaze", recipe.dehaze);
    if let Some(wb) = recipe.white_balance {
        edits.push((
            "White balance".into(),
            format!("{:.0} K, tint {:.2}", wb.temperature, wb.tint),
        ));
    }
    if let Some(wb) = recipe.white_balance_increment {
        edits.push((
            "White balance offset".into(),
            format!("temperature {:+.2}, tint {:+.2}", wb.temperature, wb.tint),
        ));
    }
    for (name, curve) in [
        ("Tone curve", recipe.tone_curve.as_ref()),
        ("Red tone curve", recipe.tone_curve_red.as_ref()),
        ("Green tone curve", recipe.tone_curve_green.as_ref()),
        ("Blue tone curve", recipe.tone_curve_blue.as_ref()),
    ] {
        if let Some(curve) = curve {
            edits.push((
                name.into(),
                curve
                    .iter()
                    .map(|point| format!("({:.3}, {:.3})", point[0], point[1]))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
    }
    if let Some(crop) = recipe.crop {
        edits.push((
            "Crop".into(),
            format!(
                "L {:.3}, T {:.3}, R {:.3}, B {:.3}; angle {:.2}°{}",
                crop.left,
                crop.top,
                crop.right,
                crop.bottom,
                crop.angle_degrees,
                if crop.constrain_aspect {
                    "; constrained"
                } else {
                    ""
                }
            ),
        ));
    }
    if let Some(detail) = recipe.detail {
        for (name, value) in [
            ("Sharpening", detail.sharpening),
            ("Sharpen radius", detail.sharpen_radius),
            ("Sharpen detail", detail.sharpen_detail),
            ("Edge masking", detail.edge_masking),
            (
                "Luminance noise reduction",
                detail.luminance_noise_reduction,
            ),
            ("Luminance detail", detail.luminance_detail),
            ("Luminance contrast", detail.luminance_contrast),
            ("Colour noise reduction", detail.color_noise_reduction),
            ("Colour detail", detail.color_detail),
            ("Colour smoothness", detail.color_smoothness),
        ] {
            edits.push((name.into(), format!("{value:.2}")));
        }
    }
    if let Some(monochrome) = recipe.monochrome {
        for (name, value) in [
            "Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta",
        ]
        .into_iter()
        .zip(monochrome.mixer)
        {
            edits.push((format!("Monochrome {name}"), format!("{value:.2}")));
        }
    }
    if let Some(vignette) = recipe.vignette {
        edits.extend([
            ("Vignette amount".into(), format!("{:.2}", vignette.amount)),
            (
                "Vignette midpoint".into(),
                format!("{:.2}", vignette.midpoint),
            ),
            (
                "Vignette feather".into(),
                format!("{:.2}", vignette.feather),
            ),
            (
                "Vignette roundness".into(),
                format!("{:.2}", vignette.roundness),
            ),
        ]);
    }
    if let Some(curve) = recipe.parametric_curve {
        edits.push((
            "Parametric curve".into(),
            format!(
                "H {:.2}, L {:.2}, D {:.2}, S {:.2}",
                curve[0], curve[1], curve[2], curve[3]
            ),
        ));
    }
    if let Some(matrix) = recipe.upright_homography {
        edits.push((
            "Upright homography".into(),
            matrix.map(|value| format!("{value:.3}")).join(", "),
        ));
    }
    push_value!("Manual lens distortion", recipe.lens_distortion);
    for (index, spot) in recipe.heal_spots.iter().enumerate() {
        edits.push((
            format!("{:?} spot {}", spot.kind, index + 1),
            format!(
                "to {:.3},{:.3} from {:.3},{:.3}; radius {:.3}, opacity {:.0}%, feather {:.0}%",
                spot.destination[0],
                spot.destination[1],
                spot.source[0],
                spot.source[1],
                spot.radius,
                spot.opacity * 100.0,
                spot.feather * 100.0
            ),
        ));
    }
    if let Some(grain) = recipe.grain {
        edits.push((
            "Grain".into(),
            format!(
                "amount {:.2}, size {:.2}, roughness {:.2}",
                grain.amount, grain.size, grain.roughness
            ),
        ));
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn param_set_get_parse_and_neutral_cleanup() {
        let mut recipe = DevelopRecipe::default();
        assert!(recipe.is_empty());

        let parsed = DevelopParam::Exposure
            .parse_input(&recipe, " +1.25 EV ")
            .unwrap();
        assert!((parsed - 1.25).abs() < 1e-4);
        DevelopParam::Exposure.set(&mut recipe, parsed, None);
        assert_eq!(recipe.exposure_ev, Some(1.25));
        assert_eq!(DevelopParam::Exposure.format_value(&recipe), "+1.25");

        // Returning to 0 clears back to empty
        DevelopParam::Exposure.set(&mut recipe, 0.0, None);
        assert!(recipe.is_empty());

        // Detail sub-struct activates and cleans up when zeroed
        DevelopParam::Sharpening.set(&mut recipe, 45.0, None);
        assert!(recipe.detail.is_some());
        DevelopParam::Sharpening.set(&mut recipe, 0.0, None);
        assert!(recipe.detail.is_none());

        // Every edited value must pass DevelopRecipe::validate()
        for &section in DevelopSection::ALL {
            for &param in DevelopParam::section_params(section) {
                let spec = param.spec(&recipe);
                param.set(&mut recipe, spec.max, Some((400, 300, None)));
                recipe.validate().expect("max value should validate");
                param.set(&mut recipe, spec.default, Some((400, 300, None)));
                recipe.validate().expect("default value should validate");
            }
        }
    }

    #[test]
    fn crop_draft_drag_and_filmstrip_navigation() {
        let mut state = DevelopModeState::default();
        let files = vec![
            PathBuf::from("/lib/a.jpg"),
            PathBuf::from("/lib/b.jpg"),
            PathBuf::from("/lib/c.jpg"),
        ];
        state.enter(
            files.clone(),
            Some(Path::new("/lib/b.jpg")),
            DevelopRecipe::default(),
            DevelopHistoryState::default(),
        );
        assert_eq!(state.active_index, 1);
        assert_eq!(state.step_filmstrip(1), Some(files[2].clone()));
        assert_eq!(state.step_filmstrip(1), None);
        assert_eq!(state.step_filmstrip(-2), Some(files[0].clone()));

        let mut draft = DisplayCropDraft::default();
        draft.apply_drag(CropHandle::TopLeft, 0.1, 0.1, None, 400.0, 300.0);
        draft.apply_drag(CropHandle::BottomRight, -0.1, -0.1, None, 400.0, 300.0);
        let stored = draft.to_stored_crop(400, 300, Some(6)).unwrap();
        let r = DevelopRecipe {
            crop: Some(stored),
            ..Default::default()
        };
        r.validate().unwrap();
    }
}
