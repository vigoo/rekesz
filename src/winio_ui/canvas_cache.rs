//! UI-thread `DrawingImage` LRU cache and shared `Canvas` drawing primitives.

use std::collections::HashMap;

use winio::prelude::*;

use rekesz::preview::DecodedImage;

/// Bounded UI-thread cache mapping [`DecodedImage::id`] → native
/// [`DrawingImage`] uploaded with `retain_cpu_copy: false` (since
/// [`rekesz::preview::PreviewCache`] retains the CPU copy or disk cache can
/// reload it).
pub struct CanvasImageCache {
    entries: HashMap<u64, (u64, DrawingImage)>,
    clock: u64,
    capacity: usize,
}

impl CanvasImageCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
            capacity: capacity.max(16),
        }
    }

    /// Drops native textures for image IDs evicted from [`rekesz::preview::PreviewCache`].
    pub fn evict_ids(&mut self, ids: &[u64]) {
        for id in ids {
            self.entries.remove(id);
        }
    }

    /// Clears all GPU/native textures (e.g. after Direct2D `is_device_lost()`).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns a cached [`DrawingImage`] or lazily uploads `decoded` onto `ctx`.
    pub fn get_or_upload(
        &mut self,
        ctx: &DrawingContext<'_>,
        decoded: &DecodedImage,
    ) -> winio::Result<&DrawingImage> {
        let id = decoded.id();
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        if let Some((last_used, _)) = self.entries.get_mut(&id) {
            *last_used = tick;
            return Ok(&self.entries[&id].1);
        }
        let options = DrawingImageOptions::default().with_retain_cpu_copy(false);
        let uploaded =
            ctx.create_image_from_ref_with_options(decoded.as_dynamic_image(), options)?;
        self.entries.insert(id, (tick, uploaded));
        self.evict_over_capacity();
        Ok(&self.entries[&id].1)
    }

    fn evict_over_capacity(&mut self) {
        while self.entries.len() > self.capacity {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (tick, _))| *tick)
                .map(|(id, _)| *id);
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// Computes an aspect-preserving `contain` rectangle centered inside `bounds`.
pub fn fitted_rect(bounds: Rect, image_w: u32, image_h: u32) -> Rect {
    if image_w == 0 || image_h == 0 || bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
        return bounds;
    }
    let scale =
        (bounds.size.width / f64::from(image_w)).min(bounds.size.height / f64::from(image_h));
    let w = f64::from(image_w) * scale;
    let h = f64::from(image_h) * scale;
    Rect::new(
        Point::new(
            bounds.origin.x + (bounds.size.width - w) / 2.0,
            bounds.origin.y + (bounds.size.height - h) / 2.0,
        ),
        Size::new(w, h),
    )
}

/// Draws single-line text clipped to `max_width` with a trailing ellipsis when
/// it overflows.
pub fn draw_truncated_text(
    ctx: &mut DrawingContext<'_>,
    color: Color,
    font: Font,
    pos: Point,
    max_width: f64,
    text: &str,
) -> winio::Result<()> {
    if max_width <= 4.0 || text.is_empty() {
        return Ok(());
    }
    let brush = SolidColorBrush::new(color);
    let measured = ctx.measure_str(font.clone(), text)?;
    if measured.width <= max_width {
        return ctx.draw_str(brush, font, RelativePoint::zero(), pos, text);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if ctx.measure_str(font.clone(), &candidate)?.width <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut truncated: String = chars[..lo].iter().collect();
    truncated.push('…');
    ctx.draw_str(brush, font, RelativePoint::zero(), pos, truncated)
}

/// Draws a small rounded status/metadata badge pill on a photo canvas.
pub fn draw_badge(
    ctx: &mut DrawingContext<'_>,
    rect: Rect,
    bg: Color,
    border: Color,
    text_color: Color,
    font: Font,
    label: &str,
) -> winio::Result<()> {
    let radius = Size::new(4.0, 4.0);
    ctx.fill_round_rect(SolidColorBrush::new(bg), rect, radius)?;
    ctx.draw_round_rect(
        BrushPen::new(SolidColorBrush::new(border), 1.0),
        rect,
        radius,
    )?;
    if label.is_empty() {
        return Ok(());
    }
    let measured = ctx.measure_str(font.clone(), label)?;
    let inner_w = (rect.size.width - 4.0).max(0.0);
    if measured.width <= inner_w {
        let tx = rect.origin.x + ((rect.size.width - measured.width) * 0.5).max(2.0);
        let ty = rect.origin.y + ((rect.size.height - measured.height) * 0.5).max(1.0);
        ctx.draw_str(
            SolidColorBrush::new(text_color),
            font,
            RelativePoint::zero(),
            Point::new(tx, ty),
            label,
        )
    } else {
        let ty = rect.origin.y + ((rect.size.height - measured.height) * 0.5).max(1.0);
        draw_truncated_text(
            ctx,
            text_color,
            font,
            Point::new(rect.origin.x + 4.0, ty),
            (rect.size.width - 8.0).max(0.0),
            label,
        )
    }
}
