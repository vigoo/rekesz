use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::Path,
};

use anyhow::{Context, Result, bail};
use rekesz::catalog::{DevelopRecipe, LightroomInspectedEntry, inspect_lightroom_recipes};

use crate::{ManifestItem, ParityManifest};

pub fn run_select(root: &Path, catalog: &Path, out_dir: &Path, target_count: usize) -> Result<()> {
    eprintln!(
        "Scanning Lightroom catalog read-only (mode=ro&immutable=1): {}",
        catalog.display()
    );
    let summary = inspect_lightroom_recipes(root, catalog, 25)?;
    eprintln!(
        "Scanned {} catalog rows ({} virtual copies skipped), {} matched candidate entries in {}",
        summary.total_images,
        summary.skipped_virtual_copies,
        summary.entries.len(),
        root.display()
    );
    if summary.entries.is_empty() {
        bail!(
            "no matching entries found between {} and {}",
            catalog.display(),
            root.display()
        );
    }

    let root_canon = root
        .canonicalize()
        .with_context(|| format!("failed to canonicalize {}", root.display()))?;

    let mut chosen_indices = Vec::<usize>::new();
    let mut chosen_map = BTreeMap::<usize, Vec<String>>::new();
    let mut used_stems = HashSet::<String>::new();
    let mut folder_counts = BTreeMap::<String, usize>::new();

    let buckets = build_buckets();
    for bucket in &buckets {
        let mut candidates: Vec<(usize, f64)> = summary
            .entries
            .iter()
            .enumerate()
            .filter(|(idx, entry)| {
                let stem_lower = entry.stem.to_ascii_lowercase();
                if used_stems.contains(&stem_lower) && !chosen_map.contains_key(idx) {
                    return false;
                }
                (bucket.predicate)(entry)
            })
            .map(|(idx, entry)| {
                let already_bonus = if chosen_map.contains_key(&idx) {
                    -500.0
                } else {
                    0.0
                };
                let folder_key = entry
                    .relative_path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let folder_penalty =
                    folder_counts.get(&folder_key).copied().unwrap_or(0) as f64 * 35.0;
                let score = base_quality_score(entry) + (bucket.scorer)(entry) + already_bonus
                    - folder_penalty;
                (idx, score)
            })
            .collect();

        candidates.sort_by(|a, b| {
            b.1.total_cmp(&a.1).then_with(|| {
                summary.entries[a.0]
                    .file_name
                    .cmp(&summary.entries[b.0].file_name)
            })
        });

        let mut picked = 0_usize;
        for (idx, _score) in candidates {
            if picked >= bucket.quota {
                break;
            }
            let stem_lower = summary.entries[idx].stem.to_ascii_lowercase();
            if !chosen_map.contains_key(&idx) && !used_stems.insert(stem_lower) {
                continue;
            }
            if !chosen_map.contains_key(&idx) {
                chosen_indices.push(idx);
                let folder_key = summary.entries[idx]
                    .relative_path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                *folder_counts.entry(folder_key).or_default() += 1;
            }
            chosen_map
                .entry(idx)
                .or_default()
                .push(bucket.name.to_owned());
            picked += 1;
        }
    }

    // Fill remaining slots up to target_count with diverse multi-attribute edits.
    if chosen_indices.len() < target_count {
        let mut extras: Vec<(usize, f64)> = summary
            .entries
            .iter()
            .enumerate()
            .filter(|(idx, entry)| {
                !chosen_map.contains_key(idx)
                    && !used_stems.contains(&entry.stem.to_ascii_lowercase())
                    && !entry.recipe.is_empty()
            })
            .map(|(idx, entry)| {
                let tags = active_tags(entry);
                let score = base_quality_score(entry) + tags.len() as f64 * 12.0;
                (idx, score)
            })
            .collect();
        extras.sort_by(|a, b| {
            b.1.total_cmp(&a.1).then_with(|| {
                summary.entries[a.0]
                    .file_name
                    .cmp(&summary.entries[b.0].file_name)
            })
        });
        for (idx, _score) in extras {
            if chosen_indices.len() >= target_count {
                break;
            }
            let stem_lower = summary.entries[idx].stem.to_ascii_lowercase();
            if !used_stems.insert(stem_lower) {
                continue;
            }
            chosen_indices.push(idx);
            chosen_map
                .entry(idx)
                .or_default()
                .push("extra_diverse".to_owned());
        }
    }

    let mut items = Vec::with_capacity(chosen_indices.len());
    for (order, idx) in chosen_indices.into_iter().enumerate() {
        let entry = &summary.entries[idx];
        let id = format!("{:02}_{}", order + 1, sanitize_id(&entry.stem));
        let source_path = root_canon.join(&entry.relative_path);
        let tags = active_tags(entry);
        let buckets = chosen_map.remove(&idx).unwrap_or_default();
        items.push(ManifestItem {
            id,
            relative_path: entry.relative_path.clone(),
            source_path,
            file_name: entry.file_name.clone(),
            stem: entry.stem.clone(),
            extension: entry.extension.clone(),
            stem_occurrences_in_catalog: entry.stem_occurrences_in_catalog,
            file_name_occurrences_in_catalog: entry.file_name_occurrences_in_catalog,
            is_raw: entry.is_raw,
            process_version: entry.process_version.clone(),
            camera_profile: entry.camera_profile.clone(),
            look_name: entry.look_name.clone(),
            buckets,
            active_tags: tags,
            recipe: entry.recipe.clone(),
            unsupported_properties: entry.unsupported_properties.clone(),
            fidelity_warnings: entry.fidelity_warnings.clone(),
        });
    }

    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create {}", out_dir.display()))?;
    let refs_dir = out_dir.join("lrc-refs");
    fs::create_dir_all(&refs_dir)
        .with_context(|| format!("failed to create {}", refs_dir.display()))?;

    let manifest = ParityManifest {
        library_root: root_canon,
        lightroom_catalog: catalog.to_path_buf(),
        items,
    };

    let manifest_path = out_dir.join("manifest.json");
    let manifest_json = serde_json::to_string_pretty(&manifest)?;
    fs::write(&manifest_path, format!("{manifest_json}\n"))
        .with_context(|| format!("failed to write {}", manifest_path.display()))?;

    let filter_path = out_dir.join("lrc-filter.txt");
    let filter_text = build_lrc_filter_instructions(&manifest, &refs_dir);
    fs::write(&filter_path, filter_text)
        .with_context(|| format!("failed to write {}", filter_path.display()))?;

    let plugin_dir = out_dir.join("rekesz_parity.lrdevplugin");
    write_lrc_plugin(&plugin_dir, &refs_dir, &manifest)?;

    print_selection_summary(
        &manifest,
        &manifest_path,
        &filter_path,
        &refs_dir,
        &plugin_dir,
    );
    Ok(())
}

