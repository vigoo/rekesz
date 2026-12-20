//! Self-contained local HTML match-verification report so every imported
//! story's cover and body photo matches can be visually audited at a glance.

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;

use super::{
    catalog_index::ScopedCandidates,
    exposure::ExposureStory,
    matcher::{MatchConfidence, PhotoMatchResult},
    reconstruct::ReconstructOutcome,
};

pub struct StoryReportInput<'a> {
    pub story: &'a ExposureStory,
    pub scope: &'a ScopedCandidates,
    pub cover_match: Option<&'a PhotoMatchResult>,
    pub body_matches: &'a [PhotoMatchResult],
    pub outcome: &'a ReconstructOutcome,
}

pub fn write_html_report(report_dir: &Path, input: &StoryReportInput<'_>) -> Result<PathBuf> {
    fs::create_dir_all(report_dir)?;
    // Use the validated Rekesz slug (never untrusted remote slug) for the output filename.
    let safe_name = super::exposure::slug_from_url(&input.outcome.story.slug);
    let path = report_dir.join(format!("{safe_name}.html"));

    let mut exact = 0usize;
    let mut high = 0usize;
    let mut medium = 0usize;
    let mut low = 0usize;
    let mut unmatched = 0usize;
    let all_matches = input
        .cover_match
        .into_iter()
        .chain(input.body_matches.iter());
    for m in all_matches {
        match m.confidence {
            MatchConfidence::Exact => exact += 1,
            MatchConfidence::High => high += 1,
            MatchConfidence::Medium => medium += 1,
            MatchConfidence::Low => low += 1,
            MatchConfidence::Unmatched => unmatched += 1,
        }
    }

    let exposure_link = if super::exposure::validate_http_url(&input.story.url).is_ok() {
        format!(
            "<a href=\"{}\" style=\"color:#8cc8ff\">{}</a>",
            esc(&input.story.url),
            esc(&input.story.url)
        )
    } else {
        esc(&input.story.url)
    };
    let mut html = String::with_capacity(64 * 1024);
    let _ = writeln!(
        html,
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Exposure Import Report: {}</title>
<style>
  body {{ font-family: system-ui, -apple-system, sans-serif; background: #161618; color: #e8e8ec; margin: 24px; }}
  h1, h2 {{ margin: 0 0 8px 0; }}
  .meta {{ color: #a0a0aa; margin-bottom: 18px; line-height: 1.5; }}
  .pills {{ display: flex; gap: 10px; flex-wrap: wrap; margin: 12px 0 20px; }}
  .pill {{ padding: 4px 10px; border-radius: 999px; font-size: 13px; font-weight: 600; }}
  .exact {{ background: #164e31; color: #7ef2ad; }}
  .high {{ background: #1e3a5f; color: #8cc8ff; }}
  .medium {{ background: #5a4212; color: #ffd479; }}
  .low {{ background: #6b2b1a; color: #ff9c7a; }}
  .unmatched {{ background: #6b1525; color: #ff8598; }}
  table {{ width: 100%; border-collapse: collapse; margin-top: 12px; }}
  th, td {{ border-bottom: 1px solid #2b2b30; padding: 8px 10px; text-align: left; vertical-align: middle; font-size: 13px; }}
  th {{ color: #a0a0aa; position: sticky; top: 0; background: #161618; }}
  img {{ max-width: 180px; max-height: 135px; border-radius: 4px; display: block; background: #000; }}
  .path {{ font-family: ui-monospace, monospace; font-size: 12px; word-break: break-all; }}
  .warn {{ background: #3b260c; border-left: 3px solid #f59e0b; padding: 8px 12px; margin: 8px 0; font-size: 13px; }}
  tr.row-medium, tr.row-low, tr.row-unmatched {{ background: rgba(255, 160, 50, 0.08); }}
</style>
</head>
<body>
<h1>{}</h1>
<div class="meta">
  <div>Exposure URL: {} | Subtitle: {} | Theme: {:?}</div>
  <div>Rekesz Draft: id={:?}, slug=<code>{}</code>, uuid=<code>{}</code> | Blocks: {}, Maps: {}/{} cached, Videos: {}</div>
  <div>Scoped candidates: {} files | Trip dates: {:?}</div>
  <div>Top album roots: {}</div>
</div>
<div class="pills">
  <span class="pill exact">Exact: {}</span>
  <span class="pill high">High: {}</span>
  <span class="pill medium">Medium: {}</span>
  <span class="pill low">Low: {}</span>
  <span class="pill unmatched">Unmatched: {}</span>
</div>"#,
        esc(&input.story.title),
        esc(&input.story.title),
        exposure_link,
        esc(&input.story.subtitle),
        input.outcome.story.theme,
        input.outcome.story.id,
        esc(&input.outcome.story.slug),
        esc(&input.outcome.story.uuid),
        input.outcome.story.blocks.len(),
        input.outcome.maps_cached,
        input.outcome.maps_total,
        input.outcome.videos_total,
        input.scope.candidate_indices.len(),
        input.scope.trip_date_range,
        esc(&input
            .scope
            .ranked_album_roots
            .iter()
            .take(5)
            .map(|(p, s)| format!("{} ({:.1})", p.display(), s))
            .collect::<Vec<_>>()
            .join(", ")),
        exact,
        high,
        medium,
        low,
        unmatched,
    );

    for w in input
        .outcome
        .warnings
        .iter()
        .chain(input.outcome.map_warnings.iter())
    {
        let _ = writeln!(html, "<div class=\"warn\">{}</div>", esc(w));
    }

    html.push_str(
        "<table><thead><tr><th>#</th><th>Role</th><th>Exposure</th><th>Catalog Match</th><th>Confidence</th><th>Visual / Runner-up</th><th>Matched Catalog Path &amp; Notes</th></tr></thead><tbody>\n",
    );

    if let Some(cov) = input.cover_match {
        append_row(&mut html, 0, "COVER", cov);
    }
    for (idx, m) in input.body_matches.iter().enumerate() {
        append_row(&mut html, idx + 1, "Photo", m);
    }

    html.push_str("</tbody></table></body></html>\n");
    fs::write(&path, html)?;
    Ok(path)
}

fn append_row(html: &mut String, index: usize, role: &str, m: &PhotoMatchResult) {
    let cls = m.confidence.as_str();
    let exp_img = m
        .exposure_thumb_path
        .as_ref()
        .map(|p| {
            format!(
                "<img src=\"{}\" loading=\"lazy\">",
                esc(&path_to_file_uri(p))
            )
        })
        .unwrap_or_else(|| "—".to_owned());
    let cat_img = m
        .matched_thumb_path
        .as_ref()
        .map(|p| {
            let tag = if m.matched_thumb_developed {
                ""
            } else {
                "<div style=\"color:#888;font-size:11px;margin-top:3px\">undeveloped preview</div>"
            };
            format!(
                "<img src=\"{}\" loading=\"lazy\">{tag}",
                esc(&path_to_file_uri(p))
            )
        })
        .unwrap_or_else(|| "—".to_owned());
    let matched_path = m
        .matched_rel_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "(unmatched)".to_owned());
    let runner_up = m
        .runner_up_rel_path
        .as_ref()
        .map(|p| {
            format!(
                "<div style=\"color:#888;margin-top:4px\">2nd ({:.3}): {}</div>",
                m.runner_up_score,
                esc(&p.display().to_string())
            )
        })
        .unwrap_or_default();

    let _ = writeln!(
        html,
        "<tr class=\"row-{cls}\"><td>{index}</td><td>{role}</td><td>{exp_img}</td><td>{cat_img}</td><td><span class=\"pill {cls}\">{cls}</span></td><td><b>{:.3}</b><br><span style=\"color:#888\">2nd: {:.3}</span></td><td><div class=\"path\">{}</div><div style=\"color:#aaa;margin-top:4px\">{}</div>{runner_up}</td></tr>",
        m.visual_score,
        m.runner_up_score,
        esc(&matched_path),
        esc(&m.reason),
    );
}

fn path_to_file_uri(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file://");
    for &b in raw.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(b as char);
            }
            _ => {
                let _ = write!(encoded, "%{b:02X}");
            }
        }
    }
    encoded
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
