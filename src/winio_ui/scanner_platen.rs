//! Flatbed Scanner Platen `Canvas` painter and 8-handle interactive crop
//! controller (`winio` M2 + M3).

use std::collections::HashSet;
use std::sync::{Arc, atomic::AtomicBool};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    config::ScanColorMode,
    controller::{
        SCAN_HANDLE_PX, ScanDrag, ScanDragKind, ScanRegionFractions, ScanResizeEdges,
        fitted_preview_rect, path_display_name, region_handle_hit, zoom_view,
    },
    import::ScannedPhoto,
    preview::{DecodedImage, PreviewCache, PreviewState},
    rendering::RenderIdentity,
    sources::{
        SourceBacking,
        scanner::escl::{ScannerCapabilities, units_to_mm},
    },
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

pub const SCAN_BATCH_STRIP_H: f64 = 124.0;

pub struct ScannerPlatenState {
    pub scanner_key: Option<String>,
    pub endpoint: Option<String>,
    pub caps: Option<Arc<ScannerCapabilities>>,
    pub caps_loading: bool,
    pub job_running: bool,
    pub job_cancel: Option<Arc<AtomicBool>>,
    pub preview: Option<Arc<DecodedImage>>,
    pub region: ScanRegionFractions,
    pub drag: Option<ScanDrag>,
    pub zoom: f64,
    pub origin: (f64, f64),
    pub dpi: u32,
    pub color: ScanColorMode,
    pub status: String,
}

impl Default for ScannerPlatenState {
    fn default() -> Self {
        Self {
            scanner_key: None,
            endpoint: None,
            caps: None,
            caps_loading: false,
            job_running: false,
            job_cancel: None,
            preview: None,
            region: ScanRegionFractions {
                x0: 0.08,
                y0: 0.08,
                x1: 0.92,
                y1: 0.92,
            },
            drag: None,
            zoom: 1.0,
            origin: (0.0, 0.0),
            dpi: 300,
            color: ScanColorMode::Rgb,
            status: "Ready".to_owned(),
        }
    }
}

impl ScannerPlatenState {
    pub fn available_resolutions(&self) -> Vec<u32> {
        if let Some(caps) = &self.caps
            && !caps.resolutions.is_empty()
        {
            return caps.resolutions.clone();
        }
        vec![150, 300, 600]
    }

    pub fn available_color_modes(&self) -> Vec<ScanColorMode> {
        let all = [
            ScanColorMode::Rgb,
            ScanColorMode::Gray,
            ScanColorMode::BlackAndWhite,
        ];
        if let Some(caps) = &self.caps
            && !caps.color_modes.is_empty()
        {
            let filtered: Vec<ScanColorMode> = all
                .into_iter()
                .filter(|m| caps.color_modes.iter().any(|cm| cm == m.to_escl().as_str()))
                .collect();
            if !filtered.is_empty() {
                return filtered;
            }
        }
        all.to_vec()
    }

    pub fn region_mm_label(&self) -> String {
        let reg = self.active_region();
        let (max_w_mm, max_h_mm) = if let Some(caps) = &self.caps {
            (
                units_to_mm(f64::from(caps.platen.max_width)),
                units_to_mm(f64::from(caps.platen.max_height)),
            )
        } else {
            (210.0, 297.0)
        };
        let w_mm = (reg.x1 - reg.x0) * max_w_mm;
        let h_mm = (reg.y1 - reg.y0) * max_h_mm;
        format!("region {:.0}×{:.0} mm", w_mm, h_mm)
    }

    pub fn status_line(&self) -> String {
        if self.job_running {
            self.status.clone()
        } else if self.caps_loading {
            "Connecting to scanner…".to_owned()
        } else {
            format!(
                "{} · {} dpi · {}",
                self.status,
                self.dpi,
                self.color.label()
            )
        }
    }

