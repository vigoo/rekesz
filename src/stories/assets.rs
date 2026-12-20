//! Self-contained static CSS and vanilla JavaScript assets for generated photo
//! stories (both Dark and Light Exposure-inspired themes, zero-CDN lightbox,
//! interactive map explore overlay, YouTube/Vimeo click-to-load facades, and
//! live-preview SSE bridge).

pub const STORY_CSS: &str = r#"/* Rekesz Photo Stories — Editorial Dark & Light Themes */
:root {
  --font-serif: "EB Garamond", "Iowan Old Style", "Palatino Linotype", Palatino, Georgia, serif;
  --font-sans: "Montserrat", "Inter", -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  --prose-max: 680px;
  --inset-max: 720px;
  --grid-max: min(100%, max(var(--prose-max), min(84vw, 1680px)));
  --gutter: 6px;
  --radius: 2px;
}

[data-theme="dark"] {
  --bg: #161616;
  --bg-elevated: #1f1f1f;
  --bg-footer: #000000;
  --bg-related: #ffffff;
  --fg: #ececec;
  --fg-heading: #ffffff;
  --fg-muted: #a3a3a3;
  --fg-related: #1c1c1c;
  --border: #2c2c2c;
  --accent: #7aa2f7;
}

[data-theme="light"] {
  --bg: #ffffff;
  --bg-elevated: #f6f6f6;
  --bg-footer: #111111;
  --bg-related: #f5f5f5;
  --fg: #262626;
  --fg-heading: #141414;
  --fg-muted: #666666;
  --fg-related: #1c1c1c;
  --border: #e5e5e5;
  --accent: #2c5cc5;
}

*, *::before, *::after { box-sizing: border-box; }

html {
  scroll-behavior: smooth;
  -webkit-font-smoothing: antialiased;
}

body {
  margin: 0;
  background: var(--bg);
  color: var(--fg);
  font-family: var(--font-serif);
  font-size: 20px;
  line-height: 1.65;
}

a { color: var(--accent); text-decoration: underline; text-underline-offset: 3px; }
a:hover { opacity: 0.85; }

/* ─── Blog Index Page ─────────────────────────────────────────── */
body.index-page {
  background: var(--bg);
  color: var(--fg);
}

.site-topbar {
  max-width: 960px;
  margin: 0 auto;
  padding: 20px 24px 0;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  font-family: var(--font-sans);
  font-size: 12px;
  letter-spacing: 0.12em;
  text-transform: uppercase;
}

.site-topbar-nav { display: flex; flex-wrap: wrap; align-items: center; gap: 12px; }
.site-pill {
  display: inline-flex;
  align-items: center;
  padding: 6px 14px;
  border-radius: 999px;
  border: 1px solid var(--border);
  color: var(--fg);
  text-decoration: none;
  font-weight: 600;
}
.site-pill:hover { background: var(--fg-heading); color: var(--bg); border-color: var(--fg-heading); }

.site-search {
  padding: 6px 12px;
  border: 1px solid var(--border);
  background: var(--bg-elevated);
  color: var(--fg);
  border-radius: 999px;
  font-family: var(--font-sans);
  font-size: 13px;
  min-width: 180px;
}

.site-header {
  max-width: 960px;
  margin: 28px auto 36px;
  padding: 0 24px;
}

.site-header h1 {
  margin: 0;
  font-family: var(--font-sans);
  font-size: clamp(22px, 3vw, 30px);
  font-weight: 800;
  letter-spacing: 0.14em;
  text-transform: uppercase;
  color: var(--fg-heading);
}

.story-cards {
  max-width: 960px;
  margin: 0 auto 72px;
  padding: 0 24px;
  display: flex;
  flex-direction: column;
  gap: 28px;
}

.story-card {
  position: relative;
  display: flex;
  align-items: flex-end;
  justify-content: center;
  min-height: 440px;
  aspect-ratio: 2 / 1;
  border-radius: var(--radius);
  overflow: hidden;
  background: #1a1a1a;
  color: #ffffff;
  text-decoration: none;
}

.story-card img {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  object-fit: cover;
  transition: transform 0.6s ease;
}

.story-card:hover img { transform: scale(1.025); }

.story-card-scrim {
  position: absolute;
  inset: 0;
  background: linear-gradient(to top, rgba(0,0,0,0.72) 0%, rgba(0,0,0,0.22) 55%, rgba(0,0,0,0.08) 100%);
}

.story-card-meta {
  position: relative;
  z-index: 1;
  text-align: center;
  padding: 36px 28px;
}

.story-card-meta h2 {
  margin: 0 0 8px;
  font-family: var(--font-sans);
  font-size: clamp(22px, 3.2vw, 34px);
  font-weight: 800;
  letter-spacing: 0.14em;
  text-transform: uppercase;
  color: #fff;
}

.story-card-meta .subtitle {
  margin: 0 0 10px;
  font-family: var(--font-serif);
  font-style: italic;
  font-size: 20px;
  color: rgba(255,255,255,0.92);
}

.story-card-meta .date {
  font-family: var(--font-serif);
  font-size: 12px;
  letter-spacing: 0.16em;
  text-transform: uppercase;
  color: rgba(255,255,255,0.78);
}

/* ─── Story Cover Hero ────────────────────────────────────────── */
.story-hero {
  position: relative;
  min-height: 100vh;
  min-height: 100dvh;
  display: flex;
  flex-direction: column;
  justify-content: center;
  align-items: center;
  text-align: center;
  overflow: hidden;
  background: #101010;
  color: #ffffff;
  padding: 64px 24px;
}

