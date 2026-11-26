#!/usr/bin/env python3
"""Generate the UX-review redesign mockups (design/mockups/*.html).

Self-contained HTML at 1440x900 with inline CSS only; photos and faces are
stylized CSS placeholders so the mockups carry no personal content. Render
them to PNG with any headless browser at 1440x900 (2x scale preferred).
"""

from pathlib import Path

OUT = Path(__file__).resolve().parent

CSS = """
* { margin:0; padding:0; box-sizing:border-box; }
html,body { width:1440px; height:900px; overflow:hidden; }
body {
  font-family: -apple-system, 'Segoe UI', 'Inter', Ubuntu, sans-serif;
  background:#101318; color:#cdd3dc; font-size:13px;
  display:flex; flex-direction:column;
}
.dim { color:#8b93a0; }
.faint { color:#5c6470; }
.accent { color:#7aa2e3; }
.mono { font-family: 'SF Mono', 'JetBrains Mono', Consolas, monospace; }
.menubar {
  height:28px; flex:none; display:flex; align-items:center; gap:18px;
  padding:0 14px; background:#14171d; border-bottom:1px solid #23262e;
  font-size:12.5px; color:#aeb6c2;
}
.header {
  height:46px; flex:none; display:flex; align-items:center; gap:10px;
  padding:0 14px; background:#171b22; border-bottom:1px solid #23262e;
}
.crumbs { display:flex; align-items:center; gap:6px; font-size:14px; }
.crumbs .sep { color:#4a5160; }
.crumbs .here { color:#e8ecf2; font-weight:600; }
.chip {
  padding:3px 9px; border-radius:6px; font-size:12px;
  background:#1d222b; border:1px solid #2c3340; color:#aeb6c2;
}
.chip.info { border-color:#31456b; color:#8fb0e8; background:#1a2130; }
.seg { display:flex; border:1px solid #2c3340; border-radius:7px; overflow:hidden; }
.seg > div { padding:5px 14px; font-size:12.5px; color:#8b93a0; }
.seg > div.on { background:#243045; color:#cfe0f8; }
.btn {
  padding:5px 12px; border-radius:7px; font-size:12.5px;
  background:#1d222b; border:1px solid #2c3340; color:#cdd3dc;
}
.btn.primary { background:#2c4a7c; border-color:#3c5f9e; color:#eaf1fb; }
.btn.danger { background:#5a2d28; border-color:#7c3f36; color:#f2d7d3; }
.btn.subtle { border-color:transparent; background:transparent; color:#8b93a0; }
.sidebar {
  width:256px; flex:none; background:#14171d; border-right:1px solid #23262e;
  padding:8px 0; overflow:hidden;
}
.trow { display:flex; align-items:center; gap:7px; padding:5px 12px; border-radius:6px; margin:0 6px; }
.trow.sel { background:#243045; }
.trow .gl { color:#565e6c; width:10px; text-align:center; }
.spacer { flex:1; }
.photo {
  background:linear-gradient(160deg,#31527c 0%,#7ba3cf 45%,#d9c9a3 78%,#4c6b52 100%);
  border-radius:6px; position:relative; overflow:hidden;
}
.photo.v { background:linear-gradient(200deg,#42354f 0%,#8f6d8a 50%,#2c3e55 100%); }
.photo.w { background:linear-gradient(180deg,#26303e 0%,#a8b8c8 60%,#39516b 100%); }
.badge {
  position:absolute; top:6px; left:6px; width:20px; height:20px; border-radius:5px;
  background:rgba(16,22,32,.78); border:1px solid #3c4456;
}
.tilecap { display:flex; align-items:baseline; gap:8px; padding:6px 2px 0; }
.tilecap .nm { font-size:12.5px; color:#c6cdd8; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.tilecap .tm { font-size:11px; color:#78818f; margin-left:auto; white-space:nowrap; }
.tag {
  font-size:10.5px; padding:1px 6px; border-radius:4px;
  background:#20293a; color:#8fb0e8; border:1px solid #31456b;
}
.sectionlbl { font-size:11px; letter-spacing:.08em; text-transform:uppercase; color:#6c7684; padding:10px 14px 4px; }
.row { display:flex; align-items:center; gap:10px; padding:7px 14px; }
.hint { font-size:11px; color:#5c6470; }
.face { border-radius:8px; position:relative; overflow:hidden;
  background:radial-gradient(circle at 50% 38%, #d9a689 0 34%, transparent 35%),
             linear-gradient(180deg,#5a4638 0 30%, #465a48 30% 100%); }
"""

def shell(title, body, extra_css=""):
    return f"""<!doctype html><html><head><meta charset="utf-8"><title>{title}</title>
<style>{CSS}{extra_css}</style></head><body>{body}</body></html>"""

# ---------------------------------------------------------------- shared bits