struct SelectionBucket {
    name: &'static str,
    quota: usize,
    predicate: fn(&LightroomInspectedEntry) -> bool,
    scorer: fn(&LightroomInspectedEntry) -> f64,
}

fn build_buckets() -> Vec<SelectionBucket> {
    vec![
        // 1. Clean unedited baselines (isolate RAW camera profile / Look baseline)
        SelectionBucket {
            name: "baseline_raw_adobe_color",
            quota: 2,
            predicate: |e| {
                e.is_raw && e.recipe.is_empty() && e.look_name.as_deref() == Some("Adobe Color")
            },
            scorer: |_| 10.0,
        },
        SelectionBucket {
            name: "baseline_raw_adobe_standard",
            quota: 2,
            predicate: |e| {
                e.is_raw
                    && e.recipe.is_empty()
                    && e.look_name.is_none()
                    && e.camera_profile.as_deref() == Some("Adobe Standard")
            },
            scorer: |_| 10.0,
        },
        SelectionBucket {
            name: "baseline_non_raw",
            quota: 1,
            predicate: |e| !e.is_raw && e.recipe.is_empty(),
            scorer: |_| 10.0,
        },
        // 2. Basic tone & exposure (RAW & non-RAW)
        SelectionBucket {
            name: "tone_shadows_exposure_pos_raw",
            quota: 2,
            predicate: |e| {
                e.is_raw
                    && e.recipe.exposure_ev.unwrap_or(0.0) >= 0.4
                    && e.recipe.shadows.unwrap_or(0.0) >= 30.0
            },
            scorer: |e| {
                f64::from(e.recipe.exposure_ev.unwrap_or(0.0)) * 20.0
                    + f64::from(e.recipe.shadows.unwrap_or(0.0)) * 0.5
            },
        },
        SelectionBucket {
            name: "tone_highlights_recovery_raw",
            quota: 2,
            predicate: |e| e.is_raw && e.recipe.highlights.unwrap_or(0.0) <= -50.0,
            scorer: |e| {
                f64::from(-e.recipe.highlights.unwrap_or(0.0))
                    + f64::from(e.recipe.whites.unwrap_or(0.0).abs()) * 0.3
            },
        },
        SelectionBucket {
            name: "tone_contrast_whites_blacks_raw",
            quota: 2,
            predicate: |e| {
                e.is_raw
                    && e.recipe.contrast.unwrap_or(0.0).abs() >= 20.0
                    && (e.recipe.whites.unwrap_or(0.0).abs() >= 20.0
                        || e.recipe.blacks.unwrap_or(0.0).abs() >= 20.0)
            },
            scorer: |e| {
                f64::from(e.recipe.contrast.unwrap_or(0.0).abs())
                    + f64::from(e.recipe.whites.unwrap_or(0.0).abs()) * 0.5
                    + f64::from(e.recipe.blacks.unwrap_or(0.0).abs()) * 0.5
            },
        },
        SelectionBucket {
            name: "tone_basic_non_raw",
            quota: 2,
            predicate: |e| {
                !e.is_raw
                    && (e.recipe.highlights.unwrap_or(0.0).abs() >= 30.0
                        || e.recipe.shadows.unwrap_or(0.0).abs() >= 30.0)
            },
            scorer: |e| {
                f64::from(e.recipe.highlights.unwrap_or(0.0).abs())
                    + f64::from(e.recipe.shadows.unwrap_or(0.0).abs())
                    + f64::from(e.recipe.exposure_ev.unwrap_or(0.0).abs()) * 25.0
            },
        },
        // 3. White Balance (RAW custom temp/tint + non-RAW incremental)
        SelectionBucket {
            name: "wb_custom_warm_raw",
            quota: 2,
            predicate: |e| {
                e.is_raw
                    && e.recipe
                        .white_balance
                        .is_some_and(|wb| wb.temperature >= 6200.0)
            },
            scorer: |e| {
                let wb = e.recipe.white_balance.unwrap();
                f64::from((wb.temperature - 5500.0).min(8000.0)) * 0.01 + f64::from(wb.tint.abs())
            },
        },
        SelectionBucket {
            name: "wb_custom_cool_tint_raw",
            quota: 2,
            predicate: |e| {
                e.is_raw
                    && e.recipe
                        .white_balance
                        .is_some_and(|wb| wb.temperature <= 4300.0 || wb.tint.abs() >= 18.0)
            },
            scorer: |e| {
                let wb = e.recipe.white_balance.unwrap();
                f64::from((5000.0 - wb.temperature).max(0.0)) * 0.02
                    + f64::from(wb.tint.abs()) * 1.5
            },
        },
        SelectionBucket {
            name: "wb_incremental_non_raw",
            quota: 2,
            predicate: |e| {
                !e.is_raw
                    && e.recipe
                        .white_balance_increment
                        .is_some_and(|wb| wb.temperature.abs() >= 8.0 || wb.tint.abs() >= 5.0)
            },
            scorer: |e| {
                let wb = e.recipe.white_balance_increment.unwrap();
                f64::from(wb.temperature.abs()) * 2.0 + f64::from(wb.tint.abs()) * 2.0
            },
        },
        // 4. Vibrance & Saturation
        SelectionBucket {
            name: "color_vibrance_sat_pos",
            quota: 2,
            predicate: |e| {
                e.recipe.vibrance.unwrap_or(0.0) >= 25.0
                    || e.recipe.saturation.unwrap_or(0.0) >= 20.0
            },
            scorer: |e| {
                f64::from(e.recipe.vibrance.unwrap_or(0.0))
                    + f64::from(e.recipe.saturation.unwrap_or(0.0)) * 1.2
            },
        },
        SelectionBucket {
            name: "color_desat_neg",
            quota: 1,
            predicate: |e| {
                e.recipe.monochrome.is_none()
                    && (e.recipe.vibrance.unwrap_or(0.0) <= -20.0
                        || e.recipe.saturation.unwrap_or(0.0) <= -20.0)
            },
            scorer: |e| {
                f64::from(-e.recipe.vibrance.unwrap_or(0.0))
                    + f64::from(-e.recipe.saturation.unwrap_or(0.0))
            },
        },
        // 5. Presence: Texture, Clarity, Dehaze (pos & neg, RAW & non-RAW)
        SelectionBucket {
            name: "texture_pos_raw",
            quota: 2,
            predicate: |e| e.is_raw && e.recipe.texture.unwrap_or(0.0) >= 20.0,
            scorer: |e| f64::from(e.recipe.texture.unwrap_or(0.0)),
        },
        SelectionBucket {
            name: "texture_neg",
            quota: 1,
            predicate: |e| e.recipe.texture.unwrap_or(0.0) <= -10.0,
            scorer: |e| f64::from(-e.recipe.texture.unwrap_or(0.0)),
        },
        SelectionBucket {
            name: "texture_non_raw",
            quota: 1,
            predicate: |e| !e.is_raw && e.recipe.texture.unwrap_or(0.0).abs() >= 15.0,
            scorer: |e| f64::from(e.recipe.texture.unwrap_or(0.0).abs()),
        },
        SelectionBucket {
            name: "clarity_pos_raw",
            quota: 2,
            predicate: |e| e.is_raw && e.recipe.clarity.unwrap_or(0.0) >= 30.0,
            scorer: |e| f64::from(e.recipe.clarity.unwrap_or(0.0)),
        },
        SelectionBucket {
            name: "clarity_neg",
            quota: 1,
            predicate: |e| e.recipe.clarity.unwrap_or(0.0) <= -15.0,
            scorer: |e| f64::from(-e.recipe.clarity.unwrap_or(0.0)),
        },
        SelectionBucket {
            name: "clarity_non_raw",
            quota: 1,
            predicate: |e| !e.is_raw && e.recipe.clarity.unwrap_or(0.0).abs() >= 25.0,
            scorer: |e| f64::from(e.recipe.clarity.unwrap_or(0.0).abs()),
        },
        SelectionBucket {
            name: "dehaze_pos",
            quota: 2,
            predicate: |e| e.recipe.dehaze.unwrap_or(0.0) >= 20.0,
            scorer: |e| f64::from(e.recipe.dehaze.unwrap_or(0.0)),
        },
        SelectionBucket {
            name: "dehaze_neg",
            quota: 1,
            predicate: |e| e.recipe.dehaze.unwrap_or(0.0) <= -15.0,
            scorer: |e| f64::from(-e.recipe.dehaze.unwrap_or(0.0)),
        },
        SelectionBucket {
            name: "presence_combo",
            quota: 2,
            predicate: |e| {
                e.recipe.texture.unwrap_or(0.0).abs() >= 10.0
                    && e.recipe.clarity.unwrap_or(0.0).abs() >= 10.0
                    && e.recipe.dehaze.unwrap_or(0.0).abs() >= 10.0
            },
            scorer: |e| {
                f64::from(e.recipe.texture.unwrap_or(0.0).abs())
                    + f64::from(e.recipe.clarity.unwrap_or(0.0).abs())
                    + f64::from(e.recipe.dehaze.unwrap_or(0.0).abs())
            },
        },
        // 6. Detail (Noise Reduction & Sharpening)
        SelectionBucket {
            name: "detail_luma_nr_raw",
            quota: 2,
            predicate: |e| {
                e.is_raw
                    && e.recipe
                        .detail
                        .is_some_and(|d| d.luminance_noise_reduction >= 45.0)
            },
            scorer: |e| f64::from(e.recipe.detail.unwrap().luminance_noise_reduction),
        },
        SelectionBucket {
            name: "detail_sharpen_custom",
            quota: 2,
            predicate: |e| {
                e.recipe.detail.is_some_and(|d| {
                    d.edge_masking > 0.0
                        || (d.sharpening > 0.0
                            && (d.sharpening - 25.0).abs() > 1.0
                            && (d.sharpening - 40.0).abs() > 1.0)
                        || d.luminance_contrast > 0.0
                })
            },
            scorer: |e| {
                let d = e.recipe.detail.unwrap();
                f64::from(d.sharpening)
                    + f64::from(d.edge_masking) * 2.0
                    + f64::from(d.luminance_contrast)
            },
        },
        // 7. Geometry (Crop, Straighten Rotation, Upright Homography)
        SelectionBucket {
            name: "crop_only_raw",
            quota: 1,
            predicate: |e| {
                e.is_raw
                    && e.recipe.crop.is_some_and(|c| {
                        c.angle_degrees.abs() < 0.05 && crop_area_fraction(c) < 0.85
                    })
            },
            scorer: |e| (1.0 - crop_area_fraction(e.recipe.crop.unwrap())) * 100.0,
        },
        SelectionBucket {
            name: "crop_only_non_raw",
            quota: 1,
            predicate: |e| {
                !e.is_raw
                    && e.recipe.crop.is_some_and(|c| {
                        c.angle_degrees.abs() < 0.05 && crop_area_fraction(c) < 0.85
                    })
            },
            scorer: |e| (1.0 - crop_area_fraction(e.recipe.crop.unwrap())) * 100.0,
        },
        SelectionBucket {
            name: "crop_angle_pos",
            quota: 2,
            predicate: |e| e.recipe.crop.is_some_and(|c| c.angle_degrees >= 1.5),
            scorer: |e| f64::from(e.recipe.crop.unwrap().angle_degrees) * 10.0,
        },
        SelectionBucket {
            name: "crop_angle_neg",
            quota: 2,
            predicate: |e| e.recipe.crop.is_some_and(|c| c.angle_degrees <= -1.5),
            scorer: |e| f64::from(-e.recipe.crop.unwrap().angle_degrees) * 10.0,
        },
        SelectionBucket {
            name: "upright_homography",
            quota: 3,
            predicate: |e| e.recipe.upright_homography.is_some(),
            scorer: |e| {
                let m = e.recipe.upright_homography.unwrap();
                // Prefer matrices with noticeable perspective / rotation components.
                f64::from(m[6].abs() + m[7].abs()) * 200.0
                    + f64::from(m[1].abs() + m[3].abs()) * 50.0
            },
        },
        // 8. Parametric Curve & Monochrome
        SelectionBucket {
            name: "parametric_curve",
            quota: 2,
            predicate: |e| e.recipe.parametric_curve.is_some(),
            scorer: |e| {
                e.recipe
                    .parametric_curve
                    .unwrap()
                    .iter()
                    .map(|v| f64::from(v.abs()))
                    .sum()
            },
        },
        SelectionBucket {
            name: "monochrome_custom_mixer",
            quota: 2,
            predicate: |e| {
                e.recipe
                    .monochrome
                    .is_some_and(|m| m.mixer.iter().any(|w| w.abs() > 0.5))
            },
            scorer: |e| {
                e.recipe
                    .monochrome
                    .unwrap()
                    .mixer
                    .iter()
                    .map(|w| f64::from(w.abs()))
                    .sum()
            },
        },
        SelectionBucket {
            name: "monochrome_standard",
            quota: 1,
            predicate: |e| {
                e.recipe
                    .monochrome
                    .is_some_and(|m| m.mixer.iter().all(|w| w.abs() <= 0.5))
            },
            scorer: |e| active_tags(e).len() as f64 * 5.0,
        },
        // 9. Vignette, Heal, Grain
        SelectionBucket {
            name: "vignette_dark",
            quota: 2,
            predicate: |e| e.recipe.vignette.is_some_and(|v| v.amount <= -15.0),
            scorer: |e| {
                let v = e.recipe.vignette.unwrap();
                f64::from(-v.amount)
                    + f64::from((v.midpoint - 50.0).abs()) * 0.5
                    + f64::from((v.feather - 50.0).abs()) * 0.5
                    + f64::from(v.roundness.abs()) * 0.5
            },
        },
        SelectionBucket {
            name: "vignette_bright",
            quota: 1,
            predicate: |e| e.recipe.vignette.is_some_and(|v| v.amount >= 10.0),
            scorer: |e| f64::from(e.recipe.vignette.unwrap().amount),
        },
        SelectionBucket {
            name: "heal_spots",
            quota: 2,
            predicate: |e| !e.recipe.heal_spots.is_empty(),
            scorer: |e| e.recipe.heal_spots.len() as f64 * 50.0,
        },
        SelectionBucket {
            name: "grain",
            quota: 2,
            predicate: |e| e.recipe.grain.is_some(),
            scorer: |e| f64::from(e.recipe.grain.unwrap().amount),
        },
        // 10. Multi-attribute "kitchen sink" stress tests
        SelectionBucket {
            name: "kitchen_sink_raw",
            quota: 4,
            predicate: |e| e.is_raw && feature_group_count(&e.recipe) >= 5,
            scorer: |e| {
                feature_group_count(&e.recipe) as f64 * 30.0 + active_tags(e).len() as f64 * 8.0
            },
        },
        SelectionBucket {
            name: "kitchen_sink_non_raw",
            quota: 2,
            predicate: |e| !e.is_raw && feature_group_count(&e.recipe) >= 4,
            scorer: |e| {
                feature_group_count(&e.recipe) as f64 * 30.0 + active_tags(e).len() as f64 * 8.0
            },
        },
    ]
}