.story-hero-bg {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.story-hero-scrim {
  position: absolute;
  inset: 0;
  background: linear-gradient(
    to bottom,
    rgba(0,0,0,calc(var(--cover-scrim, 0.35) * 0.7)) 0%,
    rgba(0,0,0,var(--cover-scrim, 0.35)) 50%,
    rgba(0,0,0,calc(var(--cover-scrim, 0.35) * 1.35)) 100%
  );
}

.story-hero-nav {
  position: absolute;
  top: 20px;
  left: 24px;
  z-index: 2;
}

.story-hero-nav a {
  display: inline-block;
  padding: 6px 14px;
  border-radius: 999px;
  background: rgba(0,0,0,0.45);
  color: #fff;
  text-decoration: none;
  font-family: var(--font-sans);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.12em;
  text-transform: uppercase;
  backdrop-filter: blur(6px);
}

.story-hero-content {
  position: relative;
  z-index: 2;
  max-width: 820px;
  text-shadow: 0 2px 24px rgba(0,0,0,0.45);
}

.story-hero-content h1 {
  margin: 0 0 14px;
  font-family: var(--font-sans);
  font-size: clamp(32px, 5.4vw, 60px);
  font-weight: 800;
  letter-spacing: 0.14em;
  text-transform: uppercase;
  line-height: 1.15;
  color: #ffffff;
}

.story-hero-content .story-subtitle {
  margin: 0;
  font-family: var(--font-serif);
  font-style: italic;
  font-weight: 400;
  font-size: clamp(20px, 2.5vw, 28px);
  color: rgba(255,255,255,0.92);
}

.story-hero-byline {
  position: absolute;
  bottom: 28px;
  left: 50%;
  transform: translateX(-50%);
  z-index: 2;
  font-family: var(--font-sans);
  font-size: 12px;
  letter-spacing: 0.14em;
  text-transform: uppercase;
  color: rgba(255,255,255,0.88);
  text-align: center;
  white-space: nowrap;
}

/* ─── Story Body Blocks ───────────────────────────────────────── */
.story-main {
  padding: 56px 0 80px;
}

.story-block {
  margin-bottom: 40px;
}

.story-heading {
  max-width: var(--prose-max);
  margin: 64px auto 20px;
  padding: 0 24px;
}

.story-heading h2 {
  margin: 0;
  font-family: var(--font-sans);
  font-size: clamp(19px, 2.2vw, 24px);
  font-weight: 700;
  letter-spacing: 0.13em;
  text-transform: uppercase;
  color: var(--fg-heading);
}

.story-prose {
  max-width: var(--prose-max);
  margin: 0 auto 28px;
  padding: 0 24px;
}

.story-prose p { margin: 0 0 1em; }
.story-prose p:last-child { margin-bottom: 0; }
.story-prose blockquote {
  margin: 24px 0;
  padding-left: 20px;
  border-left: 3px solid var(--border);
  font-style: italic;
  color: var(--fg-muted);
}

/* ─── Photo Groups (Justified, Full Row, Full Bleed, Inset) ────── */
.photo-group {
  max-width: var(--grid-max);
  margin: 0 auto 44px;
  padding: 0 20px;
  display: flex;
  flex-direction: column;
  gap: var(--gutter);
}

.photo-row {
  display: flex;
  align-items: stretch;
  gap: var(--gutter);
  width: 100%;
}

.photo-tile {
  position: relative;
  margin: 0;
  flex: var(--ar, 1.5) 1 0%;
  aspect-ratio: var(--ar, 1.5);
  overflow: hidden;
  background: var(--bg-elevated);
}

.photo-row--full .photo-tile {
  flex: 1 1 100%;
  aspect-ratio: auto;
}

.photo-tile a {
  display: block;
  width: 100%;
  height: 100%;
}

.photo-tile img {
  display: block;
  width: 100%;
  height: 100%;
  object-fit: cover;
}

.photo-row--full .photo-tile img {
  height: auto;
  object-fit: contain;
}

.photo-group--full-bleed {
  max-width: none;
  padding: 0;
  margin: 48px 0;
}

.photo-group--full-bleed .photo-tile img {
  width: 100%;
  height: auto;
}

.photo-group--inset-left .photo-row {
  max-width: var(--inset-max);
  margin-right: auto;
}

.photo-group--inset-center .photo-row {
  max-width: var(--inset-max);
  margin-left: auto;
  margin-right: auto;
}

.photo-group--inset-right .photo-row {
  max-width: var(--inset-max);
  margin-left: auto;
}

/* ─── Map Block ───────────────────────────────────────────────── */
.map-block {
  max-width: min(100%, max(var(--prose-max), min(84vw, 960px)));
  margin: 24px auto 44px;
  padding: 0 24px;
}

.map-frame {
  position: relative;
  width: 100%;
  aspect-ratio: 4 / 3;
  background: var(--bg-elevated);
  border: 1px solid var(--border);
  border-radius: var(--radius);
  overflow: hidden;
}

.map-snapshot {
  width: 100%;
  height: 100%;
  object-fit: cover;
  display: block;
}

.map-empty-placeholder {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 24px;
  text-align: center;
  background:
    radial-gradient(circle at 50% 45%, rgba(232,108,60,0.12), transparent 62%),
    repeating-linear-gradient(0deg, transparent, transparent 31px, rgba(148,163,184,0.08) 32px),
    repeating-linear-gradient(90deg, transparent, transparent 31px, rgba(148,163,184,0.08) 32px),
    var(--bg-elevated);
}

.map-empty-title {
  font-family: var(--font-sans);
  font-size: 14px;
  font-weight: 600;
  letter-spacing: 0.04em;
  color: var(--fg-heading);
}

.map-empty-hint {
  font-family: var(--font-sans);
  font-size: 12px;
  color: var(--fg-muted);
}

.map-explore-btn {
  position: absolute;
  right: 12px;
  bottom: 12px;
  z-index: 3;
  padding: 7px 14px;
  border: 1px solid rgba(255,255,255,0.22);
  border-radius: 999px;
  background: rgba(16,18,22,0.82);
  color: #fff;
  font-family: var(--font-sans);
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  cursor: pointer;
}

.map-canvas-interactive {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  z-index: 2;
}

.map-meta {
  margin-top: 10px;
  font-family: var(--font-sans);
  font-size: 12px;
  letter-spacing: 0.06em;
  color: var(--fg-muted);
  display: flex;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
}

/* ─── Video Block ─────────────────────────────────────────────── */
.video-block {
  max-width: var(--grid-max);
  margin: 32px auto 44px;
  padding: 0 20px;
}

.video-block--vertical {
  max-width: 460px;
}

.video-frame {
  position: relative;
  width: 100%;
  background: #000;
  border-radius: var(--radius);
  overflow: hidden;
}

.video-frame video, .video-frame iframe {
  display: block;
  width: 100%;
  max-height: 82vh;
  border: 0;
}

.video-facade {
  position: relative;
  width: 100%;
  aspect-ratio: var(--video-ar, 16 / 9);
  background: #0d0d0d;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  border: 0;
  padding: 0;
  color: #fff;
}

.video-facade img {
  position: absolute;
  inset: 0;
  width: 100%;
  height: 100%;
  object-fit: cover;
  opacity: 0.78;
}

.video-play-pill {
  position: relative;
  z-index: 1;
  padding: 12px 22px;
  border-radius: 999px;
  background: rgba(0,0,0,0.75);
  border: 1px solid rgba(255,255,255,0.35);
  font-family: var(--font-sans);
  font-size: 12px;
  font-weight: 700;
  letter-spacing: 0.1em;
  text-transform: uppercase;
}

.video-caption {
  margin-top: 10px;
  text-align: center;
  font-style: italic;
  font-size: 16px;
  color: var(--fg-muted);
}

/* ─── Footer & Related Stories ────────────────────────────────── */
.story-footer {
  background: var(--bg-footer);
  color: #d4d4d4;
  text-align: center;
  padding: 52px 24px;
  font-family: var(--font-sans);
  font-size: 12px;
  letter-spacing: 0.1em;
  text-transform: uppercase;
}

.related-band {
  background: var(--bg-related);
  color: var(--fg-related);
  padding: 56px 24px 72px;
}

.related-inner {
  max-width: 980px;
  margin: 0 auto;
}

.related-inner h3 {
  margin: 0 0 28px;
  font-family: var(--font-sans);
  font-size: 13px;
  letter-spacing: 0.14em;
  text-transform: uppercase;
  text-align: center;
}

.related-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: 20px;
}

