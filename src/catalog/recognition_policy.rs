use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecognitionPolicy {
    pub absolute_threshold: f32,
    pub nearest_exemplar_threshold: f32,
    pub second_best_margin: f32,
}

pub(crate) const MAX_SUB_CENTROIDS_PER_PERSON: usize = 4;

impl Default for RecognitionPolicy {
    fn default() -> Self {
        Self {
            absolute_threshold: 0.46,
            nearest_exemplar_threshold: 0.42,
            second_best_margin: 0.08,
        }
    }
}

pub(crate) fn accepted_margin(
    policy: RecognitionPolicy,
    centroid_score: f32,
    nearest_exemplar_score: f32,
    second_centroid_score: Option<f32>,
) -> Option<f32> {
    if !centroid_score.is_finite()
        || centroid_score < policy.absolute_threshold
        || !nearest_exemplar_score.is_finite()
        || nearest_exemplar_score < policy.nearest_exemplar_threshold
    {
        return None;
    }
    let margin = second_centroid_score.map_or(2.0, |second| centroid_score - second);
    (margin.is_finite() && margin >= policy.second_best_margin).then_some(margin)
}

pub(crate) fn normalize(values: &mut [f32]) -> Result<()> {
    let norm = values.iter().map(|value| value * value).sum::<f32>().sqrt();
    if !norm.is_finite() || norm <= f32::EPSILON {
        bail!("embedding has zero or non-finite norm");
    }
    values.iter_mut().for_each(|value| *value /= norm);
    Ok(())
}

pub(crate) fn robust_centroid(exemplars: &[Vec<f32>]) -> Result<Vec<f32>> {
    let dimensions = exemplars
        .first()
        .map(Vec::len)
        .context("cannot build a prototype without exemplars")?;
    let mut initial = vec![0.0_f32; dimensions];
    for exemplar in exemplars {
        if exemplar.len() != dimensions {
            bail!("confirmed embeddings have incompatible dimensions");
        }
        for (sum, value) in initial.iter_mut().zip(exemplar) {
            *sum += value;
        }
    }
    normalize(&mut initial).context("confirmed embeddings have no stable centroid")?;
    if exemplars.len() < 4 {
        return Ok(initial);
    }
    let mut ranked = exemplars
        .iter()
        .map(|value| (dot(value, &initial), value))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| right.0.total_cmp(&left.0));
    let retained = ranked.len() - ranked.len() / 4;
    let mut robust = vec![0.0_f32; dimensions];
    for (_, exemplar) in ranked.into_iter().take(retained) {
        for (sum, value) in robust.iter_mut().zip(exemplar) {
            *sum += value;
        }
    }
    normalize(&mut robust).context("confirmed embeddings have no robust centroid")?;
    Ok(robust)
}

pub(crate) fn dot(left: &[f32], right: &[f32]) -> f32 {
    left.iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum()
}

