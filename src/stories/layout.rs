//! Exposure-style justified photo grid partitioning with per-photo `full_row`
//! 1-up barriers and zero-crop aspect preservation.

/// Parameters controlling justified row partitioning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JustifiedOptions {
    /// Desktop container width in CSS pixels (matches Exposure's ~1054px grid).
    pub container_width: f32,
    /// Ideal row height in CSS pixels.
    pub target_row_height: f32,
    /// Horizontal/vertical gutter between photos in CSS pixels.
    pub gutter: f32,
    /// Maximum photos allowed in one auto-partitioned row.
    pub max_items_per_row: usize,
}

impl Default for JustifiedOptions {
    fn default() -> Self {
        Self {
            container_width: 1440.0,
            target_row_height: 460.0,
            gutter: 6.0,
            max_items_per_row: 4,
        }
    }
}

/// Input photo geometry for one item in a `PhotoGroup`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutPhotoInput {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    /// Forces this photo onto its own full-width 1-up row, reflowing neighbors.
    pub full_row: bool,
}

impl LayoutPhotoInput {
    /// True natural aspect ratio (`width / height`) for CSS `--ar` so rows stay
    /// flush with zero cropping even on extreme panoramas.
    pub fn aspect_ratio(&self) -> f32 {
        if self.width == 0 || self.height == 0 {
            1.5
        } else {
            self.width as f32 / self.height as f32
        }
    }

    /// Bounded aspect ratio for DP row-height scoring.
    fn scoring_aspect_ratio(&self) -> f32 {
        self.aspect_ratio().clamp(0.25, 6.0)
    }
}

/// One placed photo inside a [`JustifiedRow`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JustifiedRowItem {
    pub index: usize,
    pub aspect_ratio: f32,
    pub width: u32,
    pub height: u32,
}

/// One flush horizontal row inside a justified `PhotoGroup`.
#[derive(Clone, Debug, PartialEq)]
pub struct JustifiedRow {
    pub items: Vec<JustifiedRowItem>,
    pub is_full_row: bool,
    pub row_height: f32,
}

/// Partitions a sequence of photos into justified rows with zero cropping.
///
/// Any photo with `full_row == true` acts as a hard 1-up barrier: contiguous
/// runs of normal photos before and after it are partitioned independently by
/// dynamic programming so toggling `full_row` reflows neighboring rows cleanly.
pub fn partition_photo_group(
    items: &[LayoutPhotoInput],
    opts: &JustifiedOptions,
) -> Vec<JustifiedRow> {
    if items.is_empty() {
        return Vec::new();
    }
    let container = if opts.container_width.is_finite() {
        opts.container_width.clamp(200.0, 20_000.0)
    } else {
        JustifiedOptions::default().container_width
    };
    let target_h = if opts.target_row_height.is_finite() {
        opts.target_row_height.clamp(80.0, 10_000.0)
    } else {
        JustifiedOptions::default().target_row_height
    };
    let gutter = if opts.gutter.is_finite() {
        opts.gutter.clamp(0.0, 200.0)
    } else {
        JustifiedOptions::default().gutter
    };
    let max_per_row = opts.max_items_per_row.max(1);

    let mut rows = Vec::new();
    let mut run_start = 0usize;

    for (pos, item) in items.iter().enumerate() {
        if item.full_row {
            if run_start < pos {
                partition_subrun(
                    &items[run_start..pos],
                    container,
                    target_h,
                    gutter,
                    max_per_row,
                    &mut rows,
                );
            }
            let ar = item.aspect_ratio();
            rows.push(JustifiedRow {
                items: vec![JustifiedRowItem {
                    index: item.index,
                    aspect_ratio: ar,
                    width: item.width,
                    height: item.height,
                }],
                is_full_row: true,
                row_height: container / ar,
            });
            run_start = pos + 1;
        }
    }

    if run_start < items.len() {
        partition_subrun(
            &items[run_start..],
            container,
            target_h,
            gutter,
            max_per_row,
            &mut rows,
        );
    }

    rows
}