.related-card {
  display: block;
  text-decoration: none;
  color: inherit;
}

.related-card img {
  width: 100%;
  aspect-ratio: 16 / 10;
  object-fit: cover;
  display: block;
  background: #222;
}

.related-card h4 {
  margin: 10px 0 4px;
  font-family: var(--font-sans);
  font-size: 14px;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
}

.related-card p {
  margin: 0;
  font-family: var(--font-serif);
  font-style: italic;
  font-size: 15px;
  color: #666;
}

/* ─── Lightbox ────────────────────────────────────────────────── */
.lb-backdrop {
  position: fixed;
  inset: 0;
  z-index: 9999;
  background: rgba(8, 9, 12, 0.96);
  display: none;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 36px 56px;
}

.lb-backdrop.open { display: flex; }

.lb-img {
  max-width: 100%;
  max-height: calc(100vh - 110px);
  object-fit: contain;
  user-select: none;
}

.lb-caption {
  margin-top: 14px;
  color: #e5e5e5;
  font-family: var(--font-serif);
  font-style: italic;
  font-size: 18px;
  text-align: center;
}

.lb-btn {
  position: fixed;
  background: rgba(255,255,255,0.1);
  border: 0;
  color: #fff;
  font-size: 26px;
  width: 44px;
  height: 44px;
  border-radius: 999px;
  cursor: pointer;
}
.lb-btn:hover { background: rgba(255,255,255,0.22); }
.lb-close { top: 18px; right: 20px; }
.lb-fs { top: 18px; right: 74px; font-size: 18px; }
.lb-prev { left: 16px; top: 50%; transform: translateY(-50%); }
.lb-next { right: 16px; top: 50%; transform: translateY(-50%); }

/* ─── Preview-mode interactive overlays ───────────────────────── */
body[data-preview-mode="1"] .photo-tile:hover .preview-photo-bar { opacity: 1; }
.preview-photo-bar {
  position: absolute;
  top: 8px;
  right: 8px;
  display: flex;
  gap: 6px;
  opacity: 0;
  transition: opacity 0.15s ease;
  z-index: 4;
}
.preview-photo-bar button {
  border: 1px solid rgba(255,255,255,0.3);
  background: rgba(16,18,22,0.85);
  color: #fff;
  border-radius: 4px;
  padding: 4px 8px;
  font-family: var(--font-sans);
  font-size: 11px;
  cursor: pointer;
}
body[data-preview-mode="1"] .story-block:hover {
  outline: 1px dashed rgba(122,162,247,0.45);
  outline-offset: 4px;
}
body[data-preview-mode="1"] .photo-tile[draggable="true"] {
  cursor: grab;
}
body[data-preview-mode="1"] .photo-tile.drag-over {
  outline: 3px solid var(--accent);
  outline-offset: -3px;
}

/* ─── Blog-Wide Stories Overview Map ──────────────────────────── */
.overview-map-wrap {
  position: relative;
  max-width: 960px;
  margin: 0 auto 32px;
  padding: 0 24px;
}

.overview-map-frame {
  position: relative;
  width: 100%;
  aspect-ratio: 16 / 9;
  min-height: 320px;
  border-radius: var(--radius);
  border: 1px solid var(--border);
  overflow: hidden;
  background: var(--bg-elevated);
}

.overview-map-canvas {
  display: block;
  width: 100%;
  height: 100%;
  cursor: grab;
  touch-action: none;
}

.overview-map-canvas:active { cursor: grabbing; }

.overview-map-tooltip {
  position: absolute;
  pointer-events: none;
  z-index: 4;
  padding: 6px 10px;
  border-radius: 4px;
  background: rgba(14, 16, 22, 0.92);
  color: #ffffff;
  font-family: var(--font-sans);
  font-size: 12px;
  line-height: 1.35;
  white-space: nowrap;
  transform: translate(-50%, calc(-100% - 14px));
  box-shadow: 0 4px 14px rgba(0,0,0,0.35);
}

.overview-map-hint {
  margin-top: 8px;
  font-family: var(--font-sans);
  font-size: 12px;
  color: var(--fg-muted);
  display: flex;
  justify-content: space-between;
  gap: 12px;
}

.overview-story-list {
  max-width: 960px;
  margin: 0 auto 72px;
  padding: 0 24px;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(280px, 1fr));
  gap: 20px;
}

.overview-story-item {
  display: flex;
  flex-direction: column;
  text-decoration: none;
  color: inherit;
  border: 1px solid var(--border);
  border-radius: var(--radius);
  overflow: hidden;
  background: var(--bg-elevated);
  transition: transform 0.2s ease, border-color 0.2s ease;
}