def tree(active="2026-02-01"):
    years = "".join(
        f'<div class="trow"><span class="gl">▸</span><span class="{ "sel" if y==active else "" }">{y}</span></div>'
        for y in ["1997","1998","2005","2011","2012","2015","2017","2019","2021","2023","2024","2026"]
    )
    return f'''<div class="sidebar">
  <div class="trow"><span class="gl">▾</span><span style="color:#e8ecf2;font-weight:600">Pictures</span></div>
  {years}
  <div class="trow"><span class="gl">▸</span><span class="dim">Ázsia 2026</span></div>
  <div class="trow sel"><span class="gl">▾</span><span style="color:#e8ecf2">2026-02-01</span></div>
  <div class="trow" style="padding-left:34px"><span class="dim">517 photos · 103 located</span></div>
</div>'''

def photos_grid(cols, tile_w, tile_h, captions=True, checks=False, variant=""):
    tiles = []
    names = ["DSC_0107.NEF","IMG_3226.JPG","DSC_0285.JPG","IMG_20180331_134600_1.jpg",
             "DSC_0109.NEF","IMG_20180331_134604.jpg","DSC_0290.NEF","IMG_20180331_131225.jpg",
             "DSC_0292.NEF","IMG_20180331_131212.jpg","DSC_0295.NEF","IMG_20180331_134521.jpg"]
    times = ["10:19","10:58","11:12","13:12","13:45","13:46","14:02","14:31","15:05","15:21","15:44","16:03"]
    for i in range(cols * 2):
        v = ["", " v", " w"][i % 3]
        check = '<div style="position:absolute;top:7px;left:7px;width:19px;height:19px;border-radius:5px;background:#2c4a7c;border:1px solid #3c5f9e;color:#eaf1fb;font-size:12px;display:flex;align-items:center;justify-content:center">✓</div>' if checks else ""
        cap = f'<div class="tilecap"><span class="nm">{names[i%12]}</span><span class="tm">{times[i%12]}</span></div>' if captions else ""
        tiles.append(
            f'<div style="width:{tile_w}px;flex:none;position:relative">{check}<div class="photo{v}" style="width:{tile_w}px;height:{tile_h}px"></div>{cap}</div>'
        )
    return f'<div style="display:flex;flex-wrap:wrap;gap:10px;padding:14px">{"".join(tiles)}</div>'

# ---------------------------------------------------------------- 1. grid-a

def grid_a():
    body = f'''
<div class="menubar"><span>File</span><span>View</span><span class="spacer"></span><span class="faint">rekesz</span></div>
<div class="header">
  <div class="crumbs"><span>Pictures</span><span class="sep">›</span><span>2026</span><span class="sep">›</span><span>Ázsia 2026</span><span class="sep">›</span><span class="here">2026-02-01</span></div>
  <span class="chip">517 photos</span><span class="chip info">4 selected</span>
  <span class="spacer"></span>
  <div class="seg"><div class="on">Grid</div><div>Map</div><div>People</div></div>
  <span class="chip">Developed</span><button class="btn">Quick +</button>
</div>
<div style="flex:1;display:flex;min-height:0">
  {tree()}
  <div style="flex:1;overflow:hidden">
    <div style="display:flex;justify-content:flex-end;padding:8px 14px 0">
      <span class="chip info">ⓘ Capture times available — <u>order by capture time</u></span>
    </div>
    {photos_grid(5, 216, 144, checks=True)}
  </div>
</div>'''
    return shell("grid-a", body)

# ---------------------------------------------------------------- 2. grid-b

def grid_b():
    tiles = "".join(
        f'<div class="photo{["", " v", " w"][i%3]}" style="width:238px;height:158px;flex:none">'
        f'<div class="cap"><b>DSC_0107.NEF</b><span>2026-02-01 10:19 · NEF+JPG · Developed</span></div></div>'
        for i in range(18)
    )
    years = "".join(
        f'<div class="trow"><span class="gl">▸</span><span>{y}</span></div>'
        for y in ["1997", "1998", "2005", "2011", "2012", "2015", "2017", "2019", "2021", "2023", "2024"]
    )
    top = '''<div class="topbar">
<button class="btn folders-toggle">▤ Folders</button>
<b>Pictures › 2026 › Ázsia 2026 › <span class="here-crumb">2026-02-01 ▾</span></b>
<span class="chip">517</span><span class="spacer"></span>
<div class="seg"><div class="on">Grid</div><div>Map</div><div>People</div></div></div>'''
    body = top + f'''
<div style="flex:1;position:relative;background:#0b0d10">
  <div style="display:flex;flex-wrap:wrap;gap:4px;padding:4px">{tiles}</div>
  <div style="position:absolute;top:10px;left:298px" class="chip info">4 selected · 2026-02-01</div>
  <div class="treedrawer">
    <div class="td-title">Folders <span class="hint">on demand — click outside or Esc to close</span></div>
    <div class="trow"><span class="gl">▾</span><span style="color:#e8ecf2">Pictures</span></div>
    {years}
    <div class="trow"><span class="gl">▾</span><span>Ázsia 2026</span></div>
    <div class="trow" style="padding-left:34px"><span class="gl">▸</span><span>2026-01-27</span></div>
    <div class="trow sel" style="padding-left:34px"><span class="gl">▾</span><span style="color:#e8ecf2">2026-02-01</span></div>
  </div>
  <div style="position:absolute;bottom:18px;left:50%;transform:translateX(-50%)"
       class="dock"><span>4 selected</span><button class="btn primary">Develop</button><button class="btn">Export…</button><span class="hint">Esc clears</span></div>
</div>'''
    extra = """
.topbar { position:absolute; top:0; left:0; right:0; z-index:6; display:flex; gap:10px; align-items:center;
  padding:8px 12px; background:linear-gradient(180deg, rgba(10,12,16,.92), rgba(10,12,16,0));
  font-size:13px; color:#cdd3dc; }
.folders-toggle { background:#243045; border-color:#3c5f9e; color:#cfe0f8; }
.here-crumb { color:#e8ecf2; }
.treedrawer { position:absolute; top:44px; left:0; bottom:0; width:284px; z-index:5; padding:10px 0;
  background:rgba(14,17,22,.93); border-right:1px solid #2c3340; overflow:hidden;
  box-shadow:14px 0 34px rgba(0,0,0,.45); }
.td-title { padding:4px 14px 12px; font-size:13px; font-weight:600; color:#e8ecf2; }
.photo .cap { position:absolute; left:0; right:0; bottom:0; padding:18px 10px 8px; display:none;
  flex-direction:column; gap:2px; background:linear-gradient(180deg, transparent, rgba(8,10,14,.9)); }
.photo .cap b { font-size:12.5px; font-weight:600; color:#eef2f8; }
.photo .cap span { font-size:11px; color:#a9b2c0; }
.photo:hover .cap { display:flex; }
.photo:hover { outline:2px solid #4f7cd9; outline-offset:-2px; }
.dock { display:flex; align-items:center; gap:12px; padding:10px 16px; border-radius:12px;
  background:rgba(20,24,31,.94); border:1px solid #2c3340; box-shadow:0 8px 28px rgba(0,0,0,.5);
  font-size:13px; color:#cdd3dc; }
"""
    return shell("grid-b", body, extra)

