//! Extracts model-authentic embeddings from the checked-in fictional calibration
//! contact sheets. Output is intentionally stdout-only so the verifier can keep
//! the biometric vectors ephemeral and retain aggregate metrics only.

use std::{env, path::PathBuf};

use anyhow::{Context, Result, bail};
use image::GenericImageView;
use rekesz::face_engine::FaceEngine;
use serde::Serialize;

#[derive(Serialize)]
struct Sample {
    identity: usize,
    variant: usize,
    detector_confidence: f32,
    embedding: Vec<f32>,
}

fn main() -> Result<()> {
    let paths = env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if paths.is_empty() {
        bail!("usage: sface-calibration-embeddings CONTACT_SHEET...");
    }
    let mut engine = FaceEngine::for_calibration()?;
    let mut samples = Vec::with_capacity(paths.len() * 20);
    for (sheet_index, path) in paths.iter().enumerate() {
        let sheet = image::open(path).with_context(|| format!("open {}", path.display()))?;
        let (width, height) = sheet.dimensions();
        for row in 0..3 {
            for column in 0..4 {
                let x0 = column * width / 4;
                let x1 = (column + 1) * width / 4;
                let y0 = row * height / 3;
                let y1 = (row + 1) * height / 3;
                let cell = sheet.crop_imm(x0, y0, x1 - x0, y1 - y0);
                let variants = match row {
                    0 => vec![(0, cell.clone()), (1, cell.brighten(18))],
                    1 => vec![(2, cell.clone()), (3, cell.brighten(-18))],
                    _ => vec![(4, cell)],
                };
                for (variant, image) in variants {
                    let faces = engine.detect(&image)?;
                    let face = faces.first().with_context(|| {
                        format!(
                            "no face in sheet {}, row {}, column {}, variant {}",
                            sheet_index + 1,
                            row,
                            column,
                            variant
                        )
                    })?;
                    if faces.len() != 1 {
                        bail!(
                            "expected one face in sheet {}, row {}, column {}, variant {}; found {}",
                            sheet_index + 1,
                            row,
                            column,
                            variant,
                            faces.len()
                        );
                    }
                    samples.push(Sample {
                        identity: sheet_index * 4 + column as usize,
                        variant,
                        detector_confidence: face.confidence,
                        embedding: engine.embedding(&image, face)?,
                    });
                }
            }
        }
    }
    serde_json::to_writer(std::io::stdout(), &samples)?;
    Ok(())
}
