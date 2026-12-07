use std::{
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};

use crate::Scorecard;

pub fn write_html_report(workdir: &Path, scorecard: &Scorecard) -> Result<()> {
    let json = serde_json::to_string(scorecard)?
        .replace("</", "<\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let html = REPORT_TEMPLATE
        .replace("__REPORT_EPOCH__", &epoch.to_string())
        .replace("__SCORECARD_JSON__", &json);
    let report_path = workdir.join("report.html");
    fs::write(&report_path, html)
        .with_context(|| format!("failed to write {}", report_path.display()))?;
    Ok(())
}

const REPORT_TEMPLATE: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Rekesz vs Lightroom Classic — 3-Way Develop Parity Report</title>
<style>
  :root {
    --bg: #111317;
    --panel: #191d24;
    --panel2: #212630;
    --border: #2c3340;
    --text: #e6ebf2;
    --muted: #8f9bb0;
    --accent: #5aa9ff;
    --good: #3fd18b;
    --warn: #f5b942;
    --bad: #ff5d5d;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0;
    background: var(--bg);
    color: var(--text);
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    font-size: 13px;
    line-height: 1.45;
  }
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 20px;
    background: var(--panel);
    border-bottom: 1px solid var(--border);
  }
  header h1 { margin: 0; font-size: 16px; font-weight: 600; }
  .meta { color: var(--muted); font-size: 12px; }
  .kpis {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(175px, 1fr));
    gap: 10px;
    padding: 14px 20px;
  }
  .kpi {
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 10px 12px;
  }
  .kpi .label { color: var(--muted); font-size: 11px; text-transform: uppercase; letter-spacing: .04em; }
  .kpi .val { font-size: 20px; font-weight: 700; margin-top: 2px; font-variant-numeric: tabular-nums; }
  .kpi .sub { font-size: 11px; color: var(--muted); margin-top: 2px; }
  .layout {
    display: grid;
    grid-template-columns: 440px 1fr;
    gap: 14px;
    padding: 0 20px 20px;
    align-items: start;
  }
  @media (max-width: 1180px) {
    .layout { grid-template-columns: 1fr; }
  }
  .card {
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 8px;
    overflow: hidden;
  }
  .controls {
    padding: 10px 12px;
    border-bottom: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .row { display: flex; gap: 6px; align-items: center; flex-wrap: wrap; }
  input, select, button {
    background: var(--panel2);
    color: var(--text);
    border: 1px solid var(--border);
    border-radius: 6px;
    padding: 5px 9px;
    font-size: 12px;
  }
  button { cursor: pointer; }
  button:hover { border-color: var(--accent); }
  button.active { background: var(--accent); color: #0a1019; border-color: var(--accent); font-weight: 600; }
  .chips { display: flex; flex-wrap: wrap; gap: 5px; max-height: 92px; overflow-y: auto; }
  .chip {
    padding: 2px 7px;
    border-radius: 12px;
    font-size: 11px;
    background: var(--panel2);
    border: 1px solid var(--border);
    color: var(--muted);
    cursor: pointer;
  }
  .chip.active { background: #1e3554; border-color: var(--accent); color: var(--text); }
  .list {
    max-height: 70vh;
    overflow-y: auto;
  }
  table { width: 100%; border-collapse: collapse; font-variant-numeric: tabular-nums; }
  th, td { padding: 7px 9px; text-align: left; border-bottom: 1px solid var(--border); }
  th { font-size: 11px; color: var(--muted); text-transform: uppercase; background: var(--panel2); position: sticky; top: 0; }
  tr.item-row { cursor: pointer; }
  tr.item-row:hover { background: #222836; }
  tr.item-row.selected { background: #1c2e48; }
  .pill {
    display: inline-block;
    padding: 1px 6px;
    border-radius: 4px;
    font-size: 10px;
    font-weight: 600;
    background: var(--panel2);
    color: var(--muted);
  }
  .pill.raw { background: #2c2440; color: #c7a9ff; }
  .pill.std { background: #1f3330; color: #7de3c3; }
  .pill.warn { background: #3f2d14; color: #f5b942; }
  .good { color: var(--good); }
  .warn { color: var(--warn); }
  .bad { color: var(--bad); }
  .viewer-bar {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    padding: 10px 14px;
    border-bottom: 1px solid var(--border);
  }
  .stage-wrap {
    background: #0a0c0f;
    min-height: 460px;
    max-height: 72vh;
    overflow: auto;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 12px;
    position: relative;
  }
  .wipe-box {
    position: relative;
    display: inline-block;
    user-select: none;
    cursor: ew-resize;
    line-height: 0;
  }
  .wipe-box img {
    display: block;
    max-width: 100%;
    max-height: 68vh;
    height: auto;
  }
  .stage-wrap.zoom100 .wipe-box img,
  .stage-wrap.zoom100 .single-img,
  .stage-wrap.zoom100 .sbs img,
  .stage-wrap.zoom100 .three-up img {
    max-width: none;
    max-height: none;
  }
  .wipe-top {
    position: absolute;
    inset: 0;
    overflow: hidden;
  }
  .wipe-line {
    position: absolute;
    top: 0;
    bottom: 0;
    width: 2px;
    background: #ffffff;
    box-shadow: 0 0 8px rgba(0,0,0,0.9);
    pointer-events: none;
  }
  .badge-corner {
    position: absolute;
    top: 10px;
    padding: 3px 8px;
    border-radius: 5px;
    font-size: 11px;
    font-weight: 700;
    letter-spacing: .04em;
    background: rgba(10, 14, 20, 0.84);
    border: 1px solid rgba(255,255,255,0.2);
    pointer-events: none;
  }
  .badge-left { left: 10px; color: #7ec8ff; }
  .badge-mid { left: 10px; color: #ffb36b; }
  .badge-right { right: 10px; color: #6ef2b4; }
  .badge-right-left { left: 10px; color: #6ef2b4; }
  .single-wrap { position: relative; display: inline-block; line-height: 0; }
  .single-img { display: block; max-width: 100%; max-height: 68vh; height: auto; }
  .sbs { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; width: 100%; }
  .three-up { display: grid; grid-template-columns: 1fr 1fr 1fr; gap: 8px; width: 100%; align-items: start; }
  @media (max-width: 900px) { .three-up { grid-template-columns: 1fr; } }
  .sbs figure, .three-up figure { margin: 0; position: relative; background: #0e1116; border: 1px solid var(--border); border-radius: 6px; overflow: hidden; }
  .sbs img, .three-up img { width: 100%; height: auto; display: block; }
  .fig-cap {
    padding: 6px 8px;
    font-size: 11px;
    color: var(--muted);
    display: flex;
    justify-content: space-between;
    background: var(--panel);
    border-top: 1px solid var(--border);
  }
  .details-grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 12px;
    padding: 14px;
    border-top: 1px solid var(--border);
  }
  @media (max-width: 900px) { .details-grid { grid-template-columns: 1fr; } }
  pre {
    margin: 0;
    padding: 10px;
    background: #0d1015;
    border: 1px solid var(--border);
    border-radius: 6px;
    overflow: auto;
    max-height: 280px;
    font-size: 11px;
    color: #c8d4e6;
  }
  .section-wrap { padding: 0 20px 24px; }
  .kbd {
    display: inline-block;
    padding: 1px 5px;
    border-radius: 4px;
    border: 1px solid var(--border);
    background: var(--panel2);
    font-size: 11px;
    color: var(--muted);
  }
  .gallery-grid {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding: 14px;
  }
  .gallery-card {
    background: #12151c;
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 10px;
  }
  .gallery-head {
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    margin-bottom: 8px;
  }
</style>
</head>
<body>
<header>
  <div>
    <h1>Rekesz vs Lightroom Classic — 3-Way Develop Parity Report</h1>
    <div class="meta" id="headerMeta"></div>
  </div>
  <div class="meta">
    Keys: <span class="kbd">↑</span>/<span class="kbd">↓</span> navigate ·
    <span class="kbd">Space</span> blink LRC/Final ·
    <span class="kbd">B</span> peek Before ·
    <span class="kbd">1</span> 3-Way · <span class="kbd">2</span> Wipe LRC/Final ·
    <span class="kbd">3</span> Wipe Before/Final · <span class="kbd">4</span> Blink ·
    <span class="kbd">5</span> Heatmap · <span class="kbd">Z</span> Zoom
  </div>
</header>

<section class="kpis" id="kpis"></section>

<section class="layout">
  <div class="card">
    <div class="controls">
      <div class="row">
        <input id="search" type="search" placeholder="Filter by filename / path / bucket..." style="flex:1">
        <select id="sortBy">
          <option value="id">Sort: Manifest order</option>
          <option value="improvement">Sort: Biggest improvement ↓</option>
          <option value="delta_e_mean">Sort: Final ΔE2000 mean ↓</option>
          <option value="delta_e_p95">Sort: Final ΔE2000 p95 ↓</option>
          <option value="edge_corr">Sort: Edge corr ↑</option>
        </select>
      </div>
      <div class="chips" id="tagChips"></div>
    </div>
    <div class="list">
      <table>
        <thead>
          <tr>
            <th>Photo</th>
            <th>Before</th>
            <th>Final</th>
            <th>Δ</th>
            <th>Edge</th>
          </tr>
        </thead>
        <tbody id="itemTable"></tbody>
      </table>
    </div>
  </div>

  <div class="card" id="inspector">
    <div class="viewer-bar">
      <div>
        <strong id="curTitle">Select a photo</strong>
        <div class="meta" id="curSub"></div>
      </div>
      <div class="row">
        <button data-mode="three" class="mode-btn active">1 3-Way</button>
        <button data-mode="wipe" class="mode-btn">2 Wipe LRC/Final</button>
        <button data-mode="wipe_bf" class="mode-btn">3 Wipe Before/Final</button>
        <button data-mode="blink" class="mode-btn">4 Blink</button>
        <button data-mode="heat" class="mode-btn">5 ΔE Heatmap</button>
        <button id="zoomBtn">Fit / 100%</button>
      </div>
    </div>
    <div class="stage-wrap" id="stage"></div>
    <div class="details-grid">
      <div>
        <h3 style="margin:0 0 8px;font-size:13px;">Metrics Breakdown (Before → Final)</h3>
        <table>
          <tbody id="metricsBody"></tbody>
        </table>
      </div>
      <div>
        <h3 style="margin:0 0 8px;font-size:13px;">DevelopRecipe &amp; LRC Metadata</h3>
        <pre id="recipePre"></pre>
      </div>
    </div>
  </div>
</section>

<section class="section-wrap">
  <div class="card">
    <div style="padding:10px 14px;border-bottom:1px solid var(--border);font-weight:600;display:flex;justify-content:space-between;align-items:center;">
      <span>Per-Attribute Aggregate Scorecard (Before → Final)</span>
    </div>
    <div style="overflow-x:auto;">
      <table>
        <thead>
          <tr>
            <th>Tag</th>
            <th>Count</th>
            <th>Mean ΔE2000</th>
            <th>p95 ΔE2000</th>
            <th>Mean ΔL*</th>
            <th>Edge Corr</th>
            <th>F / M / C</th>
          </tr>
        </thead>
        <tbody id="tagSummaryBody"></tbody>
      </table>
    </div>
  </div>
</section>

<section class="section-wrap">
  <div class="card">
    <div style="padding:10px 14px;border-bottom:1px solid var(--border);font-weight:600;display:flex;justify-content:space-between;align-items:center;gap:12px;">
      <span>All Photos — 3-Way Scrollable Gallery (LRC Oracle · Rekesz Before · Rekesz Final)</span>
      <button id="toggleGalleryBtn">Show All 55 Below</button>
    </div>
    <div id="galleryContainer" class="gallery-grid" style="display:none;"></div>
  </div>
</section>

<script>
const DATA = __SCORECARD_JSON__;
const HAS_BEFORE = DATA.items.some(i => i.before_rel_path);

let state = {
  tag: null,
  search: "",
  sortBy: HAS_BEFORE ? "improvement" : "delta_e_p95",
  selectedId: null,
  mode: HAS_BEFORE ? "three" : "wipe",
  wipePct: 50,
  blinkTarget: "final", // "lrc" | "final" | "before"
  zoom100: false,
  galleryOpen: false,
};

document.getElementById("sortBy").value = state.sortBy;
document.querySelectorAll(".mode-btn").forEach(b => b.classList.toggle("active", b.dataset.mode === state.mode));

function fmt(n, digits = 2) { return Number(n).toFixed(digits); }
function signed(n, digits = 2) { return (n >= 0 ? "+" : "") + Number(n).toFixed(digits); }
function clsDe(v) { return v <= 3.5 ? "good" : v <= 7.0 ? "warn" : "bad"; }
function clsDelta(d, lowerIsBetter = true) {
  const good = lowerIsBetter ? d < -0.15 : d > 0.005;
  const bad = lowerIsBetter ? d > 0.25 : d < -0.005;
  return good ? "good" : bad ? "bad" : "meta";
}
function clsEdge(v) { return v >= 0.96 ? "good" : v >= 0.90 ? "warn" : "bad"; }
function clsRatio(v) { const d = Math.abs(v - 1.0); return d <= 0.12 ? "good" : d <= 0.25 ? "warn" : "bad"; }

function deltaSpan(cur, prev, digits = 2, lowerIsBetter = true) {
  if (prev === undefined || prev === null) return "";
  const d = cur - prev;
  return ` <span class="${clsDelta(d, lowerIsBetter)}">(${signed(d, digits)})</span>`;
}

function renderHeaderAndKpis() {
  document.getElementById("headerMeta").textContent =
    `Compared ${DATA.compared_count} / ${DATA.manifest_count} photos (${DATA.missing_refs.length} missing LRC refs) · Renderer model v${DATA.renderer_model}` +
    (HAS_BEFORE ? " · 3-way Before/Final snapshots loaded" : "");
  const a = DATA.aggregate;
  const b = DATA.baseline_aggregate;
  const kpis = [
    {
      label: "Mean ΔE2000",
      val: fmt(a.delta_e_mean) + (b ? ` <span style="font-size:13px" class="${clsDelta(a.delta_e_mean - b.delta_e_mean)}">(${signed(a.delta_e_mean - b.delta_e_mean)})</span>` : ""),
      sub: b ? `Before ${fmt(b.delta_e_mean)} → Final ${fmt(a.delta_e_mean)}` : `Median ${fmt(a.delta_e_median)}`,
      cls: clsDe(a.delta_e_mean),
    },
    {
      label: "Median ΔE2000",
      val: fmt(a.delta_e_median) + (b ? ` <span style="font-size:13px" class="${clsDelta(a.delta_e_median - b.delta_e_median)}">(${signed(a.delta_e_median - b.delta_e_median)})</span>` : ""),
      sub: b ? `Before ${fmt(b.delta_e_median)} → Final ${fmt(a.delta_e_median)}` : "50th percentile",
      cls: clsDe(a.delta_e_median),
    },
    {
      label: "p95 ΔE2000",
      val: fmt(a.delta_e_p95) + (b ? ` <span style="font-size:13px" class="${clsDelta(a.delta_e_p95 - b.delta_e_p95)}">(${signed(a.delta_e_p95 - b.delta_e_p95)})</span>` : ""),
      sub: b ? `Before ${fmt(b.delta_e_p95)} → Final ${fmt(a.delta_e_p95)}` : "Worst 5% pixels",
      cls: clsDe(a.delta_e_p95 / 2.0),
    },
    {
      label: "Edge Alignment",
      val: fmt(a.edge_correlation, 4) + (b ? ` <span style="font-size:13px" class="${clsDelta(a.edge_correlation - b.edge_correlation, false)}">(${signed(a.edge_correlation - b.edge_correlation, 4)})</span>` : ""),
      sub: b ? `Before ${fmt(b.edge_correlation, 4)} · SSIM ${fmt(a.ssim, 4)}` : `SSIM ${fmt(a.ssim, 4)}`,
      cls: clsEdge(a.edge_correlation),
    },
    {
      label: "Luma Bias (ΔL*)",
      val: signed(a.delta_l_mean),
      sub: b ? `Before ${signed(b.delta_l_mean)} · ΔC* ${signed(a.delta_chroma_mean)}` : `ΔC* ${signed(a.delta_chroma_mean)}`,
      cls: Math.abs(a.delta_l_mean) < 2 ? "good" : "warn",
    },
    {
      label: "Detail Ratios (F/M/C)",
      val: `${fmt(a.fine_detail_ratio,2)} / ${fmt(a.mid_contrast_ratio,2)} / ${fmt(a.coarse_contrast_ratio,2)}`,
      sub: b ? `Before ${fmt(b.fine_detail_ratio,2)} / ${fmt(b.mid_contrast_ratio,2)} / ${fmt(b.coarse_contrast_ratio,2)}` : "1.00 = exact match",
      cls: clsRatio(a.mid_contrast_ratio),
    },
  ];
  document.getElementById("kpis").innerHTML = kpis.map(k =>
    `<div class="kpi"><div class="label">${k.label}</div><div class="val ${k.cls}">${k.val}</div><div class="sub">${k.sub}</div></div>`
  ).join("");
}

function renderChips() {
  const tags = Object.keys(DATA.by_tag).sort();
  const wrap = document.getElementById("tagChips");
  wrap.innerHTML = `<span class="chip ${state.tag === null ? 'active' : ''}" data-tag="">All (${DATA.items.length})</span>` +
    tags.map(t => `<span class="chip ${state.tag === t ? 'active' : ''}" data-tag="${t}">${t} (${DATA.by_tag[t].count})</span>`).join("");
  wrap.querySelectorAll(".chip").forEach(el => {
    el.onclick = () => {
      state.tag = el.dataset.tag || null;
      renderChips();
      renderList();
      if (state.galleryOpen) renderGallery();
    };
  });
}

function filteredItems() {
  const q = state.search.trim().toLowerCase();
  const items = DATA.items.filter(it => {
    if (state.tag && !it.active_tags.includes(state.tag)) return false;
    if (q) {
      const hay = `${it.id} ${it.file_name} ${it.relative_path} ${it.buckets.join(" ")} ${it.active_tags.join(" ")}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });
  items.sort((a, b) => {
    switch (state.sortBy) {
      case "improvement": {
        const ia = a.before_metrics ? (a.before_metrics.delta_e_mean - a.metrics.delta_e_mean) : 0;
        const ib = b.before_metrics ? (b.before_metrics.delta_e_mean - b.metrics.delta_e_mean) : 0;
        return ib - ia;
      }
      case "delta_e_p95": return b.metrics.delta_e_p95 - a.metrics.delta_e_p95;
      case "delta_e_mean": return b.metrics.delta_e_mean - a.metrics.delta_e_mean;
      case "edge_corr": return a.metrics.edge_correlation - b.metrics.edge_correlation;
      default: return a.id.localeCompare(b.id);
    }
  });
  return items;
}

function renderList() {
  const items = filteredItems();
  if (!state.selectedId || !items.some(i => i.id === state.selectedId)) {
    state.selectedId = items.length ? items[0].id : null;
  }
  const tbody = document.getElementById("itemTable");
  tbody.innerHTML = items.map(it => {
    const m = it.metrics;
    const bm = it.before_metrics;
    const sel = it.id === state.selectedId ? "selected" : "";
    const kind = it.is_raw ? `<span class="pill raw">RAW</span>` : `<span class="pill std">STD</span>`;
    const beforeCell = bm ? `<td class="${clsDe(bm.delta_e_mean)}">${fmt(bm.delta_e_mean, 1)}</td>` : `<td class="meta">-</td>`;
    const diff = bm ? (m.delta_e_mean - bm.delta_e_mean) : null;
    const deltaCell = diff !== null ? `<td class="${clsDelta(diff)}">${signed(diff, 1)}</td>` : `<td class="meta">-</td>`;
    return `<tr class="item-row ${sel}" data-id="${it.id}">
      <td>
        <div>${kind} <strong>${it.file_name}</strong></div>
        <div class="meta">${it.buckets.join(", ")}</div>
      </td>
      ${beforeCell}
      <td class="${clsDe(m.delta_e_mean)}"><strong>${fmt(m.delta_e_mean, 1)}</strong></td>
      ${deltaCell}
      <td class="${clsEdge(m.edge_correlation)}">${fmt(m.edge_correlation, 3)}</td>
    </tr>`;
  }).join("");
  tbody.querySelectorAll(".item-row").forEach(row => {
    row.onclick = () => {
      state.selectedId = row.dataset.id;
      renderList();
      renderInspector();
    };
  });
  renderInspector();
}

function wireWipe(boxId, topId, lineId) {
  const box = document.getElementById(boxId);
  if (!box) return;
  let dragging = false;
  const updateWipe = (e) => {
    const rect = box.getBoundingClientRect();
    state.wipePct = Math.max(0, Math.min(100, ((e.clientX - rect.left) / rect.width) * 100));
    document.getElementById(topId).style.clipPath = `inset(0 ${100 - state.wipePct}% 0 0)`;
    document.getElementById(lineId).style.left = `${state.wipePct}%`;
  };
  box.onpointerdown = (e) => { dragging = true; box.setPointerCapture(e.pointerId); updateWipe(e); };
  box.onpointermove = (e) => { if (dragging) updateWipe(e); };
  box.onpointerup = () => { dragging = false; };
}

const CACHE_BUST = "?v=__REPORT_EPOCH__";
const imgUrl = (p) => p ? `${p.split("/").map(encodeURIComponent).join("/")}${CACHE_BUST}` : "";

function renderInspector() {
  const item = DATA.items.find(i => i.id === state.selectedId);
  const stage = document.getElementById("stage");
  stage.classList.toggle("zoom100", state.zoom100);
  if (!item) {
    stage.innerHTML = `<div class="meta">No compared images match the current filter.</div>`;
    return;
  }
  const m = item.metrics;
  const bm = item.before_metrics;
  document.getElementById("curTitle").textContent = `${item.id} — ${item.relative_path}`;
  document.getElementById("curSub").textContent =
    `${item.is_raw ? "RAW" : "Non-RAW"} · PV ${item.process_version} · Profile: ${item.look_name || item.camera_profile || "-"} · Tags: ${item.active_tags.join(", ")}`;

  if (state.mode === "three") {
    const beforeFig = item.before_rel_path
      ? `<figure><img src="${imgUrl(item.before_rel_path)}" alt="Rekesz Before"><div class="badge-corner badge-mid">REKESZ BEFORE</div><div class="fig-cap"><span>Before fixes</span><span class="${bm ? clsDe(bm.delta_e_mean) : ''}">${bm ? `ΔE ${fmt(bm.delta_e_mean)} · edge ${fmt(bm.edge_correlation,3)}` : ''}</span></div></figure>`
      : `<figure><div style="padding:40px;text-align:center;" class="meta">No rekesz-before snapshot</div></figure>`;
    stage.innerHTML = `
      <div class="three-up">
        <figure><img src="${imgUrl(item.lrc_rel_path)}" alt="LRC"><div class="badge-corner badge-left">LRC (ORACLE)</div><div class="fig-cap"><span>Lightroom Classic</span><span>${m.lrc_dimensions[0]}×${m.lrc_dimensions[1]}</span></div></figure>
        ${beforeFig}
        <figure><img src="${imgUrl(item.rekesz_rel_path)}" alt="Rekesz Final"><div class="badge-corner badge-right-left">REKESZ FINAL</div><div class="fig-cap"><span>After fixes</span><span class="${clsDe(m.delta_e_mean)}">ΔE ${fmt(m.delta_e_mean)} · edge ${fmt(m.edge_correlation,3)}</span></div></figure>
      </div>`;
  } else if (state.mode === "wipe") {
    stage.innerHTML = `
      <div class="wipe-box" id="wipeBox">
        <img src="${imgUrl(item.rekesz_rel_path)}" alt="Rekesz Final" draggable="false">
        <div class="wipe-top" id="wipeTop" style="clip-path: inset(0 ${100 - state.wipePct}% 0 0);">
          <img src="${imgUrl(item.lrc_rel_path)}" alt="LRC" draggable="false">
        </div>
        <div class="wipe-line" id="wipeLine" style="left:${state.wipePct}%;"></div>
        <div class="badge-corner badge-left">LRC (Oracle)</div>
        <div class="badge-corner badge-right">REKESZ FINAL</div>
      </div>`;
    wireWipe("wipeBox", "wipeTop", "wipeLine");
  } else if (state.mode === "wipe_bf") {
    const leftSrc = item.before_rel_path || item.lrc_rel_path;
    const leftLabel = item.before_rel_path ? "REKESZ BEFORE" : "LRC (No Before)";
    stage.innerHTML = `
      <div class="wipe-box" id="wipeBoxBF">
        <img src="${imgUrl(item.rekesz_rel_path)}" alt="Rekesz Final" draggable="false">
        <div class="wipe-top" id="wipeTopBF" style="clip-path: inset(0 ${100 - state.wipePct}% 0 0);">
          <img src="${imgUrl(leftSrc)}" alt="Before" draggable="false">
        </div>
        <div class="wipe-line" id="wipeLineBF" style="left:${state.wipePct}%;"></div>
        <div class="badge-corner badge-mid">${leftLabel}</div>
        <div class="badge-corner badge-right">REKESZ FINAL</div>
      </div>`;
    wireWipe("wipeBoxBF", "wipeTopBF", "wipeLineBF");
  } else if (state.mode === "blink") {
    let src = item.rekesz_rel_path;
    let label = "REKESZ FINAL (Space: LRC · B: Before)";
    let badgeCls = "badge-right";
    if (state.blinkTarget === "lrc") {
      src = item.lrc_rel_path;
      label = "LRC ORACLE (Space: Final · B: Before)";
      badgeCls = "badge-left";
    } else if (state.blinkTarget === "before" && item.before_rel_path) {
      src = item.before_rel_path;
      label = "REKESZ BEFORE (Space: Final / LRC)";
      badgeCls = "badge-mid";
    }
    stage.innerHTML = `
      <div class="single-wrap" id="blinkWrap" style="cursor:pointer;">
        <img class="single-img" src="${imgUrl(src)}" alt="${label}">
        <div class="badge-corner ${badgeCls}">${label}</div>
      </div>`;
    document.getElementById("blinkWrap").onclick = () => {
      state.blinkTarget = state.blinkTarget === "lrc" ? "final" : "lrc";
      renderInspector();
    };
  } else {
    stage.innerHTML = `
      <div class="single-wrap">
        <img class="single-img" src="${imgUrl(item.diff_rel_path)}" alt="Delta E heatmap">
        <div class="badge-corner badge-left">CIEDE2000 Heatmap — Final vs LRC (0 → 20+)</div>
      </div>`;
  }

  const rows = [
    ["Dimensions (LRC / Rekesz full)", `${m.lrc_dimensions[0]}×${m.lrc_dimensions[1]} / ${m.rekesz_full_dimensions[0]}×${m.rekesz_full_dimensions[1]} (AR err ${fmt(m.aspect_ratio_error_pct, 2)}%)`],
    ["CIEDE2000 Mean", `<span class="${clsDe(m.delta_e_mean)}"><strong>${fmt(m.delta_e_mean)}</strong></span>${bm ? ` (before ${fmt(bm.delta_e_mean)})${deltaSpan(m.delta_e_mean, bm.delta_e_mean)}` : ""}`],
    ["CIEDE2000 Median / p95", `${fmt(m.delta_e_median)} / ${fmt(m.delta_e_p95)}${bm ? ` (before ${fmt(bm.delta_e_median)} / ${fmt(bm.delta_e_p95)})` : ""}`],
    ["Signed ΔL* / |ΔL*|", `${signed(m.delta_l_mean)} / ${fmt(m.delta_l_abs_mean)}${bm ? ` (before ${signed(bm.delta_l_mean)})` : ""}`],
    ["Signed WB & Chroma (Δa*, Δb*, ΔC*)", `a* ${signed(m.delta_a_mean)} · b* ${signed(m.delta_b_mean)} · C* ${signed(m.delta_chroma_mean)}`],
    ["Shadows (L*<25)", `${fmt(m.shadows.pixel_fraction * 100, 1)}% px · ΔE ${fmt(m.shadows.delta_e_mean)} · ΔL* ${signed(m.shadows.delta_l_mean)}`],
    ["Midtones (25–75)", `${fmt(m.midtones.pixel_fraction * 100, 1)}% px · ΔE ${fmt(m.midtones.delta_e_mean)} · ΔL* ${signed(m.midtones.delta_l_mean)}`],
    ["Highlights (L*>75)", `${fmt(m.highlights.pixel_fraction * 100, 1)}% px · ΔE ${fmt(m.highlights.delta_e_mean)} · ΔL* ${signed(m.highlights.delta_l_mean)}`],
    ["Edge Corr / SSIM", `<span class="${clsEdge(m.edge_correlation)}">${fmt(m.edge_correlation, 4)}</span>${bm ? deltaSpan(m.edge_correlation, bm.edge_correlation, 4, false) : ""} / ${fmt(m.ssim, 4)}`],
    ["Detail Ratios (Fine / Mid / Coarse)", `<span class="${clsRatio(m.fine_detail_ratio)}">${fmt(m.fine_detail_ratio)}</span> / <span class="${clsRatio(m.mid_contrast_ratio)}">${fmt(m.mid_contrast_ratio)}</span> / <span class="${clsRatio(m.coarse_contrast_ratio)}">${fmt(m.coarse_contrast_ratio)}</span>`],
  ];
  document.getElementById("metricsBody").innerHTML = rows.map(([k, v]) => `<tr><td style="color:var(--muted)">${k}</td><td>${v}</td></tr>`).join("");

  const metaObj = {
    buckets: item.buckets,
    camera_profile: item.camera_profile,
    look_name: item.look_name,
    fidelity_warnings: item.fidelity_warnings,
    recipe: item.recipe,
  };
  document.getElementById("recipePre").textContent = JSON.stringify(metaObj, null, 2);
}

function renderTagSummary() {
  const entries = Object.entries(DATA.by_tag).sort((a, b) => b[1].delta_e_mean - a[1].delta_e_mean);
  document.getElementById("tagSummaryBody").innerHTML = entries.map(([tag, s]) => {
    const p = DATA.baseline_by_tag ? DATA.baseline_by_tag[tag] : null;
    return `<tr>
      <td><strong>${tag}</strong></td>
      <td>${s.count}</td>
      <td class="${clsDe(s.delta_e_mean)}">${fmt(s.delta_e_mean)}${p ? deltaSpan(s.delta_e_mean, p.delta_e_mean) : ""}</td>
      <td class="${clsDe(s.delta_e_p95 / 2.0)}">${fmt(s.delta_e_p95)}${p ? deltaSpan(s.delta_e_p95, p.delta_e_p95) : ""}</td>
      <td>${signed(s.delta_l_mean)}${p ? ` <span class="meta">(was ${signed(p.delta_l_mean)})</span>` : ""}</td>
      <td class="${clsEdge(s.edge_correlation)}">${fmt(s.edge_correlation, 4)}${p ? deltaSpan(s.edge_correlation, p.edge_correlation, 4, false) : ""}</td>
      <td><span class="${clsRatio(s.fine_detail_ratio)}">${fmt(s.fine_detail_ratio,2)}</span> / <span class="${clsRatio(s.mid_contrast_ratio)}">${fmt(s.mid_contrast_ratio,2)}</span> / <span class="${clsRatio(s.coarse_contrast_ratio)}">${fmt(s.coarse_contrast_ratio,2)}</span></td>
    </tr>`;
  }).join("");
}

function renderGallery() {
  const wrap = document.getElementById("galleryContainer");
  const items = filteredItems();
  wrap.innerHTML = items.map(it => {
    const m = it.metrics;
    const bm = it.before_metrics;
    const beforeHtml = it.before_rel_path
      ? `<figure><img loading="lazy" src="${imgUrl(it.before_rel_path)}" alt="Before"><div class="badge-corner badge-mid">REKESZ BEFORE</div><div class="fig-cap"><span>Before</span><span class="${bm ? clsDe(bm.delta_e_mean) : ''}">${bm ? `ΔE ${fmt(bm.delta_e_mean)} · edge ${fmt(bm.edge_correlation,3)}` : ''}</span></div></figure>`
      : "";
    return `<div class="gallery-card">
      <div class="gallery-head">
        <div><strong>${it.id}</strong> · <span class="meta">${it.relative_path}</span></div>
        <div>
          ${bm ? `<span class="meta">Before ΔE ${fmt(bm.delta_e_mean)} → </span>` : ""}
          <strong class="${clsDe(m.delta_e_mean)}">Final ΔE ${fmt(m.delta_e_mean)}</strong>
          ${bm ? deltaSpan(m.delta_e_mean, bm.delta_e_mean) : ""}
          · <span class="meta">${it.buckets.join(", ")}</span>
        </div>
      </div>
      <div class="three-up">
        <figure><img loading="lazy" src="${imgUrl(it.lrc_rel_path)}" alt="LRC"><div class="badge-corner badge-left">LRC (ORACLE)</div><div class="fig-cap"><span>Lightroom Classic</span><span>${m.lrc_dimensions[0]}×${m.lrc_dimensions[1]}</span></div></figure>
        ${beforeHtml}
        <figure><img loading="lazy" src="${imgUrl(it.rekesz_rel_path)}" alt="Final"><div class="badge-corner badge-right-left">REKESZ FINAL</div><div class="fig-cap"><span>Rekesz Final</span><span class="${clsDe(m.delta_e_mean)}">ΔE ${fmt(m.delta_e_mean)} · edge ${fmt(m.edge_correlation,3)}</span></div></figure>
      </div>
    </div>`;
  }).join("");
}

document.getElementById("toggleGalleryBtn").onclick = () => {
  state.galleryOpen = !state.galleryOpen;
  const wrap = document.getElementById("galleryContainer");
  wrap.style.display = state.galleryOpen ? "flex" : "none";
  document.getElementById("toggleGalleryBtn").textContent = state.galleryOpen ? "Hide Gallery" : `Show All ${DATA.items.length} Below`;
  if (state.galleryOpen) renderGallery();
};

document.getElementById("search").oninput = (e) => { state.search = e.target.value; renderList(); if (state.galleryOpen) renderGallery(); };
document.getElementById("sortBy").onchange = (e) => { state.sortBy = e.target.value; renderList(); if (state.galleryOpen) renderGallery(); };
document.querySelectorAll(".mode-btn").forEach(btn => {
  btn.onclick = () => {
    state.mode = btn.dataset.mode;
    document.querySelectorAll(".mode-btn").forEach(b => b.classList.toggle("active", b === btn));
    renderInspector();
  };
});
document.getElementById("zoomBtn").onclick = () => {
  state.zoom100 = !state.zoom100;
  document.getElementById("zoomBtn").classList.toggle("active", state.zoom100);
  renderInspector();
};

window.addEventListener("keydown", (e) => {
  if (document.activeElement && ["INPUT", "SELECT", "TEXTAREA"].includes(document.activeElement.tagName)) return;
  if (e.code === "Space") {
    e.preventDefault();
    if (state.mode !== "blink") {
      state.mode = "blink";
      document.querySelectorAll(".mode-btn").forEach(b => b.classList.toggle("active", b.dataset.mode === "blink"));
    }
    state.blinkTarget = state.blinkTarget === "lrc" ? "final" : "lrc";
    renderInspector();
  } else if (e.key === "b" || e.key === "B") {
    e.preventDefault();
    state.mode = "blink";
    document.querySelectorAll(".mode-btn").forEach(b => b.classList.toggle("active", b.dataset.mode === "blink"));
    state.blinkTarget = state.blinkTarget === "before" ? "final" : "before";
    renderInspector();
  } else if (e.key === "ArrowDown" || e.key === "j") {
    e.preventDefault();
    const items = filteredItems();
    const idx = items.findIndex(i => i.id === state.selectedId);
    if (idx >= 0 && idx + 1 < items.length) { state.selectedId = items[idx + 1].id; renderList(); }
  } else if (e.key === "ArrowUp" || e.key === "k") {
    e.preventDefault();
    const items = filteredItems();
    const idx = items.findIndex(i => i.id === state.selectedId);
    if (idx > 0) { state.selectedId = items[idx - 1].id; renderList(); }
  } else if (["1", "2", "3", "4", "5"].includes(e.key)) {
    const map = { "1": "three", "2": "wipe", "3": "wipe_bf", "4": "blink", "5": "heat" };
    state.mode = map[e.key];
    document.querySelectorAll(".mode-btn").forEach(b => b.classList.toggle("active", b.dataset.mode === state.mode));
    renderInspector();
  } else if (e.key === "z" || e.key === "Z") {
    state.zoom100 = !state.zoom100;
    document.getElementById("zoomBtn").classList.toggle("active", state.zoom100);
    renderInspector();
  }
});

renderHeaderAndKpis();
renderChips();
renderList();
renderTagSummary();
</script>
</body>
</html>
"#;