# ---------------------------------------------------------------- 2c. person grid

def grid_person():
    """Person-filtered browsing: the regular grid workbench with a person
    filter instead of a directory — confirmed photos of one person with every
    album feature (selections, viewer, develop, map, capture-time order)."""
    tiles = "".join(
        f'<div style="width:216px;flex:none"><div class="photo{["", " v", " w"][i%3]}" style="width:216px;height:144px"></div>'
        f'<div class="tilecap"><span class="nm">{n}</span><span class="tm">{t}</span></div></div>'
        for i, (n, t) in enumerate([
            ("IMG_3226.JPG","10:58"),("IMG_20180331_134600_1.jpg","13:12"),("DSC_0285.JPG","14:31"),
            ("IMG_20180331_131225.jpg","15:21"),("IMG_20180331_134604.jpg","13:46"),("DSC_0290.NEF","14:02"),
            ("IMG_20180331_131212.jpg","15:05"),("DSC_0292.NEF","15:44"),("IMG_20180331_134521.jpg","13:45"),
            ("DSC_0107.NEF","10:19"),
        ])
    )
    body = f'''
<div class="menubar"><span>File</span><span>View</span><span class="spacer"></span><span class="faint">rekesz</span></div>
<div class="header">
  <div class="face" style="width:30px;height:30px;border-radius:15px;flex:none"></div>
  <div class="crumbs"><span class="here">bofii</span></div>
  <span class="chip">512 confirmed photos</span>
  <span class="chip">person filter ✕</span>
  <span class="spacer"></span>
  <button class="btn">Review suggestions (28,554)</button>
  <div class="seg"><div class="on">Grid</div><div>Map</div><div>People</div></div>
  <span class="chip">Developed</span><button class="btn">Quick +</button>
</div>
<div style="flex:1;display:flex;min-height:0">
  {tree(active="")}
  <div style="flex:1;overflow:hidden">
    <div style="display:flex;justify-content:flex-end;padding:8px 14px 0">
      <span class="chip info">ⓘ 28,554 unreviewed suggestions — <u>open triage</u></span>
    </div>
    <div style="display:flex;flex-wrap:wrap;gap:10px;padding:14px">{tiles}</div>
  </div>
</div>'''
    return shell("grid-person", body)

# ---------------------------------------------------------------- 3. import-a