    pub fn platen_rect(&self, viewport: Size) -> Rect {
        let pad = 16.0;
        let batch_h = if viewport.height > 280.0 {
            SCAN_BATCH_STRIP_H
        } else {
            0.0
        };
        let avail_w = (viewport.width - pad * 2.0).max(80.0);
        let avail_h = (viewport.height - batch_h - pad * 2.0).max(80.0);
        let img_dims = self
            .preview
            .as_ref()
            .map(|img| {
                let (w, h) = img.dimensions();
                (f64::from(w), f64::from(h))
            })
            .or_else(|| {
                self.caps.as_ref().map(|c| {
                    (
                        f64::from(c.platen.max_width.max(1)),
                        f64::from(c.platen.max_height.max(1)),
                    )
                })
            })
            .unwrap_or((210.0, 297.0)); // A4 platen aspect
        let (x, y, w, h) = fitted_preview_rect((avail_w, avail_h), img_dims);
        Rect::new(Point::new(pad + x, pad + y), Size::new(w, h))
    }

    pub fn pos_to_fraction(&self, viewport: Size, pos: Point) -> (f64, f64) {
        let r = self.platen_rect(viewport);
        let vx = ((pos.x - r.origin.x) / r.size.width.max(1.0)).clamp(0.0, 1.0);
        let vy = ((pos.y - r.origin.y) / r.size.height.max(1.0)).clamp(0.0, 1.0);
        let span = 1.0 / self.zoom.clamp(1.0, 8.0);
        (
            (self.origin.0 + vx * span).clamp(0.0, 1.0),
            (self.origin.1 + vy * span).clamp(0.0, 1.0),
        )
    }

    pub fn active_region(&self) -> ScanRegionFractions {
        self.drag.map_or(self.region, |d| d.region).normalized()
    }

    pub fn cursor_for_pos(&self, viewport: Size, pos: Point) -> CursorShape {
        let r = self.platen_rect(viewport);
        if !r.contains(pos) {
            return CursorShape::Default;
        }
        let f = self.pos_to_fraction(viewport, pos);
        let tol = (
            (SCAN_HANDLE_PX / r.size.width.max(1.0)) / self.zoom.clamp(1.0, 8.0),
            (SCAN_HANDLE_PX / r.size.height.max(1.0)) / self.zoom.clamp(1.0, 8.0),
        );
        let region = self.active_region();
        if let Some(edges) = region_handle_hit(f, region, tol) {
            return cursor_for_edges(edges);
        }
        if f.0 >= region.x0 && f.0 <= region.x1 && f.1 >= region.y0 && f.1 <= region.y1 {
            CursorShape::Move
        } else {
            CursorShape::Crosshair
        }
    }

    pub fn on_mouse_down(&mut self, viewport: Size, pos: Point) -> bool {
        let r = self.platen_rect(viewport);
        if !r.contains(pos) {
            return false;
        }
        let f = self.pos_to_fraction(viewport, pos);
        let tol = (
            (SCAN_HANDLE_PX / r.size.width.max(1.0)) / self.zoom.clamp(1.0, 8.0),
            (SCAN_HANDLE_PX / r.size.height.max(1.0)) / self.zoom.clamp(1.0, 8.0),
        );
        let region = self.region.normalized();
        let kind = if let Some(edges) = region_handle_hit(f, region, tol) {
            ScanDragKind::Resize(edges)
        } else if f.0 >= region.x0 && f.0 <= region.x1 && f.1 >= region.y0 && f.1 <= region.y1 {
            ScanDragKind::Move
        } else {
            ScanDragKind::Draw
        };
        let initial_region = match kind {
            ScanDragKind::Draw => ScanRegionFractions {
                x0: f.0,
                y0: f.1,
                x1: f.0,
                y1: f.1,
            },
            _ => region,
        };
        self.drag = Some(ScanDrag {
            kind,
            anchor: f,
            current: f,
            region: initial_region,
        });
        true
    }

