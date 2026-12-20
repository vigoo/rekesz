//! Pure-Rust Mapbox SDF glyph PBF decoder, antialiased text rasterizer,
//! collision-avoiding label placer, and stop-pin callout renderer.
//!
//! Uses the bundled `Noto_Sans_Regular/0-255.pbf` SDF font atlas so all map
//! rendering (interactive Map view and static Story snapshots) remains 100%
//! self-contained with zero system-font dependencies.

use std::sync::OnceLock;

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

const GLYPHS_0_255: &[u8] = include_bytes!("../../assets/map/glyphs/Noto_Sans_Regular/0-255.pbf");
const SDF_BUFFER: f32 = 3.0;
const EM_SIZE: f32 = 24.0;
const BASELINE_DOWN: f32 = 26.0;

static BUNDLED_ATLAS: OnceLock<GlyphAtlas> = OnceLock::new();

#[derive(Clone, Debug)]
struct SdfGlyph {
    width: u32,
    height: u32,
    left: i32,
    top: i32,
    advance: u32,
    bitmap: Vec<u8>,
}

const MAX_GLYPH_DIM: u32 = 1024;

impl SdfGlyph {
    fn bitmap_width(&self) -> usize {
        self.width as usize + (SDF_BUFFER as usize) * 2
    }

    fn bitmap_height(&self) -> usize {
        self.height as usize + (SDF_BUFFER as usize) * 2
    }

    fn sample_bilinear(&self, u: f32, v: f32) -> f32 {
        let bw = self.bitmap_width();
        let bh = self.bitmap_height();
        if self.bitmap.is_empty()
            || bw == 0
            || bh == 0
            || !u.is_finite()
            || !v.is_finite()
            || u < -1.0
            || v < -1.0
            || u > bw as f32 + 1.0
            || v > bh as f32 + 1.0
            || self.bitmap.len() < bw.saturating_mul(bh)
        {
            return 0.0;
        }
        let x = u - 0.5;
        let y = v - 0.5;
        let x0 = x.floor() as isize;
        let y0 = y.floor() as isize;
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;

        let at = |ix: isize, iy: isize| -> f32 {
            if ix < 0 || iy < 0 || ix >= bw as isize || iy >= bh as isize {
                0.0
            } else {
                f32::from(self.bitmap[iy as usize * bw + ix as usize]) / 255.0
            }
        };

        let c00 = at(x0, y0);
        let c10 = at(x0 + 1, y0);
        let c01 = at(x0, y0 + 1);
        let c11 = at(x0 + 1, y0 + 1);
        let top = c00 + (c10 - c00) * fx;
        let bot = c01 + (c11 - c01) * fx;
        top + (bot - top) * fy
    }
}

/// Decoded Mapbox SDF glyph table for codepoints `0..=255`.
pub(crate) struct GlyphAtlas {
    glyphs: Vec<Option<SdfGlyph>>,
}