def import_a():
    sources = """
<div class="sectionlbl">Volumes</div>
<div class="trow"><span>💾</span><span>System</span><span class="spacer"></span><div style="width:44px;height:4px;border-radius:2px;background:#2c3340"><div style="width:60%;height:100%;border-radius:2px;background:#3e7d4f"></div></div></div>
<div class="trow"><span>💾</span><span>Data</span><span class="spacer"></span><div style="width:44px;height:4px;border-radius:2px;background:#2c3340"><div style="width:44%;height:100%;border-radius:2px;background:#3e7d4f"></div></div></div>
<div class="sectionlbl">Scanner</div>
<div class="trow"><span>🖨</span><span>EPSON L3160</span><span class="tag">ready</span></div>
<div class="sectionlbl">Folders</div>
<div class="trow sel"><span>📁</span><span style="color:#e8ecf2">2026-02-01</span></div>
<div class="trow"><span>📁</span><span>Browse for Folder…</span></div>
"""
    options = """
<div class="sectionlbl">Destination</div>
<div style="margin:6px 10px;padding:10px;border-radius:8px;background:#1a2130;border:1px solid #31456b">
  <div style="font-size:12px;color:#8fb0e8">📁 Pictures › Imported › 2026-02-01</div>
  <div class="hint" style="margin-top:3px">Year / Year-Month-Day layout</div>
  <button class="btn" style="margin-top:8px">Change…</button>
</div>
<div class="sectionlbl">Options</div>
<div class="row"><span>Include duplicates</span><span class="spacer"></span><div style="width:30px;height:16px;border-radius:8px;background:#2c3340"><div style="width:14px;height:14px;margin:1px;border-radius:7px;background:#4a5160"></div></div></div>
<div class="row"><span>RAW/JPEG pair</span><span class="spacer"></span><span class="chip">JPEG</span></div>
<div class="sectionlbl">Library index</div>
<div class="row"><span class="dim">Ready · 133,516 files</span></div>
"""
    grid = photos_grid(4, 190, 127, checks=True)
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div class="header" style="height:48px">
  <button class="btn subtle">← Library</button>
  <div class="crumbs"><span class="here">Import — 2026-02-01</span></div>
  <span class="chip">517 photos · 5 selected</span>
  <span class="spacer"></span>
  <button class="btn">All</button><button class="btn">New</button><button class="btn">None</button>
  <button class="btn primary">Import 5 photos →</button>
</div>
<div style="flex:1;display:flex;min-height:0">
  <div class="sidebar" style="width:240px">{sources}</div>
  <div style="flex:1;overflow:hidden">{grid}</div>
  <div class="sidebar" style="width:300px;border-right:none;border-left:1px solid #23262e">{options}</div>
</div>
<div style="flex:none;height:30px;display:flex;align-items:center;gap:12px;padding:0 14px;background:#14171d;border-top:1px solid #23262e">
  <span class="dim">Rendering thumbnails</span>
  <div style="flex:1;height:4px;border-radius:2px;background:#23262e"><div style="width:34%;height:100%;border-radius:2px;background:#4f7cd9"></div></div>
  <span class="dim">16 / 517</span>
</div>'''
    return shell("import-a", body)

# ---------------------------------------------------------------- 4. import-b

def import_b():
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div class="header" style="height:56px">
  <div class="steps">
    <div class="step"><span class="dot done">✓</span>Choose source</div>
    <div class="sep"></div>
    <div class="step on"><span class="dot">2</span>Review photos</div>
    <div class="sep"></div>
    <div class="step"><span class="dot">3</span>Destination</div>
    <div class="sep"></div>
    <div class="step"><span class="dot">4</span>Done</div>
  </div>
  <span class="spacer"></span>
  <button class="btn primary">Continue with 5 photos →</button>
</div>
<div style="flex:1;background:#0e1116">{photos_grid(4, 214, 143, checks=True)}</div>
<div style="flex:none;height:46px;display:flex;align-items:center;gap:12px;padding:0 14px;background:#171b22;border-top:1px solid #23262e">
  <span class="dim">Folder source · 2026-02-01 · 517 photos found, 512 new, 5 duplicates hidden</span>
  <span class="spacer"></span>
  <button class="btn">Back</button>
  <button class="btn primary">Continue →</button>
</div>'''
    extra = """
.steps { display:flex; align-items:center; gap:12px; }
.step { display:flex; align-items:center; gap:8px; color:#8b93a0; font-size:13px; }
.step.on { color:#e8ecf2; font-weight:600; }
.dot { width:20px; height:20px; border-radius:10px; background:#1d222b; border:1px solid #2c3340;
  display:flex; align-items:center; justify-content:center; font-size:11px; }
.dot.done { background:#1f3a2b; border-color:#2f5d40; color:#8fd3a5; }
.step.on .dot { background:#2c4a7c; border-color:#3c5f9e; color:#eaf1fb; }
.sep { width:28px; height:1px; background:#2c3340; }
"""
    return shell("import-b", body, extra)

# ---------------------------------------------------------------- 5. people-a

def people_a():
    cards = "".join(
        f'''<div class="pcard">
  <div class="face" style="height:190px"><div class="ctx">Context</div>
    <div class="acts"><button class="btn primary">Accept ⏎</button><button class="btn danger">Reject N</button><button class="btn">Not a face E</button></div>
  </div>
  <div style="padding:8px 10px"><div style="display:flex;align-items:baseline;gap:8px"><b class="pct">{p}%</b><span class="hint">{n}</span></div></div>
</div>'''
        for p, n in [(87,"IMG_3226.JPG"),(86,"IMG_20180331_134600_1.jpg"),(85,"IMG_20180331_131212.jpg"),
                     (84,"DSC_0285.JPG"),(83,"IMG_20180331_134521.jpg"),(82,"IMG_20180331_131225.jpg"),
                     (81,"IMG_20180331_134604.jpg"),(80,"DSC_0290.NEF")]
    )
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div class="header">
  <div class="face" style="width:30px;height:30px;border-radius:15px"></div>
  <div><div style="font-size:15px;font-weight:600;color:#e8ecf2">bofii</div>
       <div class="hint">512 confirmed · 28,554 suggestions</div></div>
  <span class="spacer"></span>
  <div class="seg"><div>‹</div><div class="on">Page 1</div><div>›</div></div>
  <button class="btn">Rename</button><button class="btn">Merge…</button><button class="btn">Undo ⌘Z</button>