.overview-story-item:hover {
  transform: translateY(-2px);
  border-color: var(--accent);
  opacity: 1;
}

.overview-story-item img {
  width: 100%;
  aspect-ratio: 16 / 10;
  object-fit: cover;
  display: block;
  background: #1a1a1a;
}

.overview-story-item-body {
  padding: 14px 16px;
}

.overview-story-item-body h2 {
  margin: 0 0 6px;
  font-family: var(--font-sans);
  font-size: 15px;
  font-weight: 700;
  letter-spacing: 0.08em;
  text-transform: uppercase;
  color: var(--fg-heading);
}

.overview-story-item-body p {
  margin: 0 0 8px;
  font-family: var(--font-serif);
  font-style: italic;
  font-size: 16px;
  color: var(--fg-muted);
}

.overview-story-coords {
  font-family: var(--font-sans);
  font-size: 11px;
  letter-spacing: 0.06em;
  color: var(--fg-muted);
}

/* ─── Mobile Breakpoint ───────────────────────────────────────── */
@media (max-width: 640px) {
  :root { --grid-max: 100%; }
  body { font-size: 18px; }
  .map-block { max-width: 100%; padding: 0 12px; }
  .video-block { padding: 0 12px; }
  .story-card { min-height: 260px; aspect-ratio: 4 / 3; }
  .overview-map-frame { min-height: 260px; aspect-ratio: 4 / 3; }
  .photo-group { padding: 0 8px; gap: 4px; }
  .photo-group.photo-group--full-bleed { padding: 0; }
  .photo-row { flex-direction: column; gap: 4px; }
  .photo-tile { flex: 1 1 auto !important; aspect-ratio: auto; }
  .photo-tile img { height: auto; }
  .lb-backdrop { padding: 24px 12px; }
  .lb-prev, .lb-next { display: none; }
}
"#;

pub const LIGHTBOX_JS: &str = r#"(() => {
  const getLinks = () => Array.from(document.querySelectorAll('a[data-lightbox="story"]'));
  if (!getLinks().length && document.body.dataset.previewMode !== '1') return;

  const backdrop = document.createElement('div');
  backdrop.className = 'lb-backdrop';
  backdrop.setAttribute('role', 'dialog');
  backdrop.setAttribute('aria-modal', 'true');
  backdrop.innerHTML = `
    <button class="lb-btn lb-fs" aria-label="Toggle fullscreen" title="Fullscreen (F)">&#x26F6;</button>
    <button class="lb-btn lb-close" aria-label="Close">&times;</button>
    <button class="lb-btn lb-prev" aria-label="Previous">&#8249;</button>
    <img class="lb-img" alt="">
    <div class="lb-caption"></div>
    <button class="lb-btn lb-next" aria-label="Next">&#8250;</button>
  `;
  document.body.appendChild(backdrop);

  const img = backdrop.querySelector('.lb-img');
  const caption = backdrop.querySelector('.lb-caption');
  const fsBtn = backdrop.querySelector('.lb-fs');
  let index = 0;
  let loadSeq = 0;
  let touchStartX = null;

  function preload(links, i) {
    if (i >= 0 && i < links.length) {
      const p = new Image();
      p.src = links[i].href;
    }
  }

  function show(i) {
    const links = getLinks();
    if (!links.length) return;
    index = ((i % links.length) + links.length) % links.length;
    const seq = ++loadSeq;
    const link = links[index];
    const thumb = link.querySelector('img');
    const thumbSrc =
      thumb && thumb.complete && thumb.naturalWidth > 0
        ? thumb.currentSrc || thumb.src
        : '';
    const fullHref = link.href;

    // Show already-decoded inline photo immediately so lightbox opens in 0ms,
    // then upgrade smoothly to the full-resolution lightbox asset once ready.
    if (thumbSrc) {
      img.src = thumbSrc;
    } else {
      img.src = fullHref;
    }
    img.alt = link.dataset.alt || '';
    caption.textContent = link.dataset.caption || '';
    caption.style.display = caption.textContent ? 'block' : 'none';
    backdrop.classList.add('open');
    document.body.style.overflow = 'hidden';

    if (fullHref && fullHref !== thumbSrc) {
      const hi = new Image();
      hi.onload = () => {
        if (seq !== loadSeq || !backdrop.classList.contains('open')) return;
        img.src = fullHref;
        preload(links, index + 1);
        preload(links, index - 1);
      };
      hi.src = fullHref;
    } else {
      preload(links, index + 1);
      preload(links, index - 1);
    }
  }

  function toggleFullscreen() {
    if (!document.fullscreenElement) {
      if (backdrop.requestFullscreen) backdrop.requestFullscreen().catch(() => {});
    } else if (document.exitFullscreen) {
      document.exitFullscreen().catch(() => {});
    }
  }

  function close() {
    loadSeq++;
    backdrop.classList.remove('open');
    document.body.style.overflow = '';
    if (document.fullscreenElement === backdrop && document.exitFullscreen) {
      document.exitFullscreen().catch(() => {});
    }
  }

  document.addEventListener('click', (e) => {
    const link = e.target.closest('a[data-lightbox="story"]');
    if (!link) return;
    if (document.body.dataset.previewMode === '1' && e.target.closest('.preview-photo-bar')) {
      return;
    }
    const links = getLinks();
    const i = links.indexOf(link);
    if (i < 0) return;
    e.preventDefault();
    show(i);
  });

  if (fsBtn) fsBtn.addEventListener('click', toggleFullscreen);
  backdrop.querySelector('.lb-close').addEventListener('click', close);
  backdrop.querySelector('.lb-prev').addEventListener('click', () => show(index - 1));
  backdrop.querySelector('.lb-next').addEventListener('click', () => show(index + 1));
  backdrop.addEventListener('click', (e) => { if (e.target === backdrop) close(); });

  document.addEventListener('keydown', (e) => {
    if (!backdrop.classList.contains('open')) return;
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    if (e.key === 'Escape') close();
    else if (e.key === 'ArrowLeft') show(index - 1);
    else if (e.key === 'ArrowRight') show(index + 1);
    else if (e.key === 'f' || e.key === 'F') toggleFullscreen();
  });

  backdrop.addEventListener('touchstart', (e) => {
    if (e.touches.length === 1) touchStartX = e.touches[0].clientX;
  }, { passive: true });
  backdrop.addEventListener('touchend', (e) => {
    if (touchStartX === null || e.changedTouches.length !== 1) return;
    const dx = e.changedTouches[0].clientX - touchStartX;
    touchStartX = null;
    if (Math.abs(dx) > 45) show(dx < 0 ? index + 1 : index - 1);
  });
})();
"#;

