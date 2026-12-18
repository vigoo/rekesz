//! Develop recipe formatting and inspector section grouping.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::{
    catalog,
    rendering::{RenderIdentity, RenderMode},
};

pub const DEVELOP_PANEL_WIDTH: f32 = 320.0;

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