</div>
<div style="flex:1;display:flex;min-height:0">
  <div style="flex:1;overflow:hidden;padding:14px;display:grid;grid-template-columns:repeat(4,1fr);gap:12px">{cards}</div>
</div>
<div style="flex:none;height:28px;display:flex;align-items:center;gap:14px;padding:0 14px;background:#14171d;border-top:1px solid #23262e">
  <span class="hint">Y accept · N reject · E not a face · ← → navigate · ⌘Z undo</span>
  <span class="spacer"></span><span class="hint">reviewed today: 120</span>
</div>'''
    extra = """
.pcard { background:#171b22; border:1px solid #23262e; border-radius:10px; overflow:hidden; }
.pcard .ctx { position:absolute; top:8px; right:8px; font-size:11px; padding:2px 8px; border-radius:5px;
  background:rgba(16,22,32,.8); border:1px solid #2c3340; color:#aeb6c2; }
.pcard .acts { position:absolute; left:0; right:0; bottom:0; display:none; gap:6px; padding:10px;
  background:linear-gradient(180deg, transparent, rgba(8,10,14,.92)); }
.pcard:hover .acts { display:flex; }
.pct { font-size:14px; color:#8fd3a5; }
"""
    return shell("people-a", body, extra)

# ---------------------------------------------------------------- 6. people-b

def people_b():
    strip = "".join(
        f'<div class="face" style="width:84px;height:84px;{"" if i else "outline:2px solid #4f7cd9;outline-offset:-2px"}"></div>'
        for i in range(7)
    )
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div style="flex:1;display:flex;min-height:0">
  <div class="sidebar" style="width:220px">
    <div class="sectionlbl">Triage queue</div>
    <div class="row"><span class="dim">Remaining</span><span class="spacer"></span><b>58,772</b></div>
    <div class="row"><span class="dim">Reviewed today</span><span class="spacer"></span><b>120</b></div>
    <div class="row"><span class="dim">Undo</span><span class="spacer"></span><span class="chip">⌘Z last</span></div>
    <div class="sectionlbl">People</div>
    <div class="trow sel"><span>bofii</span></div>
    <div class="trow"><span>vigoo</span></div>
    <div class="trow"><span>Laura</span></div>
    <div class="trow"><span>Ilya</span></div>
  </div>
  <div style="flex:1;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:18px;background:#0e1116">
    <div class="face" style="width:380px;height:380px"></div>
    <div class="dim mono">IMG_3226.JPG · suggested bofii · 87%</div>
    <div style="display:flex;gap:12px">
      <button class="btn danger" style="padding:9px 22px">Reject — N</button>
      <button class="btn" style="padding:9px 22px">Not a face — E</button>
      <button class="btn primary" style="padding:9px 22px">Accept — Y</button>
    </div>
    <div class="hint">28,554 suggestions for bofii · about 3h 12m at your pace of 150/h</div>
  </div>
  <div class="sidebar" style="width:120px;border-right:none;border-left:1px solid #23262e">
    <div class="sectionlbl">Up next</div>
    <div style="display:flex;flex-direction:column;gap:8px;padding:8px">{strip}</div>
  </div>
</div>'''
    return shell("people-b", body)

# ---------------------------------------------------------------- 7. settings-a

def settings_a():
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div style="flex:1;display:flex;background:#101318">
  <div class="sidebar" style="width:220px">
    <div style="padding:12px 14px"><input placeholder="Search settings…" style="width:100%;background:#1a1e26;border:1px solid #2c3340;border-radius:7px;color:#cdd3dc;padding:6px 10px;font-size:12.5px"></div>
    <div class="trow sel"><span>🖼</span><span>Library</span></div>
    <div class="trow"><span>⚙</span><span>Performance</span></div>
    <div class="trow"><span>👤</span><span>Faces</span></div>
    <div class="trow"><span>🗺</span><span>Map</span></div>
    <div class="trow"><span>📥</span><span>Import</span></div>
  </div>
  <div style="flex:1;padding:22px 30px;overflow:hidden">
    <div style="font-size:19px;font-weight:600;color:#eef2f8;margin-bottom:4px">Library</div>
    <div class="hint" style="margin-bottom:18px">Where your photos live and how previews are cached.</div>
    <div class="setrow"><div><b>Picture library</b><div class="hint">/mnt/pictures/Pictures</div></div><span class="spacer"></span><button class="btn">Browse…</button></div>
    <div class="setrow"><div><b>Image cache entries</b><div class="hint">Applies immediately</div></div><span class="spacer"></span><div class="stepper"><span>−</span><b>512</b><span>+</span></div></div>
    <div class="setrow"><div><b>RAW/JPEG pair preference</b><div class="hint">Which side of a RAW+JPEG pair to display</div></div><span class="spacer"></span><div class="seg"><div>RAW</div><div class="on">JPEG</div></div></div>
    <div class="setrow"><div><b>Cache directory</b><div class="hint">~/.cache/rekesz <span class="tag">restart required</span></div></div><span class="spacer"></span><button class="btn">Browse…</button></div>
    <div style="display:flex;justify-content:flex-end;gap:10px;margin-top:22px"><button class="btn">Cancel</button><button class="btn primary">Save</button></div>
  </div>