pub const STORY_CLIENT_JS: &str = r#"(() => {
  // 1. Click-to-load privacy-friendly YouTube / Vimeo facades (delegated)
  document.addEventListener('click', (e) => {
    const btn = e.target.closest('.video-facade[data-embed-src]');
    if (!btn) return;
    const iframe = document.createElement('iframe');
    // YouTube rejects embeds missing a Referer header (Error 153). Set an
    // origin-only policy before assigning `src` so embeds receive the host
    // origin without ever leaking the page path or preview token.
    iframe.referrerPolicy = 'strict-origin-when-cross-origin';
    iframe.allow = 'accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture; web-share';
    iframe.allowFullscreen = true;
    iframe.title = 'Embedded video';
    iframe.style.aspectRatio = btn.dataset.aspectRatio || '16 / 9';
    iframe.src = btn.dataset.embedSrc;
    btn.replaceWith(iframe);
  });

  // 2. Hybrid interactive route viewer (zero external deps: pan/zoom GeoJSON route, delegated)
  document.addEventListener('click', async (e) => {
    const btn = e.target.closest('.map-explore-btn');
    if (!btn) return;
    const frame = btn.closest('.map-frame');
    if (!frame) return;
    const existing = frame.querySelector('.map-canvas-interactive');
    if (existing) {
      if (typeof existing._rekeszCleanup === 'function') existing._rekeszCleanup();
      existing.remove();
      btn.textContent = 'Explore interactive map';
      return;
    }
    const routeUrl = btn.dataset.routeUrl;
    const theme = document.documentElement.dataset.theme || 'dark';
    const canvas = document.createElement('canvas');
    canvas.className = 'map-canvas-interactive';
    frame.appendChild(canvas);
    btn.textContent = 'Close interactive map';

    let points = [];
    let stops = [];
    if (routeUrl) {
      try {
        const resp = await fetch(routeUrl);
        const geo = await resp.json();
        for (const feat of (geo.features || [])) {
          if (feat.geometry?.type === 'LineString') {
            points = points.concat(feat.geometry.coordinates);
          } else if (feat.geometry?.type === 'Point') {
            stops.push({ coord: feat.geometry.coordinates, label: feat.properties?.label || '' });
          }
        }
      } catch (_) {}
    }
    if (!canvas.isConnected) return;

    const dpr = window.devicePixelRatio || 1;
    const rect = frame.getBoundingClientRect();
    canvas.width = Math.max(1, Math.round(rect.width * dpr));
    canvas.height = Math.max(1, Math.round(rect.height * dpr));
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    let zoom = 1.0, panX = 0, panY = 0, dragging = false, lx = 0, ly = 0;

    const allCoords = points.length ? points : stops.map(s => s.coord);
    const mercY = (lat) => {
      const clamped = Math.max(-85.0511, Math.min(85.0511, lat));
      const rad = (clamped * Math.PI) / 180;
      return (1 - Math.log(Math.tan(rad) + 1 / Math.cos(rad)) / Math.PI) / 2;
    };
    const mercPoints = points.map(([lon, lat]) => [(lon + 180) / 360, mercY(lat)]);
    const mercStops = stops.map((s) => ({
      mx: (s.coord[0] + 180) / 360,
      my: mercY(s.coord[1]),
      label: s.label,
    }));
    const allMerc = allCoords.map(([lon, lat]) => [(lon + 180) / 360, mercY(lat)]);
    let minX = 1, maxX = 0, minY = 1, maxY = 0;
    for (const [mx, my] of allMerc) {
      minX = Math.min(minX, mx); maxX = Math.max(maxX, mx);
      minY = Math.min(minY, my); maxY = Math.max(maxY, my);
    }
    if (!allMerc.length) { minX = 0.45; maxX = 0.55; minY = 0.3; maxY = 0.4; }
    const spanX = Math.max(0.0005, maxX - minX);
    const spanY = Math.max(0.0005, maxY - minY);
    const midX = (minX + maxX) / 2;
    const midY = (minY + maxY) / 2;

    function projectMerc(mx, my) {
      const pad = 42 * dpr;
      const w = Math.max(1, canvas.width - pad * 2);
      const h = Math.max(1, canvas.height - pad * 2);
      const baseScale = Math.min(w / spanX, h / spanY);
      const scale = baseScale * zoom;
      return [
        canvas.width / 2 + (mx - midX) * scale + panX,
        canvas.height / 2 + (my - midY) * scale + panY,
      ];
    }

    function draw() {
      ctx.fillStyle = theme === 'light' ? '#f1f3f5' : '#14171d';
      ctx.fillRect(0, 0, canvas.width, canvas.height);
      ctx.strokeStyle = theme === 'light' ? 'rgba(0,0,0,0.06)' : 'rgba(255,255,255,0.05)';
      ctx.lineWidth = 1;
      for (let x = 0; x < canvas.width; x += 48 * dpr) {
        ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, canvas.height); ctx.stroke();
      }
      for (let y = 0; y < canvas.height; y += 48 * dpr) {
        ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(canvas.width, y); ctx.stroke();
      }
      if (mercPoints.length > 1) {
        ctx.beginPath();
        mercPoints.forEach(([mx, my], i) => {
          const [x, y] = projectMerc(mx, my);
          if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
        });
        ctx.strokeStyle = theme === 'light' ? '#2563eb' : '#60a5fa';
        ctx.lineWidth = 3 * dpr;
        ctx.lineJoin = 'round';
        ctx.lineCap = 'round';
        ctx.stroke();
      }
      mercStops.forEach((s, idx) => {
        const [x, y] = projectMerc(s.mx, s.my);
        ctx.fillStyle = theme === 'light' ? '#111827' : '#ffffff';
        ctx.beginPath(); ctx.arc(x, y, 7 * dpr, 0, Math.PI * 2); ctx.fill();
        ctx.fillStyle = theme === 'light' ? '#ffffff' : '#111827';
        ctx.font = `bold ${10 * dpr}px sans-serif`;
        ctx.textAlign = 'center';
        ctx.textBaseline = 'middle';
        ctx.fillText(String.fromCharCode(65 + (idx % 26)), x, y);
        if (s.label) {
          ctx.fillStyle = theme === 'light' ? '#111' : '#f3f4f6';
          ctx.font = `${12 * dpr}px sans-serif`;
          ctx.textAlign = 'left';
          ctx.fillText(s.label, x + 11 * dpr, y);
        }
      });
    }

    canvas.addEventListener('wheel', (we) => {
      we.preventDefault();
      zoom = Math.max(0.5, Math.min(8, zoom * (we.deltaY < 0 ? 1.15 : 0.87)));
      draw();
    }, { passive: false });
    canvas.addEventListener('pointerdown', (pe) => { dragging = true; lx = pe.clientX; ly = pe.clientY; });
    const onPointerMove = (pe) => {
      if (!dragging) return;
      panX += (pe.clientX - lx) * dpr;
      panY += (pe.clientY - ly) * dpr;
      lx = pe.clientX; ly = pe.clientY;
      draw();
    };
    const onPointerUp = () => { dragging = false; };
    window.addEventListener('pointermove', onPointerMove);
    window.addEventListener('pointerup', onPointerUp);
    window.addEventListener('pointercancel', onPointerUp);
    canvas._rekeszCleanup = () => {
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('pointerup', onPointerUp);
      window.removeEventListener('pointercancel', onPointerUp);
    };
    draw();
  });

  // 3. Client-side story search on index page (uses data-search + progressive search-index.json)
  const searchInput = document.getElementById('story-search');
  if (searchInput) {
    const cards = Array.from(document.querySelectorAll('.story-card'));
    const extraBySlug = new Map();
    if (window.location.protocol !== 'file:') {
      fetch('search-index.json')
        .then((r) => (r.ok ? r.json() : []))
        .then((rows) => {
          if (!Array.isArray(rows)) return;
          for (const row of rows) {
            if (!row || typeof row.slug !== 'string') continue;
            const hay = [
              row.title || '',
              row.subtitle || '',
              row.location || '',
              row.published_at || '',
              row.slug,
              Array.isArray(row.headings) ? row.headings.join(' ') : '',
            ].join(' ').toLowerCase();
            extraBySlug.set(row.slug, hay);
          }
          if (searchInput.value.trim()) applyFilter();
        })
        .catch(() => {});
    }
    function applyFilter() {
      const q = searchInput.value.trim().toLowerCase();
      cards.forEach((card) => {
        const slug = card.dataset.slug || '';
        const hay = extraBySlug.get(slug) || (card.dataset.search || '').toLowerCase();
        card.style.display = (!q || hay.includes(q)) ? '' : 'none';
      });
    }
    searchInput.addEventListener('input', applyFilter);
  }

  // 3b. Blog-wide interactive Stories Overview Map (map/index.html)
  const overviewCanvas = document.getElementById('stories-overview-map');
  const overviewDataEl = document.getElementById('stories-map-data');
  if (overviewCanvas && overviewDataEl) {
    let entries = [];
    try { entries = JSON.parse(overviewDataEl.textContent || '[]'); } catch (_) {}
    const ctx = overviewCanvas.getContext('2d');
    if (entries.length && ctx) {
      const tooltip = document.getElementById('stories-overview-tooltip');
      const theme = document.documentElement.dataset.theme || 'dark';
      let dpr = window.devicePixelRatio || 1;
      let zoom = 1.0, panX = 0, panY = 0;
      let dragging = false, moved = false, downX = 0, downY = 0, lx = 0, ly = 0;
      let hovered = null;
      const safeHrefRe = /^\.\.\/[a-z0-9-]+\/index\.html$/;

      function clearHover() {
        if (hovered) {
          hovered = null;
          overviewCanvas.style.cursor = dragging ? 'grabbing' : 'grab';
          if (tooltip) tooltip.hidden = true;
          draw();
        } else if (tooltip && !tooltip.hidden) {
          tooltip.hidden = true;
        }
      }

      function mercY(lat) {
        const clamped = Math.max(-82, Math.min(82, lat));
        const rad = clamped * Math.PI / 180;
        return 0.5 - Math.log(Math.tan(Math.PI / 4 + rad / 2)) / (2 * Math.PI);
      }

      const projected = entries.map((e) => ({
        ...e,
        mx: (e.lon + 180) / 360,
        my: mercY(e.lat),
      }));

      let minX = 1, maxX = 0, minY = 1, maxY = 0;
      for (const p of projected) {
        minX = Math.min(minX, p.mx); maxX = Math.max(maxX, p.mx);
        minY = Math.min(minY, p.my); maxY = Math.max(maxY, p.my);
      }
      const spanX = Math.max(maxX - minX, 0.04);
      const spanY = Math.max(maxY - minY, 0.03);
      const midX = (minX + maxX) / 2;
      const midY = (minY + maxY) / 2;

      function resize() {
        dpr = window.devicePixelRatio || 1;
        const rect = overviewCanvas.getBoundingClientRect();
        overviewCanvas.width = Math.max(1, Math.round(rect.width * dpr));
        overviewCanvas.height = Math.max(1, Math.round(rect.height * dpr));
      }

      function toScreen(mx, my) {
        const pad = 54 * dpr;
        const w = Math.max(1, overviewCanvas.width - pad * 2);
        const h = Math.max(1, overviewCanvas.height - pad * 2);
        const scale = Math.min(w / spanX, h / spanY) * 0.85 * zoom;
        const cx = overviewCanvas.width / 2 + panX;
        const cy = overviewCanvas.height / 2 + panY;
        return [cx + (mx - midX) * scale, cy + (my - midY) * scale];
      }

      function draw() {
        const w = overviewCanvas.width;
        const h = overviewCanvas.height;
        ctx.fillStyle = theme === 'light' ? '#eef2f6' : '#12161d';
        ctx.fillRect(0, 0, w, h);

        // Subtle graticule lines
        ctx.strokeStyle = theme === 'light' ? 'rgba(15,23,42,0.08)' : 'rgba(255,255,255,0.06)';
        ctx.lineWidth = 1;
        for (let lon = -180; lon <= 180; lon += 15) {
          const [x] = toScreen((lon + 180) / 360, midY);
          if (x >= 0 && x <= w) {
            ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, h); ctx.stroke();
          }
        }
        for (let lat = -60; lat <= 75; lat += 15) {
          const [, y] = toScreen(midX, mercY(lat));
          if (y >= 0 && y <= h) {
            ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(w, y); ctx.stroke();
          }
        }

        // Story pins
        for (const p of projected) {
          const [x, y] = toScreen(p.mx, p.my);
          const isHov = hovered && hovered.slug === p.slug;
          const r = (isHov ? 9 : 7) * dpr;
          ctx.fillStyle = 'rgba(0,0,0,0.38)';
          ctx.beginPath(); ctx.arc(x, y, r + 3 * dpr, 0, Math.PI * 2); ctx.fill();
          ctx.fillStyle = '#ffffff';
          ctx.beginPath(); ctx.arc(x, y, r + 1.5 * dpr, 0, Math.PI * 2); ctx.fill();
          ctx.fillStyle = isHov ? '#f59e0b' : '#e86c3c';
          ctx.beginPath(); ctx.arc(x, y, r - 1 * dpr, 0, Math.PI * 2); ctx.fill();

          ctx.font = `${isHov ? '700 ' : '600 '}${12 * dpr}px sans-serif`;
          ctx.fillStyle = theme === 'light' ? '#141414' : '#f3f4f6';
          ctx.textAlign = 'left';
          ctx.textBaseline = 'middle';
          ctx.fillText(p.title, x + r + 6 * dpr, y);
        }
      }

      function hitPin(clientX, clientY) {
        const rect = overviewCanvas.getBoundingClientRect();
        const px = (clientX - rect.left) * dpr;
        const py = (clientY - rect.top) * dpr;
        const thresh = 16 * dpr;
        let best = null, bestD = thresh * thresh;
        for (const p of projected) {
          const [x, y] = toScreen(p.mx, p.my);
          const d2 = (px - x) * (px - x) + (py - y) * (py - y);
          if (d2 <= bestD) { best = p; bestD = d2; }
        }
        return best;
      }

      overviewCanvas.addEventListener('wheel', (e) => {
        e.preventDefault();
        clearHover();
        zoom = Math.max(0.4, Math.min(12, zoom * (e.deltaY < 0 ? 1.15 : 0.87)));
        draw();
      }, { passive: false });

      overviewCanvas.addEventListener('pointerdown', (e) => {
        dragging = true; moved = false;
        downX = e.clientX; downY = e.clientY;
        lx = e.clientX; ly = e.clientY;
        clearHover();
        try { overviewCanvas.setPointerCapture(e.pointerId); } catch (_) {}
      });
      overviewCanvas.addEventListener('pointermove', (e) => {
        if (dragging) {
          if (Math.hypot(e.clientX - downX, e.clientY - downY) > 4) moved = true;
          panX += (e.clientX - lx) * dpr; panY += (e.clientY - ly) * dpr;
          lx = e.clientX; ly = e.clientY;
          draw();
          return;
        }
        const hit = hitPin(e.clientX, e.clientY);
        if (hit !== hovered) {
          hovered = hit;
          overviewCanvas.style.cursor = hit ? 'pointer' : 'grab';
          if (tooltip) {
            if (hit) {
              const [sx, sy] = toScreen(hit.mx, hit.my);
              tooltip.textContent = hit.location ? `${hit.title} — ${hit.location}` : hit.title;
              tooltip.style.left = `${sx / dpr}px`;
              tooltip.style.top = `${sy / dpr}px`;
              tooltip.hidden = false;
            } else {
              tooltip.hidden = true;
            }
          }
          draw();
        }
      });
      const endDrag = (e) => {
        dragging = false;
        overviewCanvas.style.cursor = hovered ? 'pointer' : 'grab';
        if (e && e.pointerId !== undefined) {
          try { overviewCanvas.releasePointerCapture(e.pointerId); } catch (_) {}
        }
      };
      overviewCanvas.addEventListener('pointerup', endDrag);
      overviewCanvas.addEventListener('pointercancel', (e) => { endDrag(e); clearHover(); });
      overviewCanvas.addEventListener('pointerleave', () => { if (!dragging) clearHover(); });
      window.addEventListener('pointerup', endDrag);
      overviewCanvas.addEventListener('click', (e) => {
        if (moved) return;
        const hit = hitPin(e.clientX, e.clientY);
        if (hit && typeof hit.href === 'string' && safeHrefRe.test(hit.href)) {
          window.location.href = hit.href;
        }
      });
      window.addEventListener('resize', () => { resize(); draw(); });
      resize();
      draw();
    }
  }

  // 4. Live-preview SSE in-place DOM swap + delegated interactive editor bridge
  const previewBase = document.body.dataset.previewBase;
  if (document.body.dataset.previewMode === '1' && previewBase) {
    const savedY = sessionStorage.getItem('rekesz_preview_scroll_y');
    if (savedY !== null) {
      window.scrollTo({ top: parseInt(savedY, 10) || 0, left: 0, behavior: 'instant' });
      sessionStorage.removeItem('rekesz_preview_scroll_y');
    }

    let swapInFlight = false;
    let swapPending = false;

    async function swapPreviewInPlace() {
      if (swapInFlight) {
        swapPending = true;
        return;
      }
      swapInFlight = true;
      try {
        do {
          swapPending = false;
          const resp = await fetch(window.location.href, { cache: 'no-store' });
          if (!resp.ok) throw new Error('preview fetch failed');
          const html = await resp.text();
          const parsed = new DOMParser().parseFromString(html, 'text/html');
          const newHeader = parsed.querySelector('header.story-hero');
          const newMain = parsed.querySelector('main.story-main');
          const newFooter = parsed.querySelector('footer.story-footer');
          const curHeader = document.querySelector('header.story-hero');
          const curMain = document.querySelector('main.story-main');
          const curFooter = document.querySelector('footer.story-footer');
          if (!newHeader || !newMain || !curHeader || !curMain) {
            sessionStorage.setItem('rekesz_preview_scroll_y', String(window.scrollY));
            window.location.reload();
            return;
          }

          // Clean up any open interactive map canvases before replacing DOM.
          curMain.querySelectorAll('.map-canvas-interactive').forEach((c) => {
            if (typeof c._rekeszCleanup === 'function') c._rekeszCleanup();
          });

          // Recycle already-decoded <img> elements by exact `src` and sync all
          // attributes so moving/editing blocks redraws in one frame without
          // breaking `draggable="false"` or leaving stale dimensions.
          const pool = new Map();
          const collectImgs = (root) => {
            root.querySelectorAll('img[src]').forEach((img) => {
              if (!img.complete || img.naturalWidth === 0) return;
              const key = img.getAttribute('src');
              if (!key) return;
              let list = pool.get(key);
              if (!list) {
                list = [];
                pool.set(key, list);
              }
              list.push(img);
            });
          };
          collectImgs(curHeader);
          collectImgs(curMain);

          const syncAttr = (dst, src, name) => {
            if (src.hasAttribute(name)) dst.setAttribute(name, src.getAttribute(name));
            else dst.removeAttribute(name);
          };

          const adoptImgs = (root) => {
            root.querySelectorAll('img[src]').forEach((fresh) => {
              const key = fresh.getAttribute('src');
              const list = key ? pool.get(key) : null;
              if (!list || !list.length) return;
              const live = list.pop();
              live.className = fresh.className;
              live.alt = fresh.alt;
              syncAttr(live, fresh, 'width');
              syncAttr(live, fresh, 'height');
              syncAttr(live, fresh, 'draggable');
              syncAttr(live, fresh, 'loading');
              syncAttr(live, fresh, 'decoding');
              syncAttr(live, fresh, 'srcset');
              syncAttr(live, fresh, 'sizes');
              fresh.replaceWith(live);
            });
          };

          const importedHeader = document.importNode(newHeader, true);
          const importedMain = document.importNode(newMain, true);
          adoptImgs(importedHeader);
          adoptImgs(importedMain);

          const scrollY = window.scrollY;
          if (parsed.documentElement.dataset.theme) {
            document.documentElement.dataset.theme = parsed.documentElement.dataset.theme;
          }
          if (parsed.body?.dataset?.previewRev) {
            document.body.dataset.previewRev = parsed.body.dataset.previewRev;
          }
          if (parsed.title) document.title = parsed.title;

          curHeader.replaceWith(importedHeader);
          curMain.replaceWith(importedMain);
          if (newFooter && curFooter) {
            curFooter.replaceWith(document.importNode(newFooter, true));
          }
          window.scrollTo({ top: scrollY, left: 0, behavior: 'instant' });
        } while (swapPending);
      } catch (_) {
        sessionStorage.setItem('rekesz_preview_scroll_y', String(window.scrollY));
        window.location.reload();
      } finally {
        swapInFlight = false;
      }
    }

    try {
      const rev = document.body.dataset.previewRev || '0';
      const es = new EventSource(`${previewBase}/events?rev=${encodeURIComponent(rev)}`);
      es.onmessage = (ev) => {
        if (ev.data === 'reload') {
          swapPreviewInPlace();
        }
      };
    } catch (_) {}

    function postAction(payload) {
      fetch(`${previewBase}/action`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
      }).catch(() => {});
    }

    document.addEventListener('click', (e) => {
      const btn = e.target.closest('[data-preview-action]');
      if (btn) {
        e.preventDefault();
        e.stopPropagation();
        const act = btn.dataset.previewAction;
        if (act === 'move_photo') {
          postAction({
            action: 'move_photo',
            block_id: btn.dataset.blockId,
            from_index: parseInt(btn.dataset.fromIndex || '0', 10),
            to_index: parseInt(btn.dataset.toIndex || '0', 10),
          });
        } else {
          postAction({
            action: act,
            block_id: btn.dataset.blockId,
            item_index: btn.dataset.itemIndex ? parseInt(btn.dataset.itemIndex, 10) : 0,
          });
        }
        return;
      }
      const block = e.target.closest('[data-block-id]');
      if (block && !e.target.closest('button') && !e.target.closest('a')) {
        postAction({ action: 'select_block', block_id: block.dataset.blockId });
      }
    });

    // Delegated drag-and-drop photo reordering directly inside live preview photo groups
    let dragPayload = null;
    document.addEventListener('dragstart', (e) => {
      const tile = e.target.closest('.photo-tile[draggable="true"]');
      if (!tile) return;
      dragPayload = {
        block_id: tile.dataset.blockId,
        from_index: parseInt(tile.dataset.itemIndex || '0', 10),
      };
      if (e.dataTransfer) {
        e.dataTransfer.effectAllowed = 'move';
        e.dataTransfer.setData('text/plain', String(dragPayload.from_index));
      }
    });
    document.addEventListener('dragover', (e) => {
      const tile = e.target.closest('.photo-tile[draggable="true"]');
      if (!tile || !dragPayload || dragPayload.block_id !== tile.dataset.blockId) return;
      e.preventDefault();
      tile.classList.add('drag-over');
    });
    document.addEventListener('dragleave', (e) => {
      const tile = e.target.closest('.photo-tile[draggable="true"]');
      if (tile) tile.classList.remove('drag-over');
    });
    document.addEventListener('drop', (e) => {
      const tile = e.target.closest('.photo-tile[draggable="true"]');
      if (!tile) return;
      tile.classList.remove('drag-over');
      if (!dragPayload || dragPayload.block_id !== tile.dataset.blockId) return;
      e.preventDefault();
      const toIndex = parseInt(tile.dataset.itemIndex || '0', 10);
      if (toIndex !== dragPayload.from_index) {
        postAction({
          action: 'move_photo',
          block_id: dragPayload.block_id,
          from_index: dragPayload.from_index,
          to_index: toIndex,
        });
      }
      dragPayload = null;
    });
    document.addEventListener('dragend', () => {
      dragPayload = null;
      document.querySelectorAll('.photo-tile.drag-over').forEach((t) => t.classList.remove('drag-over'));
    });
  }
})();
"#;