fn base_quality_score(entry: &LightroomInspectedEntry) -> f64 {
    let mut score = 0.0;
    // Strongly prefer globally unique stems/filenames so LRC's Library Filter
    // selects every benchmark photo 1:1 in a single paste with zero export collisions.
    if entry.stem_occurrences_in_catalog == 1 {
        score += 800.0;
    } else if entry.file_name_occurrences_in_catalog == 1 {
        score += 500.0;
    } else {
        score -= 400.0;
    }
    // Prefer modern PV 15.4 / 11.0 slightly over 6.7 when otherwise equal.
    match entry.process_version.as_str() {
        "15.4" => score += 15.0,
        "11.0" => score += 8.0,
        _ => {}
    }
    score
}

fn crop_area_fraction(crop: rekesz::catalog::Crop) -> f64 {
    f64::from((crop.right - crop.left).max(0.0) * (crop.bottom - crop.top).max(0.0))
}

fn feature_group_count(recipe: &DevelopRecipe) -> usize {
    let mut groups = 0;
    if recipe.exposure_ev.is_some()
        || recipe.contrast.is_some()
        || recipe.highlights.is_some()
        || recipe.shadows.is_some()
        || recipe.whites.is_some()
        || recipe.blacks.is_some()
    {
        groups += 1;
    }
    if recipe.white_balance.is_some() || recipe.white_balance_increment.is_some() {
        groups += 1;
    }
    if recipe.vibrance.is_some() || recipe.saturation.is_some() {
        groups += 1;
    }
    if recipe.clarity.is_some() {
        groups += 1;
    }
    if recipe.texture.is_some() {
        groups += 1;
    }
    if recipe.dehaze.is_some() {
        groups += 1;
    }
    if recipe.detail.is_some() {
        groups += 1;
    }
    if recipe.crop.is_some() {
        groups += 1;
    }
    if recipe.upright_homography.is_some() {
        groups += 1;
    }
    if recipe.parametric_curve.is_some() || recipe.tone_curve.is_some() {
        groups += 1;
    }
    if recipe.monochrome.is_some() {
        groups += 1;
    }
    if recipe.vignette.is_some() {
        groups += 1;
    }
    if !recipe.heal_spots.is_empty() {
        groups += 1;
    }
    if recipe.grain.is_some() {
        groups += 1;
    }
    groups
}