</div>'''
    extra = """
.setrow { display:flex; align-items:center; gap:14px; padding:13px 0; border-bottom:1px solid #1c2028; }
.stepper { display:flex; align-items:center; gap:0; border:1px solid #2c3340; border-radius:7px; overflow:hidden; }
.stepper span { padding:4px 11px; background:#1d222b; color:#aeb6c2; }
.stepper b { padding:4px 14px; font-size:13px; }
"""
    return shell("settings-a", body, extra)

# ---------------------------------------------------------------- 8. settings-b

def settings_b():
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div style="flex:1;overflow:hidden;padding:26px 40px;background:#101318">
  <div style="font-size:20px;font-weight:600;color:#eef2f8;margin-bottom:18px">Settings</div>
  <div class="sec">Library</div>
  <div class="srow"><div class="lbl"><b>Picture library</b></div><div class="val mono">/mnt/pictures/Pictures</div><span class="spacer"></span><button class="btn">Browse…</button></div>
  <div class="srow"><div class="lbl"><b>Image cache entries</b><div class="hint">Applies immediately</div></div><span class="spacer"></span><div class="stepper"><span>−</span><b>512</b><span>+</span></div></div>
  <div class="srow"><div class="lbl"><b>RAW/JPEG pair preference</b></div><span class="spacer"></span><div class="seg"><div>RAW</div><div class="on">JPEG</div></div></div>
  <div class="sec">Performance</div>
  <div class="srow"><div class="lbl"><b>Worker threads</b></div><span class="spacer"></span><div class="stepper"><span>−</span><b>4</b><span>+</span></div></div>
  <div class="srow"><div class="lbl"><b>RAW worker threads</b></div><span class="spacer"></span><div class="stepper"><span>−</span><b>1</b><span>+</span></div></div>
  <div class="sec">Faces</div>
  <div class="srow"><div class="lbl"><b>Automatic face analysis</b><div class="hint">Runs in the background; pauses when you import</div></div><span class="spacer"></span><div class="seg"><div class="on">Enabled</div><div>Disabled</div></div></div>
  <div class="srow"><div class="lbl"><b>Face-analysis workers</b></div><span class="spacer"></span><div class="stepper"><span>−</span><b>1</b><span>+</span></div></div>
  <div class="sec">Map</div>
  <div class="srow"><div class="lbl"><b>Online map detail</b><div class="hint">Only visible tile coordinates are sent to OpenFreeMap. Photos and metadata never leave Rekesz.</div></div><span class="spacer"></span><div class="seg"><div class="on">Enabled</div><div>Keep offline</div></div></div>
  <div style="display:flex;justify-content:flex-end;gap:10px;margin-top:24px"><button class="btn">Cancel</button><button class="btn primary">Save</button></div>
</div>'''
    extra = """
.sec { font-size:11px; letter-spacing:.08em; text-transform:uppercase; color:#6c7684;
  border-top:1px solid #23262e; padding-top:16px; margin-top:10px; width:100%; }
.sec:first-of-type { border-top:none; margin-top:0; }
.srow { display:grid; grid-template-columns: 320px 1fr auto; gap:16px; align-items:center; padding:11px 0; border-bottom:1px solid #171b22; }
.lbl b { font-size:13.5px; font-weight:600; color:#dbe1ea; }
.stepper { display:flex; align-items:center; border:1px solid #2c3340; border-radius:7px; overflow:hidden; }
.stepper span { padding:4px 11px; background:#1d222b; color:#aeb6c2; }
.stepper b { padding:4px 14px; font-size:13px; }
.val { color:#aeb6c2; }
"""
    return shell("settings-b", body, extra)

# ---------------------------------------------------------------- 9. queue-a

def queue_a():
    rows = """
<div class="qsec">Rendering <span class="dim">· 3 running · 14 queued</span></div>
<div class="qrow"><span class="dotg"></span><span class="mono">DSC_0292.NEF</span><span class="spacer"></span><span class="hint">decoding</span><span class="x">✕</span></div>
<div class="qrow"><span class="dotg"></span><span class="mono">IMG_3226.JPG</span><span class="spacer"></span><span class="hint">decoding</span><span class="x">✕</span></div>
<div class="qsec">Face analysis <span class="dim">· 1 running · 24 queued</span></div>
<div class="qrow"><span class="dotb"></span><span class="mono">Imported/2026/2026-11-15/Scan-001.jpg</span><span class="spacer"></span><span class="hint">initializing · rank 0</span><span class="x">✕</span></div>
<div class="qrow"><span class="dimo"></span><span class="mono">Scan-002.jpg … Scan-024.jpg</span><span class="spacer"></span><span class="hint">queued · click to cancel</span></div>
"""
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div class="header">
  <div class="crumbs"><span class="here">2026-02-01</span></div><span class="chip">517 photos</span>
  <span class="spacer"></span>
  <div class="seg"><div class="on">Grid</div><div>Map</div><div>People</div></div>
  <span class="chip">Developed</span>