fn row_height_for(run: &[LayoutPhotoInput], container: f32, gutter: f32) -> f32 {
    let ar_sum: f32 = run.iter().map(LayoutPhotoInput::scoring_aspect_ratio).sum();
    let usable_w = (container - gutter * (run.len().saturating_sub(1) as f32)).max(1.0);
    usable_w / ar_sum.max(0.1)
}

fn row_cost(
    run: &[LayoutPhotoInput],
    subrun_len: usize,
    container: f32,
    target_h: f32,
    gutter: f32,
) -> f32 {
    let h = row_height_for(run, container, gutter);
    // Log-ratio cost penalizes stretching (2x too tall) symmetrically with squishing (2x too short).
    let log_err = (h / target_h).ln();
    let mut cost = log_err * log_err;

    // Strongly discourage unplanned 1-up orphan rows inside multi-photo runs
    // unless the photo is a genuine wide panorama (`ar >= 2.1`).
    if run.len() == 1 && subrun_len >= 2 {
        let ar = run[0].scoring_aspect_ratio();
        if ar < 0.95 {
            cost += 0.95;
        } else if ar < 2.1 {
            cost += 0.50;
        }
    }

    // Slightly prefer pairing similar orientations over mixing a tall portrait
    // with a wide landscape when reordering/partitioning has a cleaner choice.
    if run.len() >= 2 {
        let mut min_ar = f32::INFINITY;
        let mut max_ar = 0.0f32;
        for item in run {
            let ar = item.scoring_aspect_ratio();
            min_ar = min_ar.min(ar);
            max_ar = max_ar.max(ar);
        }
        let spread = (max_ar / min_ar.max(0.1)).ln();
        if spread > 0.65 {
            cost += (spread - 0.65) * 0.14;
        }
    }
    cost
}

fn subrun_dp_cost(
    run: &[LayoutPhotoInput],
    container: f32,
    target_h: f32,
    gutter: f32,
    max_per_row: usize,
) -> (f32, Vec<usize>) {
    let n = run.len();
    let mut dp = vec![f32::INFINITY; n + 1];
    let mut prev = vec![0usize; n + 1];
    dp[0] = 0.0;

    for end in 1..=n {
        let earliest = end.saturating_sub(max_per_row);
        for start in earliest..end {
            let slice = &run[start..end];
            let candidate = dp[start] + row_cost(slice, n, container, target_h, gutter);
            if candidate < dp[end] {
                dp[end] = candidate;
                prev[end] = start;
            }
        }
    }
    (dp[n], prev)
}

fn partition_subrun(
    run: &[LayoutPhotoInput],
    container: f32,
    target_h: f32,
    gutter: f32,
    max_per_row: usize,
    out: &mut Vec<JustifiedRow>,
) {
    let n = run.len();
    if n == 0 {
        return;
    }
    if n == 1 {
        let item = run[0];
        let ar = item.aspect_ratio();
        out.push(JustifiedRow {
            items: vec![JustifiedRowItem {
                index: item.index,
                aspect_ratio: ar,
                width: item.width,
                height: item.height,
            }],
            is_full_row: false,
            row_height: container / ar,
        });
        return;
    }

    let (_cost, prev) = subrun_dp_cost(run, container, target_h, gutter, max_per_row);

    let mut ranges = Vec::new();
    let mut cursor = n;
    while cursor > 0 {
        let start = prev[cursor];
        ranges.push((start, cursor));
        cursor = start;
    }
    ranges.reverse();

    for (start, end) in ranges {
        let slice = &run[start..end];
        let row_height = row_height_for(slice, container, gutter);
        let row_items = slice
            .iter()
            .map(|item| JustifiedRowItem {
                index: item.index,
                aspect_ratio: item.aspect_ratio(),
                width: item.width,
                height: item.height,
            })
            .collect();
        out.push(JustifiedRow {
            items: row_items,
            is_full_row: false,
            row_height,
        });
    }
}