pub fn active_tags(entry: &LightroomInspectedEntry) -> Vec<String> {
    let mut tags = BTreeSet::<String>::new();
    tags.insert(if entry.is_raw { "raw" } else { "non-raw" }.to_owned());
    let r = &entry.recipe;
    if r.is_empty() {
        tags.insert("baseline".to_owned());
    }
    if r.exposure_ev.is_some() {
        tags.insert("exposure".to_owned());
    }
    if r.contrast.is_some() {
        tags.insert("contrast".to_owned());
    }
    if r.highlights.is_some() {
        tags.insert("highlights".to_owned());
    }
    if r.shadows.is_some() {
        tags.insert("shadows".to_owned());
    }
    if r.whites.is_some() {
        tags.insert("whites".to_owned());
    }
    if r.blacks.is_some() {
        tags.insert("blacks".to_owned());
    }
    if r.white_balance.is_some() {
        tags.insert("wb_custom".to_owned());
    }
    if r.white_balance_increment.is_some() {
        tags.insert("wb_increment".to_owned());
    }
    if r.vibrance.is_some() {
        tags.insert("vibrance".to_owned());
    }
    if r.saturation.is_some() {
        tags.insert("saturation".to_owned());
    }
    if r.clarity.is_some() {
        tags.insert("clarity".to_owned());
    }
    if r.texture.is_some() {
        tags.insert("texture".to_owned());
    }
    if r.dehaze.is_some() {
        tags.insert("dehaze".to_owned());
    }
    if let Some(d) = r.detail {
        if d.luminance_noise_reduction > 0.0 || d.color_noise_reduction > 0.0 {
            tags.insert("detail_nr".to_owned());
        }
        if d.sharpening > 0.0 {
            tags.insert("detail_sharpen".to_owned());
        }
    }
    if let Some(c) = r.crop {
        tags.insert("crop".to_owned());
        if c.angle_degrees.abs() >= 0.5 {
            tags.insert("crop_angle".to_owned());
        }
    }
    if r.upright_homography.is_some() {
        tags.insert("upright".to_owned());
    }
    if r.parametric_curve.is_some() {
        tags.insert("parametric_curve".to_owned());
    }
    if r.tone_curve.is_some()
        || r.tone_curve_red.is_some()
        || r.tone_curve_green.is_some()
        || r.tone_curve_blue.is_some()
    {
        tags.insert("tone_curve".to_owned());
    }
    if let Some(m) = r.monochrome {
        tags.insert("monochrome".to_owned());
        if m.mixer.iter().any(|w| w.abs() > 0.5) {
            tags.insert("gray_mixer".to_owned());
        }
    }
    if r.vignette.is_some() {
        tags.insert("vignette".to_owned());
    }
    if r.lens_distortion.is_some() {
        tags.insert("lens_distortion".to_owned());
    }
    if !r.heal_spots.is_empty() {
        tags.insert("heal".to_owned());
    }
    if r.grain.is_some() {
        tags.insert("grain".to_owned());
    }
    if feature_group_count(r) >= 5 {
        tags.insert("kitchen_sink".to_owned());
    }
    tags.into_iter().collect()
}