</div>
<div style="flex:1;position:relative;background:#0e1116">
  {photos_grid(5, 216, 144)}
  <div class="drawer">
    <div style="display:flex;align-items:center;padding:10px 14px;border-bottom:1px solid #23262e">
      <b>Activity</b><span class="spacer"></span><span class="hint">paused until 4 active</span><span class="x" style="margin-left:12px">✕</span>
    </div>
    {rows}
  </div>
  <div class="dockbar">
    <span class="dotg"></span><span>3 rendering · 25 face-analysis jobs · 0 errors</span>
    <span class="spacer"></span><span class="hint">details ▴</span>
  </div>
</div>'''
    extra = """
.drawer { position:absolute; right:14px; bottom:56px; width:460px; max-height:420px; overflow:hidden;
  background:rgba(20,24,31,.97); border:1px solid #2c3340; border-radius:12px; box-shadow:0 12px 36px rgba(0,0,0,.55); }
.qsec { padding:10px 14px 4px; font-size:12px; color:#8fb0e8; font-weight:600; }
.qrow { display:flex; align-items:center; gap:9px; padding:6px 14px; font-size:12.5px; }
.dotg { width:8px; height:8px; border-radius:4px; background:#3e7d4f; flex:none; }
.dotb { width:8px; height:8px; border-radius:4px; background:#4f7cd9; flex:none; }
.dimo { width:8px; height:8px; border-radius:4px; background:#4a5160; flex:none; }
.x { color:#5c6470; padding:0 4px; }
.dockbar { position:absolute; left:14px; right:14px; bottom:12px; display:flex; align-items:center; gap:10px;
  padding:8px 14px; border-radius:9px; background:rgba(20,24,31,.96); border:1px solid #2c3340; font-size:12.5px; }
"""
    return shell("queue-a", body, extra)

# ---------------------------------------------------------------- 10. queue-b

def queue_b():
    rows = "".join(
        f'<div class="qrow"><span class="{"dotg" if i<3 else "dimo"}"></span><span class="mono">DSC_029{i}.NEF</span>'
        f'<span class="spacer"></span><span class="hint">{"decoding" if i<3 else "queued"}</span></div>'
        for i in range(9)
    )
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div class="header" style="height:42px">
  <div class="crumbs"><span class="here">2026-02-01</span></div>
  <span class="spacer"></span>
  <div class="seg"><div class="on">Grid</div><div>Map</div><div>People</div></div>
</div>
<div style="flex:1;display:flex;min-height:0">
  <div style="flex:1;background:#0e1116">{photos_grid(4, 216, 144)}</div>
  <div style="width:400px;flex:none;background:#14171d;border-left:1px solid #23262e;display:flex;flex-direction:column">
    <div style="height:42px;flex:none;display:flex;align-items:center;padding:0 14px;border-bottom:1px solid #23262e;gap:10px">
      <b>Activity</b><span class="spacer"></span><button class="btn subtle">Pause faces</button>
    </div>
    <div style="display:flex;gap:0;padding:10px 14px 0"><div class="seg"><div class="on">Render</div><div>Faces</div><div>Map</div></div><span class="spacer"></span><span class="hint" style="align-self:center">4 running · 38 queued</span></div>
    <div style="height:44px;margin:12px 14px;border-radius:8px;background:linear-gradient(90deg,#1a2130 0 12%,#2c4a7c 12% 14%,#1a2130 14% 38%,#2c4a7c 38% 41%,#1a2130 41% 70%,#2c4a7c 70% 73%,#1a2130 73%)"></div>
    <div style="overflow:hidden">{rows}</div>
    <div style="margin-top:auto;padding:10px 14px;border-top:1px solid #23262e" class="hint">
      render 2.1/s · faces 0.8/s · summary 1/1 · permit: held (rank 0) · waiters 2
    </div>
  </div>
</div>'''
    extra = """
.qrow { display:flex; align-items:center; gap:9px; padding:6px 14px; font-size:12.5px; }
.dotg { width:8px; height:8px; border-radius:4px; background:#3e7d4f; flex:none; }
.dimo { width:8px; height:8px; border-radius:4px; background:#4a5160; flex:none; }
"""
    return shell("queue-b", body, extra)

# ---------------------------------------------------------------- 11. develop-a

def develop_a():
    def slider(label, value, frac, unit=""):
        return f'''<div class="srow2"><div class="slbl">{label}</div>
          <div class="sbar"><div style="width:{frac}%"></div></div>
          <div class="sval mono">{value}{unit}</div><div class="sreset hint">reset</div></div>'''
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div class="header" style="height:42px">
  <button class="btn subtle">←</button>
  <div class="crumbs"><span class="here">DSC_0107.NEF</span></div>
  <span class="chip">NEF + JPG · 2026-02-01 10:19</span>
  <span class="spacer"></span>
  <div class="seg"><div class="on">Developed</div><div>Baseline</div></div>