/// Computes up to `max_modes` unit-normalized sub-centroids capturing distinct
/// appearance modes (e.g., aging, glasses, profile vs frontal) without
/// splitting a single tight cluster. Falls back to `robust_centroid` when
/// fewer than 6 exemplars exist.
pub(crate) fn multi_modal_centroids(
    exemplars: &[Vec<f32>],
    max_modes: usize,
) -> Result<Vec<Vec<f32>>> {
    let primary = robust_centroid(exemplars)?;
    let max_modes = max_modes.clamp(1, MAX_SUB_CENTROIDS_PER_PERSON);
    if exemplars.len() < 6 || max_modes == 1 {
        return Ok(vec![primary]);
    }
    let dimensions = primary.len();
    // Farthest-point seeding: only open an additional mode when an exemplar is
    // genuinely far (cosine similarity < 0.65) from all existing modes and at
    // least 2 exemplars are closer to it than to existing modes.
    const SPLIT_SIMILARITY_THRESHOLD: f32 = 0.65;
    let mut centers = vec![primary.clone()];
    while centers.len() < max_modes {
        let mut worst_idx = None;
        let mut worst_sim = f32::INFINITY;
        for (idx, exemplar) in exemplars.iter().enumerate() {
            let best_sim = centers
                .iter()
                .map(|center| dot(exemplar, center))
                .max_by(f32::total_cmp)
                .unwrap_or(f32::NEG_INFINITY);
            if best_sim < worst_sim {
                worst_sim = best_sim;
                worst_idx = Some(idx);
            }
        }
        let Some(seed_idx) = worst_idx else {
            break;
        };
        if worst_sim >= SPLIT_SIMILARITY_THRESHOLD {
            break;
        }
        let seed = &exemplars[seed_idx];
        let support = exemplars
            .iter()
            .filter(|exemplar| {
                let to_seed = dot(exemplar, seed);
                let to_existing = centers
                    .iter()
                    .map(|center| dot(exemplar, center))
                    .max_by(f32::total_cmp)
                    .unwrap_or(f32::NEG_INFINITY);
                to_seed > to_existing
            })
            .count();
        if support < 2 {
            break;
        }
        centers.push(seed.clone());
    }
    if centers.len() == 1 {
        return Ok(centers);
    }

    // Four deterministic Lloyd iterations to refine sub-centroids.
    let mut assignments = vec![0_usize; exemplars.len()];
    for _ in 0..4 {
        for (idx, exemplar) in exemplars.iter().enumerate() {
            let mut best_c = 0;
            let mut best_sim = f32::NEG_INFINITY;
            for (c_idx, center) in centers.iter().enumerate() {
                let sim = dot(exemplar, center);
                if sim > best_sim {
                    best_sim = sim;
                    best_c = c_idx;
                }
            }
            assignments[idx] = best_c;
        }
        let mut sums = vec![vec![0.0_f32; dimensions]; centers.len()];
        let mut counts = vec![0_usize; centers.len()];
        for (idx, exemplar) in exemplars.iter().enumerate() {
            let c = assignments[idx];
            counts[c] += 1;
            for (s, v) in sums[c].iter_mut().zip(exemplar) {
                *s += v;
            }
        }
        let mut next_centers = Vec::with_capacity(centers.len());
        for (mut sum, count) in sums.into_iter().zip(counts) {
            if count >= 2 && normalize(&mut sum).is_ok() {
                next_centers.push(sum);
            }
        }
        if next_centers.is_empty() {
            return Ok(vec![primary]);
        }
        centers = next_centers;
        if centers.len() == 1 {
            break;
        }
    }
    // Order the largest / primary-closest cluster first for determinism.
    centers.sort_by(|a, b| dot(b, &primary).total_cmp(&dot(a, &primary)));
    Ok(centers)
}

/// Selects up to `limit` diverse exemplars via deterministic farthest-point
/// sampling anchored at the mean-nearest exemplar, ensuring retained exemplars
/// span ages, poses, and lighting rather than just the earliest photos.
pub(crate) fn select_diverse_exemplars(exemplars: Vec<Vec<f32>>, limit: usize) -> Vec<Vec<f32>> {
    if exemplars.len() <= limit || limit == 0 {
        return exemplars.into_iter().take(limit).collect();
    }
    let dimensions = exemplars[0].len();
    let mut mean = vec![0.0_f32; dimensions];
    for exemplar in &exemplars {
        for (m, v) in mean.iter_mut().zip(exemplar) {
            *m += v;
        }
    }
    let _ = normalize(&mut mean);
    let anchor = exemplars
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| dot(a, &mean).total_cmp(&dot(b, &mean)))
        .map(|(idx, _)| idx)
        .unwrap_or(0);

    let mut chosen_indices = Vec::with_capacity(limit);
    chosen_indices.push(anchor);
    let mut chosen_flags = vec![false; exemplars.len()];
    chosen_flags[anchor] = true;
    let mut max_sim_to_chosen: Vec<f32> = exemplars
        .iter()
        .map(|e| dot(e, &exemplars[anchor]))
        .collect();

    while chosen_indices.len() < limit {
        let mut next_idx = None;
        let mut lowest_sim = f32::INFINITY;
        for (idx, &sim) in max_sim_to_chosen.iter().enumerate() {
            if !chosen_flags[idx] && sim < lowest_sim {
                lowest_sim = sim;
                next_idx = Some(idx);
            }
        }
        let Some(pick) = next_idx else {
            break;
        };
        chosen_flags[pick] = true;
        chosen_indices.push(pick);
        let picked = &exemplars[pick];
        for (idx, exemplar) in exemplars.iter().enumerate() {
            if !chosen_flags[idx] {
                let sim = dot(exemplar, picked);
                if sim > max_sim_to_chosen[idx] {
                    max_sim_to_chosen[idx] = sim;
                }
            }
        }
    }
    chosen_indices
        .into_iter()
        .map(|idx| exemplars[idx].clone())
        .collect()
}

#[cfg(test)]
#[path = "recognition_policy_tests.rs"]
mod tests;