fn sanitize_id(stem: &str) -> String {
    let mut out = String::with_capacity(stem.len());
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "image".to_owned()
    } else {
        out
    }
}

fn build_lrc_filter_instructions(manifest: &ParityManifest, refs_dir: &Path) -> String {
    let mut out = String::new();
    let unique_items: Vec<&ManifestItem> = manifest
        .items
        .iter()
        .filter(|i| i.file_name_occurrences_in_catalog == 1)
        .collect();
    let non_unique_items: Vec<&ManifestItem> = manifest
        .items
        .iter()
        .filter(|i| i.file_name_occurrences_in_catalog > 1)
        .collect();

    out.push_str("# Lightroom Classic Parity Reference Export Instructions\n\n");
    out.push_str(&format!(
        "Total selected photos: {} ({} globally unique filename, {} need folder disambiguation)\n\n",
        manifest.items.len(),
        unique_items.len(),
        non_unique_items.len(),
    ));
    out.push_str("## Export Settings in Lightroom Classic\n");
    out.push_str(&format!(
        "- Export To: Specific Folder -> {}\n",
        refs_dir.display()
    ));
    out.push_str("- File Naming: Original Filename (no rename)\n");
    out.push_str("- Image Format: PNG (or TIFF 8-bit / JPEG 100% — PNG recommended)\n");
    out.push_str("- Color Space: sRGB\n");
    out.push_str("- Image Sizing: Resize to Fit -> Long Edge: 1600 pixels (Don't Enlarge)\n");
    out.push_str("- Output Sharpening: OFF (important!)\n");
    out.push_str("- Watermarking: OFF\n\n");

    out.push_str("## Step 1: Select all globally unique photos in one paste\n");
    out.push_str("In LRC Library -> All Photographs -> Library Filter -> Text -> Filename -> Contains Any:\n\n");
    let filter_line: String = unique_items
        .iter()
        .map(|i| i.file_name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&filter_line);
    out.push_str("\n\n");

    if !non_unique_items.is_empty() {
        out.push_str("## Step 2: Non-unique filenames (locate by folder path and export)\n");
        for item in &non_unique_items {
            out.push_str(&format!(
                "- {}  (id: {}, buckets: {})\n",
                item.relative_path.display(),
                item.id,
                item.buckets.join(", ")
            ));
        }
        out.push('\n');
    }

    out.push_str("## Full Selected Manifest Summary\n");
    for item in &manifest.items {
        let profile = item
            .look_name
            .as_deref()
            .or(item.camera_profile.as_deref())
            .unwrap_or("-");
        let unique_badge = if item.file_name_occurrences_in_catalog == 1 {
            "unique"
        } else {
            "dup   "
        };
        out.push_str(&format!(
            "{} | {:<4} | {} | {:<18} | {} | buckets=[{}] | tags=[{}]\n",
            item.id,
            if item.is_raw { "RAW" } else { "STD" },
            unique_badge,
            profile,
            item.relative_path.display(),
            item.buckets.join(","),
            item.active_tags.join(","),
        ));
    }
    out
}