</div>
<div style="flex:1;display:flex;min-height:0">
  <div style="flex:1;background:#0b0d10;display:flex;align-items:center;justify-content:center">
    <div class="photo" style="width:760px;height:560px"></div>
  </div>
  <div style="width:330px;flex:none;background:#14171d;border-left:1px solid #23262e;overflow:hidden;padding-bottom:12px">
    <div style="padding:12px 16px;border-bottom:1px solid #23262e">
      <div style="font-size:14px;font-weight:600;color:#eef2f8">Develop edits</div>
      <div class="hint">imported from Lightroom · 14 active edits</div>
    </div>
    <div class="dsec">Light</div>
    {slider("Exposure", "+0.39", 62)}
    {slider("Contrast", "+7", 20)}
    {slider("Highlights", "−62", 12)}
    {slider("Shadows", "+47", 70)}
    {slider("Whites", "+45", 66)}
    {slider("Blacks", "−13", 34)}
    <div class="dsec">Color</div>
    {slider("Saturation", "+2", 8)}
    {slider("Vibrance", "+15", 30)}
    <div class="dsec">Presence</div>
    {slider("Clarity", "+43", 58)}
    {slider("Texture", "+18", 36)}
  </div>
</div>'''
    extra = """
.dsec { font-size:11px; letter-spacing:.08em; text-transform:uppercase; color:#6c7684; padding:12px 16px 4px; }
.srow2 { display:grid; grid-template-columns: 78px 1fr 52px auto; gap:10px; align-items:center; padding:5px 16px; }
.slbl { font-size:12.5px; color:#c6cdd8; }
.sbar { height:4px; border-radius:2px; background:#23262e; position:relative; }
.sbar > div { position:absolute; left:0; top:0; height:100%; border-radius:2px; background:#4f7cd9; }
.sval { font-size:12px; color:#aeb6c2; text-align:right; }
.sreset { visibility:hidden; }
.srow2:hover .sreset { visibility:visible; }
"""
    return shell("develop-a", body, extra)

# ---------------------------------------------------------------- 12. develop-b

def develop_b():
    def notes():
        vals = [("Exposure","+0.39"),("Contrast","+7"),("Highlights","−62"),("Shadows","+47"),
                ("Whites","+45"),("Blacks","−13"),("Saturation","+2"),("Vibrance","+15"),("Clarity","+43")]
        return "".join(f'<div class="nrow"><span>{k}</span><span class="spacer"></span><b class="mono">{v}</b></div>' for k, v in vals)
    body = f'''
<div class="menubar"><span>File</span><span>View</span></div>
<div class="header" style="height:42px">
  <button class="btn subtle">←</button>
  <div class="crumbs"><span class="here">DSC_0107.NEF</span></div>
  <span class="spacer"></span>
  <div class="seg"><div class="on">Split</div><div>Baseline</div><div>Developed</div></div>
</div>
<div style="flex:1;display:flex;min-height:0;background:#0b0d10;padding:18px;gap:18px">
  <div style="flex:1;display:flex;flex-direction:column;gap:8px">
    <div class="hint">BASELINE — camera original</div>
    <div class="photo w" style="flex:1;filter:saturate(.7) brightness(.82)"></div>
  </div>
  <div style="width:300px;flex:none;display:flex;flex-direction:column;background:#14171d;border:1px solid #23262e;border-radius:12px;overflow:hidden">
    <div style="padding:12px 16px;border-bottom:1px solid #23262e">
      <b>14 edits between</b><div class="hint">developed render vs baseline</div>
    </div>
    <div style="overflow:hidden">{notes()}</div>
    <div style="margin-top:auto;padding:12px 16px;border-top:1px solid #23262e" class="hint">
      imported from Lightroom · drag the split line
    </div>
  </div>
  <div style="flex:1;display:flex;flex-direction:column;gap:8px">
    <div class="hint">DEVELOPED — recipe applied</div>
    <div class="photo" style="flex:1;filter:saturate(1.1) brightness(1.05)"></div>
  </div>
</div>'''
    extra = """
.nrow { display:flex; padding:6px 16px; font-size:12.5px; border-bottom:1px solid #171b22; }
.nrow b { color:#8fb0e8; font-weight:500; }
"""
    return shell("develop-b", body, extra)

# ---------------------------------------------------------------- write all

PAGES = {
    "grid-a": grid_a, "grid-b": grid_b, "grid-person": grid_person,
    "import-a": import_a, "import-b": import_b,
    "people-a": people_a, "people-b": people_b,
    "settings-a": settings_a, "settings-b": settings_b,
    "queue-a": queue_a, "queue-b": queue_b,
    "develop-a": develop_a, "develop-b": develop_b,
}

def main() -> None:
    for name, builder in PAGES.items():
        (OUT / f"{name}.html").write_text(builder(), encoding="utf-8")
        print(f"wrote {name}.html")

if __name__ == "__main__":
    main()