    pub fn on_mouse_move(&mut self, viewport: Size, pos: Point) -> bool {
        let Some(mut drag) = self.drag else {
            return false;
        };
        let f = self.pos_to_fraction(viewport, pos);
        let dx = f.0 - drag.current.0;
        let dy = f.1 - drag.current.1;
        drag.current = f;
        match drag.kind {
            ScanDragKind::Draw => {
                drag.region = ScanRegionFractions {
                    x0: drag.anchor.0,
                    y0: drag.anchor.1,
                    x1: f.0,
                    y1: f.1,
                };
            }
            ScanDragKind::Move => {
                let w = drag.region.x1 - drag.region.x0;
                let h = drag.region.y1 - drag.region.y0;
                let nx0 = (drag.region.x0 + dx).clamp(0.0, 1.0 - w);
                let ny0 = (drag.region.y0 + dy).clamp(0.0, 1.0 - h);
                drag.region = ScanRegionFractions {
                    x0: nx0,
                    y0: ny0,
                    x1: nx0 + w,
                    y1: ny0 + h,
                };
            }
            ScanDragKind::Resize(edges) => {
                if edges.left {
                    drag.region.x0 = (drag.region.x0 + dx).clamp(0.0, drag.region.x1 - 0.02);
                }
                if edges.right {
                    drag.region.x1 = (drag.region.x1 + dx).clamp(drag.region.x0 + 0.02, 1.0);
                }
                if edges.top {
                    drag.region.y0 = (drag.region.y0 + dy).clamp(0.0, drag.region.y1 - 0.02);
                }
                if edges.bottom {
                    drag.region.y1 = (drag.region.y1 + dy).clamp(drag.region.y0 + 0.02, 1.0);
                }
            }
        }
        self.drag = Some(drag);
        true
    }

    pub fn on_mouse_up(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        let norm = drag.region.normalized();
        if (norm.x1 - norm.x0) >= 0.02 && (norm.y1 - norm.y0) >= 0.02 {
            self.region = norm;
        }
        true
    }

    pub fn on_wheel(&mut self, viewport: Size, pos: Point, delta_y: f64) {
        let anchor = self.pos_to_fraction(viewport, pos);
        let factor = if delta_y > 0.0 { 1.18 } else { 1.0 / 1.18 };
        let (z, origin) = zoom_view(self.zoom, self.origin, anchor, factor);
        self.zoom = z;
        self.origin = origin;
    }

    pub fn reset_full_area(&mut self) {
        self.region = ScanRegionFractions::FULL;
        self.zoom = 1.0;
        self.origin = (0.0, 0.0);
    }
}

pub struct PlatenPaintParams<'a> {
    pub state: &'a ScannerPlatenState,
    pub batch_photos: &'a [ScannedPhoto],
    pub selected_keys: &'a HashSet<String>,
    pub thumbnails: &'a PreviewCache,
    pub hit_regions: &'a mut Vec<(Rect, String)>,
    pub image_cache: &'a mut CanvasImageCache,
    pub palette: ThemePalette,
}

pub fn cursor_for_edges(edges: ScanResizeEdges) -> CursorShape {
    match (edges.left, edges.right, edges.top, edges.bottom) {
        (true, false, true, false) | (false, true, false, true) => CursorShape::ResizeNWSE,
        (false, true, true, false) | (true, false, false, true) => CursorShape::ResizeNESW,
        (true, false, false, false) | (false, true, false, false) => CursorShape::ResizeWE,
        (false, false, true, false) | (false, false, false, true) => CursorShape::ResizeNS,
        _ => CursorShape::Move,
    }
}