/// Computes a reordered permutation of `items` (returning the original `index`
/// values in their new order) that minimizes justified-row height/orientation
/// mismatch while keeping `full_row` barrier photos anchored in place and only
/// swapping photos within a local chronological window (`±4` positions).
pub fn balance_photo_group_order(
    items: &[LayoutPhotoInput],
    opts: &JustifiedOptions,
) -> Vec<usize> {
    if items.len() <= 2 {
        return items.iter().map(|i| i.index).collect();
    }
    let container = if opts.container_width.is_finite() {
        opts.container_width.clamp(200.0, 20_000.0)
    } else {
        JustifiedOptions::default().container_width
    };
    let target_h = if opts.target_row_height.is_finite() {
        opts.target_row_height.clamp(80.0, 10_000.0)
    } else {
        JustifiedOptions::default().target_row_height
    };
    let gutter = if opts.gutter.is_finite() {
        opts.gutter.clamp(0.0, 200.0)
    } else {
        JustifiedOptions::default().gutter
    };
    let max_per_row = opts.max_items_per_row.max(1);

    let mut out = Vec::with_capacity(items.len());
    let mut run_start = 0usize;
    let optimize_run = |slice: &[LayoutPhotoInput], dest: &mut Vec<usize>| {
        if slice.len() <= 2 {
            dest.extend(slice.iter().map(|i| i.index));
            return;
        }
        let mut work: Vec<LayoutPhotoInput> = slice.to_vec();
        let (mut best_cost, _) = subrun_dp_cost(&work, container, target_h, gutter, max_per_row);
        const MAX_WINDOW: usize = 4;
        // Greedy local improvement over bounded-distance swaps (deterministic).
        for _pass in 0..work.len().min(12) {
            let mut best_swap: Option<(usize, usize, f32)> = None;
            for i in 0..work.len() {
                let hi = (i + MAX_WINDOW + 1).min(work.len());
                for j in (i + 1)..hi {
                    if (work[i].scoring_aspect_ratio() - work[j].scoring_aspect_ratio()).abs()
                        < 0.05
                    {
                        continue;
                    }
                    work.swap(i, j);
                    let (c, _) = subrun_dp_cost(&work, container, target_h, gutter, max_per_row);
                    work.swap(i, j);
                    if c + 0.01 < best_cost && best_swap.is_none_or(|(_, _, bc)| c < bc) {
                        best_swap = Some((i, j, c));
                    }
                }
            }
            if let Some((i, j, c)) = best_swap {
                work.swap(i, j);
                best_cost = c;
            } else {
                break;
            }
        }
        dest.extend(work.iter().map(|i| i.index));
    };

    for (pos, item) in items.iter().enumerate() {
        if item.full_row {
            if run_start < pos {
                optimize_run(&items[run_start..pos], &mut out);
            }
            out.push(item.index);
            run_start = pos + 1;
        }
    }
    if run_start < items.len() {
        optimize_run(&items[run_start..], &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    fn photo(index: usize, width: u32, height: u32, full_row: bool) -> LayoutPhotoInput {
        LayoutPhotoInput {
            index,
            width,
            height,
            full_row,
        }
    }

    #[test]
    fn empty_and_single_photo_partition_cleanly() {
        let opts = JustifiedOptions::default();
        assert!(partition_photo_group(&[], &opts).is_empty());

        let single = partition_photo_group(&[photo(0, 1500, 1000, false)], &opts);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].items.len(), 1);
        assert!(!single[0].is_full_row);
    }

    #[test]
    fn portraits_group_into_three_up_and_landscapes_into_two_up() {
        let opts = JustifiedOptions::default();
        // Three 2:3 portraits: combined AR = 2.0, row height ~522px vs 1-up 1581px -> single 3-up row.
        let portraits = vec![
            photo(0, 1000, 1500, false),
            photo(1, 1000, 1500, false),
            photo(2, 1000, 1500, false),
        ];
        let rows = partition_photo_group(&portraits, &opts);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].items.len(), 3);

        // Four 3:2 landscapes: two 2-up rows (each height ~350px).
        let landscapes = vec![
            photo(0, 1500, 1000, false),
            photo(1, 1500, 1000, false),
            photo(2, 1500, 1000, false),
            photo(3, 1500, 1000, false),
        ];
        let rows = partition_photo_group(&landscapes, &opts);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].items.len(), 2);
        assert_eq!(rows[1].items.len(), 2);
    }

    #[test]
    fn full_row_barrier_forces_one_up_and_reflows_neighbors() {
        let opts = JustifiedOptions::default();
        // 5 landscapes with index 2 marked full_row -> [0,1], [2 full], [3,4].
        let items = vec![
            photo(0, 1500, 1000, false),
            photo(1, 1500, 1000, false),
            photo(2, 1500, 1000, true),
            photo(3, 1500, 1000, false),
            photo(4, 1500, 1000, false),
        ];
        let rows = partition_photo_group(&items, &opts);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].items.len(), 2);
        assert!(!rows[0].is_full_row);
        assert_eq!(rows[1].items.len(), 1);
        assert_eq!(rows[1].items[0].index, 2);
        assert!(rows[1].is_full_row);
        assert_eq!(rows[2].items.len(), 2);
        assert!(!rows[2].is_full_row);

        // Portrait marked full_row also gets its own 1-up row (matching /atsihrh).
        let portrait_hero = vec![
            photo(0, 1000, 1500, false),
            photo(1, 1000, 1333, true),
            photo(2, 1000, 1500, false),
        ];
        let rows = partition_photo_group(&portrait_hero, &opts);
        assert_eq!(rows.len(), 3);
        assert!(rows[1].is_full_row);
        assert_eq!(rows[1].items[0].index, 1);
    }

    #[test]
    fn preserves_every_item_index_in_exact_order() {
        let opts = JustifiedOptions::default();
        let items: Vec<_> = (0..11)
            .map(|i| {
                let landscape = i % 3 != 0;
                photo(
                    i,
                    if landscape { 1500 } else { 1000 },
                    if landscape { 1000 } else { 1500 },
                    i == 4,
                )
            })
            .collect();
        let rows = partition_photo_group(&items, &opts);
        let flattened: Vec<usize> = rows
            .iter()
            .flat_map(|r| r.items.iter().map(|it| it.index))
            .collect();
        assert_eq!(flattened, (0..11).collect::<Vec<_>>());
    }

    #[test]
    fn avoids_unplanned_orphan_rows_and_packs_four_portraits() {
        let opts = JustifiedOptions::default();
        // 5 landscapes should partition into [2, 3] or [3, 2], never leaving a 1-up orphan.
        let five_landscapes: Vec<_> = (0..5).map(|i| photo(i, 1500, 1000, false)).collect();
        let rows = partition_photo_group(&five_landscapes, &opts);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.items.len() >= 2));

        // 4 portraits pack cleanly into a single 4-up row (Exposure style).
        let four_portraits: Vec<_> = (0..4).map(|i| photo(i, 1000, 1500, false)).collect();
        let rows = partition_photo_group(&four_portraits, &opts);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].items.len(), 4);
    }

    #[test]
    fn balance_photo_group_order_pairs_orientations_and_keeps_full_row_anchors() {
        let opts = JustifiedOptions::default();
        // Alternating [L, P, L, P] with full_row anchor at index 4.
        let items = vec![
            photo(0, 1500, 1000, false),
            photo(1, 1000, 1500, false),
            photo(2, 1500, 1000, false),
            photo(3, 1000, 1500, false),
            photo(4, 1500, 1000, true),
            photo(5, 1000, 1500, false),
            photo(6, 1500, 1000, false),
            photo(7, 1000, 1500, false),
        ];
        let reordered = balance_photo_group_order(&items, &opts);
        assert_eq!(reordered.len(), items.len());
        // Full-row anchor stays pinned at position 4.
        assert_eq!(reordered[4], 4);
        // Every index appears exactly once.
        let mut sorted = reordered.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (0..8).collect::<Vec<_>>());
        // Reordered cost must be <= original cost on the first subrun.
        let reordered_first: Vec<_> = reordered[..4].iter().map(|&idx| items[idx]).collect();
        let (orig_cost, _) = subrun_dp_cost(
            &items[..4],
            opts.container_width,
            opts.target_row_height,
            opts.gutter,
            opts.max_items_per_row,
        );
        let (new_cost, _) = subrun_dp_cost(
            &reordered_first,
            opts.container_width,
            opts.target_row_height,
            opts.gutter,
            opts.max_items_per_row,
        );
        assert!(new_cost <= orig_cost);
    }
}