impl GlyphAtlas {
    pub(crate) fn bundled() -> &'static Self {
        BUNDLED_ATLAS.get_or_init(|| {
            Self::parse_pbf(GLYPHS_0_255).unwrap_or_else(|_| Self {
                glyphs: vec![None; 256],
            })
        })
    }

    pub(crate) fn parse_pbf(data: &[u8]) -> Result<Self, String> {
        let mut glyphs: Vec<Option<SdfGlyph>> = vec![None; 256];
        let mut pos = 0;
        while pos < data.len() {
            let (tag, next) = read_varint(data, pos)?;
            pos = next;
            let field = tag >> 3;
            let wire = tag & 7;
            if field == 1 && wire == 2 {
                let (len, next) = read_varint(data, pos)?;
                let len = usize::try_from(len)
                    .map_err(|_| "fontstack length overflow in glyph pbf".to_owned())?;
                let end = next
                    .checked_add(len)
                    .filter(|&e| e <= data.len())
                    .ok_or_else(|| "truncated fontstack in glyph pbf".to_owned())?;
                parse_fontstack(&data[next..end], &mut glyphs)?;
                pos = end;
            } else {
                pos = skip_field(data, pos, wire)?;
            }
        }
        Ok(Self { glyphs })
    }

    #[cfg(test)]
    pub(crate) fn glyph_count(&self) -> usize {
        self.glyphs.iter().filter(|g| g.is_some()).count()
    }

    fn lookup(&self, ch: char) -> Option<&SdfGlyph> {
        let code = map_char_to_latin1(ch)?;
        self.glyphs.get(code as usize).and_then(|g| g.as_ref())
    }

    /// Returns `(width_px, line_height_px)` for `text` rendered at `font_px`.
    pub(crate) fn measure(&self, text: &str, font_px: f32, letter_spacing_px: f32) -> (f32, f32) {
        let scale = font_px / EM_SIZE;
        let mut width = 0.0_f32;
        let mut count = 0usize;
        for ch in text.chars() {
            if let Some(glyph) = self.lookup(ch) {
                if count > 0 {
                    width += letter_spacing_px;
                }
                width += glyph.advance as f32 * scale;
                count += 1;
            }
        }
        (width, font_px * 1.15)
    }

    /// Returns the fraction of non-whitespace characters in `text` that can be
    /// rendered by this atlas (after Latin-Extended transliteration).
    pub(crate) fn renderable_ratio(&self, text: &str) -> f32 {
        let mut total = 0usize;
        let mut ok = 0usize;
        for ch in text.chars() {
            if ch.is_whitespace() {
                continue;
            }
            total += 1;
            if self.lookup(ch).is_some() {
                ok += 1;
            }
        }
        if total == 0 {
            0.0
        } else {
            ok as f32 / total as f32
        }
    }

    /// Renders antialiased SDF text with an optional halo directly into a
    /// premultiplied-RGBA `tiny_skia::Pixmap`.
    ///
    /// `(x_left, y_center)` is the left edge and vertical optical center of the
    /// rendered text.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_text(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x_left: f32,
        y_center: f32,
        font_px: f32,
        letter_spacing_px: f32,
        bold: bool,
        fill_rgba: [u8; 4],
        halo_rgba: [u8; 4],
        halo_px: f32,
    ) {
        if text.is_empty()
            || !font_px.is_finite()
            || font_px <= 1.0
            || !x_left.is_finite()
            || !y_center.is_finite()
            || !letter_spacing_px.is_finite()
            || !halo_px.is_finite()
        {
            return;
        }
        let scale = font_px / EM_SIZE;
        // Cap height spans y_down = 9..26 (optical center ~17.5 -> baseline = y_center + 8.5 * scale).
        let baseline_y = y_center + 8.0 * scale;

        let mut positioned: Vec<(f32, &SdfGlyph)> = Vec::new();
        let mut pen_x = x_left;
        for ch in text.chars() {
            let Some(glyph) = self.lookup(ch) else {
                continue;
            };
            if !positioned.is_empty() {
                pen_x += letter_spacing_px;
            }
            positioned.push((pen_x, glyph));
            pen_x += glyph.advance as f32 * scale;
        }
        if positioned.is_empty() {
            return;
        }

        // In Mapbox SDF, 1 em-pixel corresponds to 0.125 (32/255) in distance units,
        // with the contour edge at 0.75 (192/255).
        let fill_edge = if bold { 0.695 } else { 0.75 };
        let aa = (0.72 / (scale * 8.0)).clamp(0.025, 0.13);

        // Pass 1: Halo for all glyphs first so adjacent glyph halos never darken
        // neighboring glyph fills.
        if halo_rgba[3] > 0 && halo_px > 0.05 {
            let halo_em_px = (halo_px / scale).min(SDF_BUFFER - 0.2);
            let halo_edge = (fill_edge - halo_em_px * 0.125).max(0.10);
            for &(gx, glyph) in &positioned {
                blit_sdf_glyph(
                    pixmap, glyph, gx, baseline_y, scale, halo_edge, aa, halo_rgba,
                );
            }
        }

        // Pass 2: Glyph fill on top.
        if fill_rgba[3] > 0 {
            for &(gx, glyph) in &positioned {
                blit_sdf_glyph(
                    pixmap, glyph, gx, baseline_y, scale, fill_edge, aa, fill_rgba,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_sdf_glyph(
    pixmap: &mut Pixmap,
    glyph: &SdfGlyph,
    pen_x: f32,
    baseline_y: f32,
    scale: f32,
    edge: f32,
    aa: f32,
    rgba: [u8; 4],
) {
    if glyph.width == 0
        || glyph.height == 0
        || glyph.bitmap.is_empty()
        || !pen_x.is_finite()
        || !baseline_y.is_finite()
        || !scale.is_finite()
        || scale <= 0.0
        || !edge.is_finite()
        || !aa.is_finite()
    {
        return;
    }
    let bw = glyph.bitmap_width() as f32;
    let bh = glyph.bitmap_height() as f32;

    // Top-left of buffered SDF bitmap in screen pixels.
    let dst_x0 = pen_x + (glyph.left as f32 - SDF_BUFFER) * scale;
    let dst_y0 = baseline_y + (-BASELINE_DOWN - glyph.top as f32 - SDF_BUFFER) * scale;
    let dst_x1 = dst_x0 + bw * scale;
    let dst_y1 = dst_y0 + bh * scale;
    if !dst_x0.is_finite() || !dst_y0.is_finite() || !dst_x1.is_finite() || !dst_y1.is_finite() {
        return;
    }

    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let ix0 = (dst_x0.floor() as i32).max(0);
    let iy0 = (dst_y0.floor() as i32).max(0);
    let ix1 = (dst_x1.ceil() as i32).min(pw);
    let iy1 = (dst_y1.ceil() as i32).min(ph);
    if ix0 >= ix1 || iy0 >= iy1 {
        return;
    }

    let inv_scale = 1.0 / scale;
    let src_r = f32::from(rgba[0]) / 255.0;
    let src_g = f32::from(rgba[1]) / 255.0;
    let src_b = f32::from(rgba[2]) / 255.0;
    let src_a_max = f32::from(rgba[3]) / 255.0;
    let data = pixmap.data_mut();
    let stride = pw as usize;

    for py in iy0..iy1 {
        let v = (py as f32 + 0.5 - dst_y0) * inv_scale;
        let row_off = py as usize * stride;
        for px in ix0..ix1 {
            let u = (px as f32 + 0.5 - dst_x0) * inv_scale;
            let dist = glyph.sample_bilinear(u, v);
            let cov = smoothstep(edge - aa, edge + aa, dist);
            let sa = cov * src_a_max;
            if !sa.is_finite() || sa <= 0.002 {
                continue;
            }
            let idx = (row_off + px as usize) * 4;
            let inv_sa = 1.0 - sa;
            // Destination is premultiplied RGBA.
            let dr = f32::from(data[idx]) / 255.0;
            let dg = f32::from(data[idx + 1]) / 255.0;
            let db = f32::from(data[idx + 2]) / 255.0;
            let da = f32::from(data[idx + 3]) / 255.0;

            let out_r = src_r * sa + dr * inv_sa;
            let out_g = src_g * sa + dg * inv_sa;
            let out_b = src_b * sa + db * inv_sa;
            let out_a = sa + da * inv_sa;

            data[idx] = (out_r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            data[idx + 1] = (out_g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            data[idx + 2] = (out_b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            data[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if !edge0.is_finite() || !edge1.is_finite() || !x.is_finite() {
        return 0.0;
    }
    if edge1 <= edge0 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Maps Unicode Latin characters outside `0..=255` onto the closest Latin-1
/// glyph in the bundled `0-255.pbf` atlas (covers Hungarian, Croatian,
/// Slovenian, Romanian, Czech, Polish, Turkish, etc.).
pub(crate) fn map_char_to_latin1(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if cp <= 255 {
        return Some(cp as u8);
    }
    let mapped = match ch {
        'ő' | 'ō' | 'ŏ' => 'ö',
        'Ő' | 'Ō' | 'Ŏ' => 'Ö',
        'ű' | 'ū' | 'ŭ' | 'ů' | 'ų' => 'ü',
        'Ű' | 'Ū' | 'Ŭ' | 'Ů' | 'Ų' => 'Ü',
        'ā' | 'ă' | 'ą' => 'a',
        'Ā' | 'Ă' | 'Ą' => 'A',
        'ć' | 'č' | 'ĉ' | 'ċ' => 'c',
        'Ć' | 'Č' | 'Ĉ' | 'Ċ' => 'C',
        'ď' | 'đ' => 'd',
        'Ď' | 'Đ' => 'D',
        'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => 'E',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => 'G',
        'ĥ' | 'ħ' => 'h',
        'Ĥ' | 'Ħ' => 'H',
        'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => 'I',
        'ĵ' => 'j',
        'Ĵ' => 'J',
        'ķ' => 'k',
        'Ķ' => 'K',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => 'L',
        'ń' | 'ņ' | 'ň' => 'n',
        'Ń' | 'Ņ' | 'Ň' => 'N',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'Ŕ' | 'Ŗ' | 'Ř' => 'R',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'Ś' | 'Ŝ' | 'Ş' | 'Š' | 'Ș' => 'S',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'Ţ' | 'Ť' | 'Ŧ' | 'Ț' => 'T',
        'ŵ' => 'w',
        'Ŵ' => 'W',
        'ŷ' => 'y',
        'Ŷ' | 'Ÿ' => 'Y',
        'ź' | 'ż' | 'ž' => 'z',
        'Ź' | 'Ż' | 'Ž' => 'Z',
        '–' | '—' | '−' => '-',
        '’' | '‘' | 'ʼ' => '\'',
        '“' | '”' => '"',
        _ => return None,
    };
    Some(mapped as u8)
}

fn parse_fontstack(data: &[u8], out: &mut [Option<SdfGlyph>]) -> Result<(), String> {
    let mut pos = 0;
    while pos < data.len() {
        let (tag, next) = read_varint(data, pos)?;
        pos = next;
        let field = tag >> 3;
        let wire = tag & 7;
        if field == 3 && wire == 2 {
            let (len, next) = read_varint(data, pos)?;
            let len = usize::try_from(len)
                .map_err(|_| "glyph entry length overflow in pbf".to_owned())?;
            let end = next
                .checked_add(len)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| "truncated glyph entry in pbf".to_owned())?;
            if let Some((id, glyph)) = parse_glyph(&data[next..end])?
                && (id as usize) < out.len()
            {
                out[id as usize] = Some(glyph);
            }
            pos = end;
        } else {
            pos = skip_field(data, pos, wire)?;
        }
    }
    Ok(())
}

fn parse_glyph(data: &[u8]) -> Result<Option<(u32, SdfGlyph)>, String> {
    let mut id: Option<u32> = None;
    let mut bitmap: Vec<u8> = Vec::new();
    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut left: i32 = 0;
    let mut top: i32 = 0;
    let mut advance: u32 = 0;

    let mut pos = 0;
    while pos < data.len() {
        let (tag, next) = read_varint(data, pos)?;
        pos = next;
        let field = tag >> 3;
        let wire = tag & 7;
        match (field, wire) {
            (1, 0) => {
                let (v, next) = read_varint(data, pos)?;
                id = u32::try_from(v).ok();
                pos = next;
            }
            (2, 2) => {
                let (len, next) = read_varint(data, pos)?;
                let len =
                    usize::try_from(len).map_err(|_| "glyph bitmap length overflow".to_owned())?;
                let end = next
                    .checked_add(len)
                    .filter(|&e| e <= data.len())
                    .ok_or_else(|| "truncated glyph bitmap".to_owned())?;
                bitmap = data[next..end].to_vec();
                pos = end;
            }
            (3, 0) => {
                let (v, next) = read_varint(data, pos)?;
                width = u32::try_from(v).unwrap_or(u32::MAX);
                pos = next;
            }
            (4, 0) => {
                let (v, next) = read_varint(data, pos)?;
                height = u32::try_from(v).unwrap_or(u32::MAX);
                pos = next;
            }
            (5, 0) => {
                let (v, next) = read_varint(data, pos)?;
                left = zigzag_decode(v);
                pos = next;
            }
            (6, 0) => {
                let (v, next) = read_varint(data, pos)?;
                top = zigzag_decode(v);
                pos = next;
            }
            (7, 0) => {
                let (v, next) = read_varint(data, pos)?;
                advance = u32::try_from(v).unwrap_or(0);
                pos = next;
            }
            _ => {
                pos = skip_field(data, pos, wire)?;
            }
        }
    }

    let Some(id) = id else {
        return Ok(None);
    };
    let buf2 = (SDF_BUFFER as usize) * 2;
    let valid_dims = width <= MAX_GLYPH_DIM && height <= MAX_GLYPH_DIM;
    let expected = if valid_dims && width > 0 && height > 0 {
        (width as usize).checked_add(buf2).and_then(|bw| {
            (height as usize)
                .checked_add(buf2)
                .and_then(|bh| bw.checked_mul(bh))
        })
    } else if valid_dims && width == 0 && height == 0 {
        Some(0)
    } else {
        None
    };
    match expected {
        Some(exp) if exp == 0 || bitmap.len() == exp => {}
        _ => {
            bitmap.clear();
            width = 0;
            height = 0;
        }
    }
    Ok(Some((
        id,
        SdfGlyph {
            width,
            height,
            left,
            top,
            advance,
            bitmap,
        },
    )))
}

#[inline]
fn zigzag_decode(v: u64) -> i32 {
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

fn read_varint(data: &[u8], mut pos: usize) -> Result<(u64, usize), String> {
    let mut val = 0_u64;
    let mut shift = 0_u32;
    loop {
        let &byte = data
            .get(pos)
            .ok_or_else(|| "unexpected EOF reading varint".to_owned())?;
        pos += 1;
        val |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok((val, pos));
        }
        shift += 7;
        if shift >= 64 {
            return Err("varint overflow in glyph pbf".to_owned());
        }
    }
}

fn skip_field(data: &[u8], pos: usize, wire: u64) -> Result<usize, String> {
    match wire {
        0 => Ok(read_varint(data, pos)?.1),
        1 => pos
            .checked_add(8)
            .filter(|&e| e <= data.len())
            .ok_or_else(|| "truncated fixed64".to_owned()),
        2 => {
            let (len, next) = read_varint(data, pos)?;
            let len =
                usize::try_from(len).map_err(|_| "length-delimited field overflow".to_owned())?;
            next.checked_add(len)
                .filter(|&e| e <= data.len())
                .ok_or_else(|| "truncated length-delimited field".to_owned())
        }
        5 => pos
            .checked_add(4)
            .filter(|&e| e <= data.len())
            .ok_or_else(|| "truncated fixed32".to_owned()),
        _ => Err(format!("unsupported protobuf wire type {wire}")),
    }
}

/// Axis-aligned screen-space bounding box used for label collision avoidance.
#[derive(Clone, Copy, Debug)]
pub struct LabelRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl LabelRect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub fn intersects(&self, other: &Self, padding: f32) -> bool {
        self.x0 - padding < other.x1
            && self.x1 + padding > other.x0
            && self.y0 - padding < other.y1
            && self.y1 + padding > other.y0
    }
}

/// Greedy priority-order collision avoider for map labels and stop callouts.
pub struct LabelPlacer {
    width: f32,
    height: f32,
    edge_margin: f32,
    placed: Vec<LabelRect>,
}

impl LabelPlacer {
    pub fn new(width: u32, height: u32, edge_margin: f32) -> Self {
        Self {
            width: width as f32,
            height: height as f32,
            edge_margin,
            placed: Vec::new(),
        }
    }

    /// Reserves an already-occupied region (e.g., a stop pin) so subsequent
    /// labels won't cover it.
    pub fn reserve(&mut self, rect: LabelRect) {
        self.placed.push(rect);
    }

    /// Attempts to place `rect` with `padding` clearance from previously placed
    /// boxes and `edge_margin` from the viewport edges.
    pub fn try_place(&mut self, rect: LabelRect, padding: f32) -> bool {
        if !rect.x0.is_finite()
            || !rect.y0.is_finite()
            || !rect.x1.is_finite()
            || !rect.y1.is_finite()
            || !padding.is_finite()
            || rect.x1 < rect.x0
            || rect.y1 < rect.y0
        {
            return false;
        }
        if rect.x0 < self.edge_margin
            || rect.y0 < self.edge_margin
            || rect.x1 > self.width - self.edge_margin
            || rect.y1 > self.height - self.edge_margin
        {
            return false;
        }
        if self
            .placed
            .iter()
            .any(|existing| existing.intersects(&rect, padding))
        {
            return false;
        }
        self.placed.push(rect);
        true
    }
}

/// Shortens a geocoded or Google Maps stop label into a concise place name
/// suitable for a map callout badge (e.g. `"Poggio Picenze, AQ, Italy"` ->
/// `"Poggio Picenze"`). Returns `None` for blank, raw coordinate-only, or
/// auto-draft placeholder labels like `"Stop 1 (42.34, 13.56)"`.
pub fn concise_stop_callout_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if looks_like_coordinate_pair(trimmed) || looks_like_auto_stop_placeholder(trimmed) {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    // Skip leading raw coordinates (e.g. "42.345, 13.567, Italy"), house numbers ("12a"),
    // or street-number lines ("123 Main St, Naples, Italy") when a place name follows.
    let mut chosen = parts[0];
    for (idx, &seg) in parts.iter().enumerate() {
        let has_next = idx + 1 < parts.len();
        let is_num_or_house = is_numeric_or_house_token(seg);
        let is_street_with_number = has_next && starts_with_street_number(seg);
        if is_num_or_house || is_street_with_number {
            if has_next {
                continue;
            }
            // If every segment was purely numeric (e.g. coordinates), skip badge altogether.
            if is_num_or_house {
                return None;
            }
        }
        chosen = strip_leading_postcode(seg);
        break;
    }
    if chosen.is_empty() || is_numeric_or_house_token(chosen) {
        return None;
    }
    let clean: String = if chosen.chars().count() > 26 {
        let mut s: String = chosen.chars().take(23).collect();
        s.push_str("...");
        s
    } else {
        chosen.to_owned()
    };
    let atlas = GlyphAtlas::bundled();
    if atlas.renderable_ratio(&clean) < 0.5 {
        return None;
    }
    Some(clean)
}

fn is_numeric_or_house_token(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return true;
    }
    if t.parse::<f64>().is_ok_and(f64::is_finite) {
        return true;
    }
    // House numbers like "12a", "12-14", "12/B".
    let has_digit = t.bytes().any(|b| b.is_ascii_digit());
    let letters = t.chars().filter(|c| c.is_alphabetic()).count();
    has_digit && letters <= 1 && t.len() <= 8
}

fn is_postcode_token(t: &str) -> bool {
    // Bare 4-6 digit postal codes (e.g. "1000", "00100")
    if (4..=6).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    // European country-prefixed postcodes (e.g. "A-6020", "H-1051", "CH-8001", "D-80331").
    if let Some((prefix, digits)) = t.split_once('-')
        && (1..=2).contains(&prefix.len())
        && prefix.bytes().all(|b| b.is_ascii_alphabetic())
        && (4..=6).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    false
}

fn starts_with_street_number(s: &str) -> bool {
    let mut words = s.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    let Some(second) = words.next() else {
        return false;
    };
    // "123 Main St" (short house number + street word), NOT "1000 Budapest" or "A-6020 Innsbruck".
    let house_like = is_numeric_or_house_token(first) && !is_postcode_token(first);
    house_like && second.chars().any(|c| c.is_alphabetic())
}

fn strip_leading_postcode(s: &str) -> &str {
    let mut words = s.splitn(2, char::is_whitespace);
    if let (Some(first), Some(rest)) = (words.next(), words.next())
        && is_postcode_token(first)
    {
        let rest_trim = rest.trim();
        if !rest_trim.is_empty() {
            return rest_trim;
        }
    }
    s
}

fn looks_like_auto_stop_placeholder(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("Stop ") else {
        return false;
    };
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return false;
    }
    let after = rest[digits_len..].trim();
    after.is_empty()
        || (after.starts_with('(')
            && after.ends_with(')')
            && looks_like_coordinate_pair(&after[1..after.len() - 1]))
}

fn looks_like_coordinate_pair(s: &str) -> bool {
    let Some((a, b)) = s.split_once(',') else {
        return false;
    };
    a.trim().parse::<f64>().is_ok_and(f64::is_finite)
        && b.trim().parse::<f64>().is_ok_and(f64::is_finite)
}

/// Draws a rounded pill badge with crisp Noto Sans SDF text for a story
/// map stop pin, choosing the first non-overlapping offset around `(pin_x, pin_y)`.
pub fn draw_stop_callout_badge(
    pixmap: &mut Pixmap,
    placer: &mut LabelPlacer,
    pin_x: f32,
    pin_y: f32,
    label: &str,
    accent_rgba: [u8; 4],
    theme: super::MapTheme,
) -> bool {
    let atlas = GlyphAtlas::bundled();
    let font_px = 13.5_f32;
    let (text_w, text_h) = atlas.measure(label, font_px, 0.2);
    if text_w < 1.0 {
        return false;
    }
    let pad_x = 8.0_f32;
    let pad_y = 4.0_f32;
    let pill_w = text_w + pad_x * 2.0;
    let pill_h = text_h + pad_y * 2.0;
    let pin_gap = 18.0_f32;

    // Candidate pill top-left coordinates in preferred visual order around pin.
    let candidates = [
        (pin_x + pin_gap, pin_y - pill_h * 0.5),              // right
        (pin_x - pin_gap - pill_w, pin_y - pill_h * 0.5),     // left
        (pin_x - pill_w * 0.5, pin_y - pin_gap - pill_h),     // top
        (pin_x - pill_w * 0.5, pin_y + pin_gap),              // bottom
        (pin_x + pin_gap, pin_y - pin_gap - pill_h),          // top-right
        (pin_x - pin_gap - pill_w, pin_y - pin_gap - pill_h), // top-left
        (pin_x + pin_gap, pin_y + pin_gap),                   // bottom-right
        (pin_x - pin_gap - pill_w, pin_y + pin_gap),          // bottom-left
    ];

    let chosen = candidates
        .into_iter()
        .find(|&(x0, y0)| placer.try_place(LabelRect::new(x0, y0, x0 + pill_w, y0 + pill_h), 4.0));
    let Some((x0, y0)) = chosen else {
        return false;
    };

    let (pill_bg, border_alpha, text_rgba, halo_rgba) = match theme {
        super::MapTheme::Dark => (
            Color::from_rgba8(15, 20, 26, 224),
            195u8,
            [248, 250, 252, 255],
            [10, 14, 18, 160],
        ),
        super::MapTheme::Light => (
            Color::from_rgba8(255, 255, 255, 242),
            225u8,
            [24, 30, 38, 255],
            [255, 255, 255, 180],
        ),
    };

    if let Some(pill) = rounded_rect_path(x0, y0, pill_w, pill_h, 5.5) {
        let mut bg = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        bg.set_color(pill_bg);
        pixmap.fill_path(&pill, &bg, FillRule::Winding, Transform::identity(), None);

        let mut border = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        border.set_color(Color::from_rgba8(
            accent_rgba[0],
            accent_rgba[1],
            accent_rgba[2],
            border_alpha,
        ));
        pixmap.stroke_path(
            &pill,
            &border,
            &Stroke {
                width: 1.4,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }

    atlas.draw_text(
        pixmap,
        label,
        x0 + pad_x,
        y0 + pill_h * 0.5,
        font_px,
        0.2,
        true,
        text_rgba,
        halo_rgba,
        0.8,
    );
    true
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<tiny_skia::Path> {
    let r = radius.min(w * 0.5).min(h * 0.5);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn bundled_glyph_atlas_decodes_latin_and_accents() {
        let atlas = GlyphAtlas::bundled();
        assert!(
            atlas.glyph_count() >= 200,
            "expected >=200 decoded SDF glyphs, got {}",
            atlas.glyph_count()
        );
        let (w, h) = atlas.measure("Sorrento", 14.0, 0.0);
        assert!(w > 40.0 && w < 100.0, "unexpected text width {w}");
        assert!(h > 12.0 && h < 24.0, "unexpected text height {h}");
        // Hungarian/Balkan Latin Extended characters map cleanly onto bundled glyphs.
        assert_eq!(atlas.renderable_ratio("Győr · Šibenik · Brașov"), 1.0);
        assert!(atlas.renderable_ratio("Αθήνα") < 0.5);
    }

    #[test]
    fn sdf_text_draws_visible_pixels_with_halo() {
        let atlas = GlyphAtlas::bundled();
        let mut pixmap = Pixmap::new(200, 60).unwrap();
        pixmap.fill(Color::from_rgba8(30, 50, 60, 255));
        let before = pixmap.data().to_vec();
        atlas.draw_text(
            &mut pixmap,
            "Roma 1234 m",
            12.0,
            30.0,
            15.0,
            0.0,
            true,
            [248, 248, 248, 255],
            [12, 16, 20, 220],
            1.6,
        );
        let bright_pixels = pixmap
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] > 200 && px[1] > 200 && px[2] > 200)
            .count();
        assert!(
            bright_pixels > 80,
            "expected crisp white glyph pixels, got {bright_pixels}"
        );
        assert_ne!(pixmap.data(), before.as_slice());
    }

    #[test]
    fn label_placer_prevents_overlaps_and_respects_margins() {
        let mut placer = LabelPlacer::new(200, 100, 8.0);
        // Outside left margin -> rejected.
        assert!(!placer.try_place(LabelRect::new(2.0, 20.0, 60.0, 36.0), 4.0));
        // Inside bounds -> accepted.
        assert!(placer.try_place(LabelRect::new(20.0, 20.0, 80.0, 36.0), 4.0));
        // Overlapping within padding -> rejected.
        assert!(!placer.try_place(LabelRect::new(82.0, 22.0, 140.0, 38.0), 4.0));
        // Separated beyond padding -> accepted.
        assert!(placer.try_place(LabelRect::new(86.0, 22.0, 146.0, 38.0), 4.0));
    }

    #[test]
    fn concise_stop_callout_label_cleans_addresses_and_skips_coords() {
        assert_eq!(
            concise_stop_callout_label("Poggio Picenze, AQ, Italy").as_deref(),
            Some("Poggio Picenze")
        );
        assert_eq!(
            concise_stop_callout_label("San Marino").as_deref(),
            Some("San Marino")
        );
        assert_eq!(concise_stop_callout_label("42.345, 13.567"), None);
        assert_eq!(
            concise_stop_callout_label("Stop 1 (42.3456, 13.5678)"),
            None
        );
        assert_eq!(concise_stop_callout_label("Stop 2"), None);
        assert_eq!(concise_stop_callout_label("   "), None);
        assert_eq!(
            concise_stop_callout_label("123 Main St, Naples, Italy").as_deref(),
            Some("Naples")
        );
        assert_eq!(
            concise_stop_callout_label("42.345, 13.567, Italy").as_deref(),
            Some("Italy")
        );
        assert_eq!(
            concise_stop_callout_label("1000 Budapest, Hungary").as_deref(),
            Some("Budapest")
        );
        assert_eq!(
            concise_stop_callout_label("A-6020 Innsbruck, Austria").as_deref(),
            Some("Innsbruck")
        );
        assert_eq!(
            concise_stop_callout_label("H-1051 Budapest, Hungary").as_deref(),
            Some("Budapest")
        );
        assert_eq!(
            concise_stop_callout_label("Nan, Thailand").as_deref(),
            Some("Nan")
        );
        assert_eq!(concise_stop_callout_label("Nan").as_deref(), Some("Nan"));
        assert!(!looks_like_coordinate_pair("Nan, Inf"));
        assert_eq!(
            concise_stop_callout_label("A Very Long European Place Name Indeed").as_deref(),
            Some("A Very Long European Pl...")
        );
    }

    #[test]
    fn malformed_huge_glyph_dimensions_do_not_overflow_or_panic() {
        // Craft a minimal PBF with width = 0xffff_fffa, height = 0xffff_fffa, 1-byte bitmap.
        fn push_varint(mut v: u64, out: &mut Vec<u8>) {
            while v >= 0x80 {
                out.push((v as u8 & 0x7f) | 0x80);
                v >>= 7;
            }
            out.push(v as u8);
        }
        let mut glyph = Vec::new();
        glyph.push(1 << 3);
        push_varint(65, &mut glyph); // id = 'A'
        glyph.push((2 << 3) | 2);
        push_varint(1, &mut glyph);
        glyph.push(255); // 1-byte bitmap
        glyph.push(3 << 3);
        push_varint(0xffff_fffa, &mut glyph); // width
        glyph.push(4 << 3);
        push_varint(0xffff_fffa, &mut glyph); // height
        glyph.push(7 << 3);
        push_varint(10, &mut glyph); // advance

        let mut stack = Vec::new();
        stack.push((3 << 3) | 2);
        push_varint(glyph.len() as u64, &mut stack);
        stack.extend_from_slice(&glyph);

        let mut root = Vec::new();
        root.push((1 << 3) | 2);
        push_varint(stack.len() as u64, &mut root);
        root.extend_from_slice(&stack);

        let atlas = GlyphAtlas::parse_pbf(&root).unwrap();
        let mut pixmap = Pixmap::new(64, 64).unwrap();
        atlas.draw_text(
            &mut pixmap,
            "A",
            10.0,
            20.0,
            14.0,
            0.0,
            false,
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            1.0,
        );
        // NaN inputs must be rejected cleanly without panicking or corrupting pixels.
        let mut placer = LabelPlacer::new(64, 64, 4.0);
        assert!(!placer.try_place(LabelRect::new(f32::NAN, 0.0, 10.0, 10.0), 2.0));
        atlas.draw_text(
            &mut pixmap,
            "A",
            f32::NAN,
            f32::INFINITY,
            f32::NAN,
            0.0,
            false,
            [255, 255, 255, 255],
            [0, 0, 0, 255],
            1.0,
        );
    }

    #[test]
    fn stop_callout_badge_places_next_to_reserved_pin() {
        let mut pixmap = Pixmap::new(400, 300).unwrap();
        pixmap.fill(Color::from_rgba8(30, 50, 60, 255));
        let mut placer = LabelPlacer::new(400, 300, 12.0);
        placer.reserve(LabelRect::new(
            100.0 - 12.0,
            120.0 - 12.0,
            100.0 + 12.0,
            120.0 + 12.0,
        ));
        assert!(draw_stop_callout_badge(
            &mut pixmap,
            &mut placer,
            100.0,
            120.0,
            "San Marino",
            [239, 68, 68, 255],
            crate::map::MapTheme::Dark,
        ));
        assert!(draw_stop_callout_badge(
            &mut pixmap,
            &mut placer,
            240.0,
            120.0,
            "Sorrento",
            [34, 197, 94, 255],
            crate::map::MapTheme::Light,
        ));
    }
}
