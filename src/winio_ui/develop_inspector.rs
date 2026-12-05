//! Develop Edits Inspector `Canvas` painter themed via `SystemColors` (`winio` M1).

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    catalog::DevelopRecipe,
    controller::{develop_section, format_develop_edits},
    ui::{self, ThemePalette},
};

use super::canvas_cache::{draw_badge, draw_truncated_text};

const SECTIONS: &[&str] = &[
    "Light",
    "Color",
    "Presence",
    "Detail",
    "Tone curve",
    "Geometry",
    "Black & white",
    "Other",
];

pub fn paint_develop_inspector(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    filename: Option<&str>,
    recipe: Option<&DevelopRecipe>,
    developed: bool,
    palette: ThemePalette,
) -> Result<()> {
    ctx.clear(palette.system.window_background)?;

    // Crisp left separator dividing inspector from the dark photo canvas.
    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
        Point::zero(),
        Point::new(0.0, viewport.height),
    )?;

    let title_font = ui::canvas_font(13.0, FontWeight::SemiBold);
    let heading_font = ui::canvas_font(11.5, FontWeight::SemiBold);
    let label_font = ui::canvas_font(11.5, FontWeight::Normal);
    let value_font = ui::canvas_font(11.5, FontWeight::Medium);
    let badge_font = ui::canvas_font(10.5, FontWeight::SemiBold);
    let mut y = 14.0;
    let x = 14.0;
    let w = (viewport.width - 28.0).max(40.0);

    // Header row: filename + Developed/Baseline status pill
    let title = filename.unwrap_or("Develop Inspector");
    let badge_w = 72.0;
    draw_truncated_text(
        ctx,
        palette.system.text,
        title_font,
        Point::new(x, y),
        (w - badge_w - 8.0).max(40.0),
        title,
    )?;
    draw_badge(
        ctx,
        Rect::new(
            Point::new(x + w - badge_w, y - 2.0),
            Size::new(badge_w, 22.0),
        ),
        if developed {
            palette.accent()
        } else {
            palette.system.control_background
        },
        palette.system.border,
        if developed {
            palette.system.selection_text
        } else {
            palette.system.text
        },
        badge_font,
        if developed { "Developed" } else { "Baseline" },
    )?;
    y += 26.0;

    let edit_count = recipe.map(|r| format_develop_edits(r).len()).unwrap_or(0);
    let subtitle = if recipe.is_some() {
        format!(
            "{edit_count} active {}",
            if edit_count == 1 { "edit" } else { "edits" }
        )
    } else {
        "No develop edits".to_owned()
    };
    draw_truncated_text(
        ctx,
        palette.dim_text(),
        label_font.clone(),
        Point::new(x, y),
        w,
        &subtitle,
    )?;
    y += 22.0;

    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
        Point::new(x, y),
        Point::new(x + w, y),
    )?;
    y += 14.0;

    let Some(recipe) = recipe else {
        draw_truncated_text(
            ctx,
            palette.dim_text(),
            label_font,
            Point::new(x, y),
            w,
            "This image has no develop edits.",
        )?;
        return Ok(());
    };

    let edits = format_develop_edits(recipe);
    if edits.is_empty() {
        draw_truncated_text(
            ctx,
            palette.dim_text(),
            label_font,
            Point::new(x, y),
            w,
            "Recipe has no active adjustments.",
        )?;
        return Ok(());
    }

    for section in SECTIONS {
        let rows: Vec<&(String, String)> = edits
            .iter()
            .filter(|(name, _)| develop_section(name) == *section)
            .collect();
        if rows.is_empty() {
            continue;
        }
        if y > viewport.height {
            break;
        }
        draw_truncated_text(
            ctx,
            palette.dim_text(),
            heading_font.clone(),
            Point::new(x, y),
            w,
            section,
        )?;
        y += 18.0;
        ctx.draw_line(
            BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
            Point::new(x, y),
            Point::new(x + w, y),
        )?;
        y += 6.0;

        for (name, value) in rows {
            if y > viewport.height {
                break;
            }
            draw_truncated_text(
                ctx,
                palette.system.text,
                label_font.clone(),
                Point::new(x, y),
                w * 0.58,
                name,
            )?;
            draw_truncated_text(
                ctx,
                palette.system.text,
                value_font.clone(),
                Point::new(x + w * 0.60, y),
                w * 0.40,
                value,
            )?;
            y += 16.0;

            if let Ok(num) = value.parse::<f64>() {
                let range = if name == "Exposure" { 5.0 } else { 100.0 };
                let norm = (num / range).clamp(-1.0, 1.0);
                let track = Rect::new(Point::new(x, y), Size::new(w, 4.0));
                ctx.fill_round_rect(
                    SolidColorBrush::new(palette.track_bg()),
                    track,
                    Size::new(2.0, 2.0),
                )?;
                let center = x + w / 2.0;
                let fill_w = (norm.abs() * (w / 2.0)).max(2.0);
                let fill_x = if norm >= 0.0 { center } else { center - fill_w };
                let fill = Rect::new(Point::new(fill_x, y), Size::new(fill_w, 4.0));
                ctx.fill_round_rect(
                    SolidColorBrush::new(palette.accent()),
                    fill,
                    Size::new(2.0, 2.0),
                )?;
                y += 10.0;
            } else {
                y += 4.0;
            }
        }
        y += 8.0;
    }

    Ok(())
}