pub fn paint_scanner_platen(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    params: &mut PlatenPaintParams<'_>,
) -> Result<bool> {
    let state = params.state;
    let batch_photos = params.batch_photos;
    let selected_keys = params.selected_keys;
    let thumbnails = params.thumbnails;
    let hit_regions = &mut *params.hit_regions;
    let image_cache = &mut *params.image_cache;
    let palette = params.palette;
    ctx.clear(palette.photo_canvas_bg())?;
    hit_regions.clear();
    let mut device_lost = false;
    let platen = state.platen_rect(viewport);

    // Flatbed glass surface (light document preview when no live scan yet,
    // matching master's crisp paper platen aesthetic).
    let glass_bg = if state.preview.is_some() {
        ui::rgb(0x181c22)
    } else {
        ui::rgb(0xd8dde4)
    };
    ctx.fill_rect(SolidColorBrush::new(glass_bg), platen)?;
    ctx.draw_rect(
        BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER_STRONG)), 1.0),
        platen,
    )?;

    if let Some(preview) = &state.preview {
        match image_cache.get_or_upload(ctx, preview) {
            Ok(img) => {
                if let Err(err) = ctx.draw_image(img, platen, None)
                    && err.is_device_lost()
                {
                    device_lost = true;
                }
            }
            Err(err) if err.is_device_lost() => device_lost = true,
            Err(_) => {}
        }
    } else {
        // Subtle stylized document sheet placeholder inside the platen
        let sheet = Rect::new(
            Point::new(
                platen.origin.x + platen.size.width * 0.12,
                platen.origin.y + platen.size.height * 0.10,
            ),
            Size::new(platen.size.width * 0.76, platen.size.height * 0.80),
        );
        ctx.fill_rect(SolidColorBrush::new(ui::rgb(0xe8ecf1)), sheet)?;
        let bar_brush = SolidColorBrush::new(ui::rgb(0xb8c0cc));
        let line1 = Rect::new(
            Point::new(
                sheet.origin.x + sheet.size.width * 0.10,
                sheet.origin.y + sheet.size.height * 0.12,
            ),
            Size::new(sheet.size.width * 0.65, 10.0),
        );
        let line2 = Rect::new(
            Point::new(
                sheet.origin.x + sheet.size.width * 0.10,
                sheet.origin.y + sheet.size.height * 0.21,
            ),
            Size::new(sheet.size.width * 0.52, 10.0),
        );
        let photo_box = Rect::new(
            Point::new(
                sheet.origin.x + sheet.size.width * 0.10,
                sheet.origin.y + sheet.size.height * 0.32,
            ),
            Size::new(sheet.size.width * 0.80, sheet.size.height * 0.54),
        );
        ctx.fill_rect(bar_brush.clone(), line1)?;
        ctx.fill_rect(bar_brush.clone(), line2)?;
        ctx.fill_rect(bar_brush, photo_box)?;
    }

    // Active crop rectangle & 8 resize handles
    let reg = state.active_region();
    let span = 1.0 / state.zoom.clamp(1.0, 8.0);
    let to_screen = |fx: f64, fy: f64| -> Point {
        let sx = platen.origin.x + ((fx - state.origin.0) / span) * platen.size.width;
        let sy = platen.origin.y + ((fy - state.origin.1) / span) * platen.size.height;
        Point::new(sx, sy)
    };
    let tl = to_screen(reg.x0, reg.y0);
    let br = to_screen(reg.x1, reg.y1);
    let crop_rect = Rect::new(
        tl,
        Size::new((br.x - tl.x).max(2.0), (br.y - tl.y).max(2.0)),
    );

    ctx.push_clip(platen)?;
    ctx.draw_rect(
        BrushPen::new(SolidColorBrush::new(palette.accent()), 2.0),
        crop_rect,
    )?;

    let mx = (tl.x + br.x) * 0.5;
    let my = (tl.y + br.y) * 0.5;
    let handles = [
        Point::new(tl.x, tl.y),
        Point::new(mx, tl.y),
        Point::new(br.x, tl.y),
        Point::new(br.x, my),
        Point::new(br.x, br.y),
        Point::new(mx, br.y),
        Point::new(tl.x, br.y),
        Point::new(tl.x, my),
    ];
    for h in handles {
        let hr = Rect::new(Point::new(h.x - 4.5, h.y - 4.5), Size::new(9.0, 9.0));
        ctx.fill_round_rect(
            SolidColorBrush::new(ui::rgb(ui::TEXT_EMPHASIS)),
            hr,
            Size::new(4.5, 4.5),
        )?;
        ctx.draw_round_rect(
            BrushPen::new(SolidColorBrush::new(palette.accent()), 1.5),
            hr,
            Size::new(4.5, 4.5),
        )?;
    }
    ctx.pop_clip()?;

    // Bottom batch strip (matching master's scanner panel layout)
    if viewport.height > 280.0 {
        let strip_y = viewport.height - SCAN_BATCH_STRIP_H;
        ctx.draw_line(
            BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
            Point::new(0.0, strip_y),
            Point::new(viewport.width, strip_y),
        )?;
        if batch_photos.is_empty() {
            draw_truncated_text(
                ctx,
                palette.dim_text(),
                ui::canvas_font(12.0, FontWeight::Normal),
                Point::new(16.0, strip_y + 20.0),
                (viewport.width - 32.0).max(40.0),
                "No scans yet in this batch",
            )?;
        } else {
            let thumb_w = 92.0;
            let thumb_h = 98.0;
            let gap = 10.0;
            let mut tx = 16.0;
            let ty = strip_y + 12.0;
            let cap_font = ui::canvas_font(10.0, FontWeight::Normal);
            let badge_font = ui::canvas_font(10.0, FontWeight::SemiBold);
            for photo in batch_photos {
                if tx + thumb_w > viewport.width - 8.0 {
                    break;
                }
                let key = photo.key();
                let selected = selected_keys.contains(&key);
                let rect = Rect::new(Point::new(tx, ty), Size::new(thumb_w, thumb_h));
                ctx.fill_round_rect(
                    SolidColorBrush::new(if selected {
                        palette.selection_fill()
                    } else {
                        palette.tile_surface()
                    }),
                    rect,
                    Size::new(5.0, 5.0),
                )?;
                ctx.draw_round_rect(
                    BrushPen::new(
                        SolidColorBrush::new(if selected {
                            palette.accent()
                        } else {
                            palette.tile_border()
                        }),
                        if selected { 2.0 } else { 1.0 },
                    ),
                    rect,
                    Size::new(5.0, 5.0),
                )?;
                let img_area = Rect::new(
                    Point::new(tx + 4.0, ty + 4.0),
                    Size::new(thumb_w - 8.0, thumb_w - 18.0),
                );
                if let SourceBacking::Path(path) = &photo.primary.backing
                    && let PreviewState::Loaded(preview) =
                        thumbnails.state_for(path, RenderIdentity::default())
                {
                    match image_cache.get_or_upload(ctx, &preview.image) {
                        Ok(img) => {
                            let (iw, ih) = preview.metadata.output_dimensions;
                            let dst = fitted_rect(img_area, iw, ih);
                            if let Err(err) = ctx.draw_image(img, dst, None)
                                && err.is_device_lost()
                            {
                                device_lost = true;
                            }
                        }
                        Err(err) if err.is_device_lost() => device_lost = true,
                        Err(_) => {}
                    }
                }
                if selected {
                    draw_badge(
                        ctx,
                        Rect::new(Point::new(tx + 6.0, ty + 6.0), Size::new(16.0, 16.0)),
                        palette.accent(),
                        ui::rgb(ui::TEXT_EMPHASIS),
                        ui::rgb(ui::TEXT_EMPHASIS),
                        badge_font.clone(),
                        "✓",
                    )?;
                }
                draw_truncated_text(
                    ctx,
                    ui::rgb(ui::TEXT),
                    cap_font.clone(),
                    Point::new(tx + 4.0, ty + thumb_h - 18.0),
                    thumb_w - 8.0,
                    &path_display_name(std::path::Path::new(&photo.primary.name)),
                )?;
                hit_regions.push((rect, key));
                tx += thumb_w + gap;
            }
        }
    }

    Ok(device_lost)
}
