//! Face alignment (5-point similarity warp), zero-copy RGB view, and pixel-box normalization.

use anyhow::{Result, bail};
use image::{DynamicImage, GenericImageView, Rgb, RgbImage, RgbaImage};

use super::DetectedFace;

pub(super) struct PixelFace {
    pub(super) bounds: [f32; 4],
    pub(super) landmarks: [[f32; 2]; 5],
    pub(super) confidence: f32,
}

impl PixelFace {
    pub(super) fn normalized(
        mut self,
        resized_width: u32,
        resized_height: u32,
    ) -> Option<DetectedFace> {
        let resized_width = resized_width as f32;
        let resized_height = resized_height as f32;
        if resized_width <= 0.0 || resized_height <= 0.0 {
            return None;
        }
        if !self.bounds.iter().all(|v| v.is_finite())
            || !self.confidence.is_finite()
            || !self
                .landmarks
                .iter()
                .all(|p| p[0].is_finite() && p[1].is_finite())
        {
            return None;
        }
        self.bounds = [
            (self.bounds[0] / resized_width).clamp(0.0, 1.0),
            (self.bounds[1] / resized_height).clamp(0.0, 1.0),
            (self.bounds[2] / resized_width).clamp(0.0, 1.0),
            (self.bounds[3] / resized_height).clamp(0.0, 1.0),
        ];
        if !(self.bounds[0] < self.bounds[2] && self.bounds[1] < self.bounds[3]) {
            return None;
        }
        for point in &mut self.landmarks {
            point[0] /= resized_width;
            point[1] /= resized_height;
            if !point[0].is_finite() || !point[1].is_finite() {
                return None;
            }
        }
        Some(DetectedFace {
            bounds: self.bounds,
            landmarks: self.landmarks,
            confidence: self.confidence,
        })
    }
}

#[cfg(test)]
pub fn cosine_similarity(left: &[f32], right: &[f32]) -> Option<f32> {
    (left.len() == right.len() && !left.is_empty()).then(|| {
        left.iter()
            .zip(right)
            .map(|(left, right)| left * right)
            .sum()
    })
}

pub(super) enum RgbPixelView<'a> {
    Rgb(&'a RgbImage),
    Rgba(&'a RgbaImage),
    OwnedRgb(RgbImage),
}

impl<'a> RgbPixelView<'a> {
    pub(super) fn from_dynamic(image: &'a DynamicImage) -> Self {
        if let Some(rgb) = image.as_rgb8() {
            Self::Rgb(rgb)
        } else if let Some(rgba) = image.as_rgba8() {
            Self::Rgba(rgba)
        } else {
            Self::OwnedRgb(image.to_rgb8())
        }
    }

    fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Rgb(img) => img.dimensions(),
            Self::Rgba(img) => img.dimensions(),
            Self::OwnedRgb(img) => img.dimensions(),
        }
    }

    #[inline]
    fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        match self {
            Self::Rgb(img) => img.get_pixel(x, y).0,
            Self::Rgba(img) => {
                let p = img.get_pixel(x, y).0;
                [p[0], p[1], p[2]]
            }
            Self::OwnedRgb(img) => img.get_pixel(x, y).0,
        }
    }
}

pub(super) fn align_face(image: &DynamicImage, face: &DetectedFace) -> Result<RgbImage> {
    const TARGET: [[f32; 2]; 5] = [
        [38.2946, 51.6963],
        [73.5318, 51.5014],
        [56.0252, 71.7366],
        [41.5493, 92.3655],
        [70.7299, 92.2041],
    ];
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        bail!("cannot align face on empty image");
    }
    let source = face
        .landmarks
        .map(|point| [point[0] * width as f32, point[1] * height as f32]);
    let transform = similarity_transform(&source, &TARGET)?;
    let determinant = transform[0] * transform[0] + transform[1] * transform[1];
    if !determinant.is_finite() || determinant <= f32::EPSILON {
        bail!("degenerate face landmark transform");
    }
    let view = RgbPixelView::from_dynamic(image);
    let mut aligned = RgbImage::new(112, 112);
    for y in 0..112 {
        for x in 0..112 {
            let dx = x as f32 - transform[2];
            let dy = y as f32 - transform[3];
            let source_x = (transform[0] * dx + transform[1] * dy) / determinant;
            let source_y = (-transform[1] * dx + transform[0] * dy) / determinant;
            aligned.put_pixel(x, y, bilinear(&view, source_x, source_y));
        }
    }
    Ok(aligned)
}

pub(super) fn similarity_transform(
    source: &[[f32; 2]; 5],
    target: &[[f32; 2]; 5],
) -> Result<[f32; 4]> {
    if !source
        .iter()
        .all(|point| point[0].is_finite() && point[1].is_finite())
    {
        bail!("non-finite face landmarks");
    }
    let source_mean = mean(source);
    let target_mean = mean(target);
    let (mut denominator, mut a, mut b) = (0.0, 0.0, 0.0);
    for (source, target) in source.iter().zip(target) {
        let (sx, sy) = (source[0] - source_mean[0], source[1] - source_mean[1]);
        let (tx, ty) = (target[0] - target_mean[0], target[1] - target_mean[1]);
        denominator += sx * sx + sy * sy;
        a += sx * tx + sy * ty;
        b += sx * ty - sy * tx;
    }
    if !denominator.is_finite() || denominator <= f32::EPSILON {
        bail!("degenerate face landmarks");
    }
    a /= denominator;
    b /= denominator;
    Ok([
        a,
        b,
        target_mean[0] - a * source_mean[0] + b * source_mean[1],
        target_mean[1] - b * source_mean[0] - a * source_mean[1],
    ])
}

fn mean(points: &[[f32; 2]; 5]) -> [f32; 2] {
    let sum = points.iter().fold([0.0, 0.0], |sum, point| {
        [sum[0] + point[0], sum[1] + point[1]]
    });
    [sum[0] / 5.0, sum[1] / 5.0]
}

fn bilinear(image: &RgbPixelView<'_>, x: f32, y: f32) -> Rgb<u8> {
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 || !(x >= 0.0 && y >= 0.0 && x < width as f32 && y < height as f32)
    {
        return Rgb([0, 0, 0]);
    }
    let (x0, y0) = (x.floor() as u32, y.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(width - 1), (y0 + 1).min(height - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let p00 = image.rgb(x0, y0);
    let p10 = image.rgb(x1, y0);
    let p01 = image.rgb(x0, y1);
    let p11 = image.rgb(x1, y1);
    let mut result = [0_u8; 3];
    for (channel, output) in result.iter_mut().enumerate() {
        let top = f32::from(p00[channel]) * (1.0 - fx) + f32::from(p10[channel]) * fx;
        let bottom = f32::from(p01[channel]) * (1.0 - fx) + f32::from(p11[channel]) * fx;
        *output = (top * (1.0 - fy) + bottom * fy).round() as u8;
    }
    Rgb(result)
}