fn print_selection_summary(
    manifest: &ParityManifest,
    manifest_path: &Path,
    filter_path: &Path,
    refs_dir: &Path,
    plugin_dir: &Path,
) {
    let raw_count = manifest.items.iter().filter(|i| i.is_raw).count();
    let std_count = manifest.items.len() - raw_count;
    let unique_count = manifest
        .items
        .iter()
        .filter(|i| i.file_name_occurrences_in_catalog == 1)
        .count();
    let clean_count = manifest
        .items
        .iter()
        .filter(|i| i.unsupported_properties.is_empty())
        .count();

    println!(
        "Selected {} photos ({} RAW, {} non-RAW; {} unique filenames, {} zero-unsupported-fields)",
        manifest.items.len(),
        raw_count,
        std_count,
        unique_count,
        clean_count,
    );

    let mut tag_counts = BTreeMap::<String, usize>::new();
    for item in &manifest.items {
        for tag in &item.active_tags {
            *tag_counts.entry(tag.clone()).or_default() += 1;
        }
    }
    println!("\nAttribute coverage across selected set:");
    for (tag, count) in &tag_counts {
        println!("  {tag:<20} {count:>3}");
    }
    println!("\nWrote:");
    println!("  manifest:   {}", manifest_path.display());
    println!("  LRC filter: {}", filter_path.display());
    println!("  LRC plugin: {}", plugin_dir.display());
    println!("  refs dir:   {}", refs_dir.display());
}

fn write_lrc_plugin(plugin_dir: &Path, refs_dir: &Path, manifest: &ParityManifest) -> Result<()> {
    fs::create_dir_all(plugin_dir)
        .with_context(|| format!("failed to create {}", plugin_dir.display()))?;

    let info_lua = r#"return {
    LrSdkVersion = 13.0,
    LrSdkMinimumVersion = 6.0,
    LrToolkitIdentifier = "dev.rekesz.develop_parity_export",
    LrPluginName = "Rekesz Develop Parity Exporter",
    LrExportMenuItems = {
        {
            title = "Export Rekesz Parity Refs",
            file = "ExportParityRefs.lua",
        },
    },
}
"#;
    fs::write(plugin_dir.join("Info.lua"), info_lua)?;

    let mut items_lua = String::from("return {\n");
    for item in &manifest.items {
        let clean_path = strip_windows_verbatim(&item.source_path);
        items_lua.push_str(&format!(
            "    {{ id = {}, path = {} }},\n",
            lua_quote(&item.id),
            lua_quote(&clean_path),
        ));
    }
    items_lua.push_str("}\n");
    fs::write(plugin_dir.join("ManifestItems.lua"), items_lua)?;

    let refs_clean = strip_windows_verbatim(refs_dir);
    let export_lua = format!(
        r#"-- Strictly read-only on your Lightroom catalog: finds each benchmark photo
-- by path and exports an 8-bit lossless sRGB TIFF (1600px long edge, no
-- output sharpening) into the Rekesz parity working folder.

local LrApplication = import "LrApplication"
local LrDialogs = import "LrDialogs"
local LrExportSession = import "LrExportSession"
local LrFileUtils = import "LrFileUtils"
local LrPathUtils = import "LrPathUtils"
local LrProgressScope = import "LrProgressScope"
local LrTasks = import "LrTasks"

local OUT_DIR = {out_dir}
local TMP_DIR = LrPathUtils.child(OUT_DIR, "_tmp")
local ITEMS = dofile(LrPathUtils.child(_PLUGIN.path, "ManifestItems.lua"))

local function findPhoto(catalog, p)
    local photo = catalog:findPhotoByPath(p)
    if photo then return photo end
    -- Fallback: flip Windows drive letter case (H:\ vs h:\)
    if string.sub(p, 2, 2) == ":" then
        local first = string.sub(p, 1, 1)
        local alt = (first == string.upper(first) and string.lower(first) or string.upper(first)) .. string.sub(p, 2)
        photo = catalog:findPhotoByPath(alt)
        if photo then return photo end
    end
    return nil
end

LrTasks.startAsyncTask(function()
    local catalog = LrApplication.activeCatalog()
    LrFileUtils.createAllDirectories(OUT_DIR)
    LrFileUtils.createAllDirectories(TMP_DIR)

    local total = #ITEMS
    local progress = LrProgressScope {{
        title = "Exporting Rekesz Parity Refs (" .. tostring(total) .. " photos)",
    }}

    local exported = 0
    local missing = {{}}
    local failed = {{}}

    for idx, item in ipairs(ITEMS) do
        if progress:isCanceled() then
            break
        end
        progress:setPortionComplete(idx - 1, total)
        progress:setCaption(string.format("[%d/%d] %s", idx, total, item.id))

        local photo = findPhoto(catalog, item.path)
        if not photo then
            table.insert(missing, item.id .. " (" .. item.path .. ")")
        else
            local session = LrExportSession {{
                photosToExport = {{ photo }},
                exportSettings = {{
                    LR_format = "TIFF",
                    LR_tiff_bitDepth = 8,
                    LR_tiff_compressionMethod = "compressionMethod_ZIP",
                    LR_export_colorSpace = "sRGB",
                    LR_size_doConstrain = true,
                    LR_size_resizeType = "wh",
                    LR_size_maxWidth = 1600,
                    LR_size_maxHeight = 1600,
                    LR_size_doNotEnlarge = true,
                    LR_outputSharpeningOn = false,
                    LR_useWatermark = false,
                    LR_export_destinationType = "specificFolder",
                    LR_export_destinationPathPrefix = TMP_DIR,
                    LR_export_useSubfolder = false,
                    LR_collisionHandling = "overwrite",
                    LR_reimportExportedPhoto = false,
                }},
            }}

            local okOne = false
            local errMsg = "no rendition produced"
            for _, rendition in session:renditions() do
                local success, pathOrMessage = rendition:waitForRender()
                if success then
                    local dest = LrPathUtils.child(OUT_DIR, item.id .. ".tif")
                    if LrFileUtils.exists(dest) then
                        LrFileUtils.delete(dest)
                    end
                    local moved, moveErr = LrFileUtils.move(pathOrMessage, dest)
                    if moved then
                        okOne = true
                    else
                        errMsg = "move failed: " .. tostring(moveErr)
                    end
                else
                    errMsg = tostring(pathOrMessage)
                end
            end

            if okOne then
                exported = exported + 1
            else
                table.insert(failed, item.id .. ": " .. errMsg)
            end
        end
    end

    progress:done()

    local msg = string.format("Exported %d / %d parity refs to:\n%s", exported, total, OUT_DIR)
    if #missing > 0 then
        msg = msg .. "\n\nNot found in catalog (" .. tostring(#missing) .. "):\n" .. table.concat(missing, "\n")
    end
    if #failed > 0 then
        msg = msg .. "\n\nExport errors (" .. tostring(#failed) .. "):\n" .. table.concat(failed, "\n")
    end
    LrDialogs.message("Rekesz Develop Parity Export Complete", msg, "info")
end)
"#,
        out_dir = lua_quote(&refs_clean),
    );
    fs::write(plugin_dir.join("ExportParityRefs.lua"), export_lua)?;
    Ok(())
}

fn strip_windows_verbatim(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_owned()
}

fn lua_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str(r#"\""#),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}
