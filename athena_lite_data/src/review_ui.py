"""Standalone offline interactive HTML contact sheets for manual human verification gates A-E."""

from __future__ import annotations

import base64
import html as html_lib
import io
import json
from pathlib import Path
from typing import Any, Optional

from PIL import Image

from .schema import Bucket, CanonicalRecord, ReasonCode


def _img_to_data_uri(path: Optional[Path], max_side: int = 380) -> str:
    if not path or not path.exists():
        return ""
    try:
        im = Image.open(path).convert("RGB")
        im.thumbnail((max_side, max_side))
        buf = io.BytesIO()
        im.save(buf, format="JPEG", quality=82)
        b64 = base64.b64encode(buf.getvalue()).decode("ascii")
        return f"data:image/jpeg;base64,{b64}"
    except Exception:
        return ""


_STYLE_JS_DEFAULT = [
    {"id": "swiss_minimalist", "label": "Swiss", "shortcut": "1"},
    {"id": "neo_brutalist", "label": "Brutalist", "shortcut": "2"},
    {"id": "editorial", "label": "Editorial", "shortcut": "3"},
    {"id": "retro_risograph", "label": "Risograph", "shortcut": "4"},
    {"id": "bauhaus", "label": "Bauhaus", "shortcut": "5"},
    {"id": "dark_luxury", "label": "Dark Lux", "shortcut": "6"},
    {"id": "kawaii_flat_cartoon", "label": "Kawaii", "shortcut": "7"},
    {"id": "corporate_clean", "label": "Corporate", "shortcut": "8"},
    {"id": "technical_scientific", "label": "Scientific", "shortcut": "9"},
]


def _render_html_shell(
    gate: str,
    title: str,
    subtitle: str,
    cards_data: list[dict[str, Any]],
    styles: list[dict[str, Any]],
    extra_header_html: str = "",
) -> str:
    payload = json.dumps(cards_data, ensure_ascii=False)
    styles_json = json.dumps(styles, ensure_ascii=False)
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Athena Lite — Gate {html_lib.escape(gate)}: {html_lib.escape(title)}</title>
<style>
  :root {{
    --bg: #0b1120; --surface: #111827; --border: #243044; --text: #f1f5f9;
    --muted: #94a3b8; --accent: #38bdf8; --ok: #22c55e; --bad: #ef4444; --gold: #f59e0b;
  }}
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; font-family: system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--text); }}
  header {{
    position: sticky; top: 0; z-index: 50; background: rgba(11,17,32,.95); backdrop-filter: blur(8px);
    border-bottom: 1px solid var(--border); padding: 14px 24px; display: flex; flex-wrap: wrap;
    justify-content: space-between; align-items: center; gap: 12px;
  }}
  h1 {{ margin: 0; font-size: 18px; letter-spacing: .2px; }}
  .sub {{ color: var(--muted); font-size: 12px; margin-top: 2px; }}
  .toolbar {{ display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }}
  button {{
    background: #1e293b; color: var(--text); border: 1px solid var(--border); border-radius: 6px;
    padding: 6px 12px; cursor: pointer; font-size: 12px; font-weight: 600;
  }}
  button:hover {{ border-color: var(--accent); }}
  button.primary {{ background: #0284c7; border-color: #0284c7; }}
  button.ok.active {{ background: #166534; border-color: var(--ok); }}
  button.bad.active {{ background: #7f1d1d; border-color: var(--bad); }}
  button.gold.active {{ background: #78350f; border-color: var(--gold); }}
  button.fp.active {{ background: #581c87; border-color: #c084fc; }}
  .stats {{ font-size: 12px; color: var(--muted); }}
  .grid {{
    display: grid; grid-template-columns: repeat(auto-fill, minmax(380px, 1fr));
    gap: 16px; padding: 20px 24px 60px;
  }}
  .card {{
    background: var(--surface); border: 2px solid var(--border); border-radius: 10px;
    overflow: hidden; display: flex; flex-direction: column; transition: border-color .12s;
  }}
  .card.focused {{ border-color: var(--accent); box-shadow: 0 0 0 2px rgba(56,189,248,.25); }}
  .card.state-keep {{ border-color: rgba(34,197,94,.65); }}
  .card.state-reject {{ border-color: rgba(239,68,68,.75); opacity: .78; }}
  .card.state-gold {{ border-color: rgba(245,158,11,.9); }}
  .imgs {{ display: grid; grid-template-columns: 1fr 1fr; gap: 2px; background: #020617; }}
  .imgs.single {{ grid-template-columns: 1fr; }}
  .imgs img {{ width: 100%; height: 220px; object-fit: contain; background: #ffffff; display: block; }}
  .meta {{ padding: 10px 12px; font-size: 12px; display: flex; flex-direction: column; gap: 6px; }}
  .badges {{ display: flex; flex-wrap: wrap; gap: 4px; }}
  .badge {{ padding: 2px 6px; border-radius: 4px; background: #1e293b; color: #cbd5e1; font-size: 10px; }}
  .badge.warn {{ background: #7f1d1d; color: #fecaca; }}
  .badge.nc {{ background: #78350f; color: #fde68a; }}
  .prompt {{ color: #e2e8f0; line-height: 1.35; max-height: 3.9em; overflow: hidden; }}
  .actions {{ display: flex; gap: 6px; padding: 0 12px 8px; flex-wrap: wrap; }}
  .tags {{ display: flex; gap: 4px; padding: 0 12px 12px; flex-wrap: wrap; }}
  .tag-btn {{ font-size: 10px; padding: 2px 6px; border-radius: 999px; background: #0f172a; color: #94a3b8; border: 1px solid #334155; }}
  .tag-btn.active {{ background: #1d4ed8; color: #fff; border-color: #60a5fa; }}
  .extra {{ padding: 12px 24px 0; }}
  .nav-bar {{
    padding: 12px 24px 0; display: flex; flex-wrap: wrap; justify-content: space-between;
    align-items: center; gap: 12px;
  }}
  .tabs {{ display: flex; gap: 8px; align-items: center; }}
  .tab-btn {{
    padding: 8px 14px; border-radius: 8px; font-size: 13px; font-weight: 700;
    background: #1e293b; color: #cbd5e1; border: 1px solid var(--border);
  }}
  .tab-btn.active {{ background: #0284c7; color: #ffffff; border-color: #38bdf8; }}
  .tab-btn.quar-tab.active {{ background: #7f1d1d; border-color: #ef4444; }}
  .pills {{ display: flex; gap: 6px; flex-wrap: wrap; align-items: center; padding: 8px 24px 0; }}
  .pill {{
    font-size: 11px; padding: 4px 10px; border-radius: 999px; background: #111827;
    color: #94a3b8; border: 1px solid var(--border); cursor: pointer; font-weight: 600;
  }}
  .pill.active {{ background: #1e3a5f; color: #e0f2fe; border-color: #38bdf8; }}
  pre {{ background: #020617; border: 1px solid var(--border); padding: 12px; border-radius: 8px; overflow: auto; font-size: 11px; color: #cbd5e1; max-height: 280px; }}
  .kbd {{ background: #0f172a; border: 1px solid #334155; padding: 1px 5px; border-radius: 3px; font-size: 10px; }}
</style>
</head>
<body>
<header>
  <div>
    <h1>Athena Lite — Gate {html_lib.escape(gate)}: {html_lib.escape(title)}</h1>
    <div class="sub">{html_lib.escape(subtitle)} &nbsp;|&nbsp;
      Keys: <span class="kbd">A</span> Keep &nbsp;<span class="kbd">R</span> Reject &nbsp;<span class="kbd">G</span> Gold SFT &nbsp;
      <span class="kbd">F</span> False-Positive &nbsp;<span class="kbd">1..9</span> Style Tag &nbsp;<span class="kbd">←/→</span> Move
    </div>
  </div>
  <div class="toolbar">
    <span class="stats" id="stats"></span>
    <button onclick="exportDecisions()" class="primary">Download human_decisions_{html_lib.escape(gate)}.json</button>
    <button onclick="resetAll()">Reset</button>
  </div>
</header>
{f'<div class="extra">{extra_header_html}</div>' if extra_header_html else ''}
<div class="nav-bar">
  <div class="tabs">
    <button class="tab-btn active" id="tab-valid" onclick="setTab('valid')">Valid Designs (0)</button>
    <button class="tab-btn quar-tab" id="tab-quar" onclick="setTab('quar')">Quarantined (0)</button>
    <button class="tab-btn" id="btn-ov-toggle" onclick="togglePaintOverlay()">Toggle Paint-Tree Overlay</button>
  </div>
  <div class="sub" id="view-note">Default view shows ONLY compiled valid designs.</div>
</div>
<div class="pills" id="source-pills"></div>
<div class="pills" id="reason-pills" style="display:none;"></div>
<main class="grid" id="grid"></main>
<script>
const GATE = {json.dumps(gate)};
const ITEMS = {payload};
const STYLES = {styles_json};
const STORE_KEY = "athena_lite_decisions_" + GATE;

let decisions = {{}};
try {{ decisions = JSON.parse(localStorage.getItem(STORE_KEY) || "{{}}"); }} catch {{ decisions = {{}}; }}
let activeTab = "valid";
let activeSource = "ALL";
let activeReason = "ALL";
let showPaintOverlay = false;
let focusIdx = 0;

function togglePaintOverlay() {{
  showPaintOverlay = !showPaintOverlay;
  document.getElementById("btn-ov-toggle").classList.toggle("active", showPaintOverlay);
  renderAll();
}}

function visibleItems() {{
  return ITEMS.filter(it => {{
    const isValid = it.bucket === "accepted";
    if (activeTab === "valid" && !isValid) return false;
    if (activeTab === "quar" && isValid) return false;
    if (activeSource !== "ALL" && it.source_name !== activeSource) return false;
    if (activeTab === "quar" && activeReason !== "ALL" && it.reason_code !== activeReason) return false;
    return true;
  }});
}}
function setTab(tab) {{
  activeTab = tab;
  activeReason = "ALL";
  focusIdx = 0;
  document.getElementById("tab-valid").classList.toggle("active", tab === "valid");
  document.getElementById("tab-quar").classList.toggle("active", tab === "quar");
  document.getElementById("reason-pills").style.display = tab === "quar" ? "flex" : "none";
  document.getElementById("view-note").textContent =
    tab === "valid"
      ? "Showing compiled valid designs only (compare side-by-side by source)."
      : "Collapsed quarantine tab: audit H1/H3/H4/H5/H6/H7/H8 defects or press F on false positives.";
  renderFilters();
  renderAll();
}}
function setSource(src) {{
  activeSource = src; focusIdx = 0; renderFilters(); renderAll();
}}
function setReason(rsn) {{
  activeReason = rsn; focusIdx = 0; renderFilters(); renderAll();
}}
function renderFilters() {{
  const validCount = ITEMS.filter(x => x.bucket === "accepted").length;
  const quarCount = ITEMS.length - validCount;
  document.getElementById("tab-valid").textContent = `Valid Designs (${{validCount}})`;
  document.getElementById("tab-quar").textContent = `Quarantined (${{quarCount}})`;

  const tabPool = ITEMS.filter(x => activeTab === "valid" ? x.bucket === "accepted" : x.bucket !== "accepted");
  const srcCounts = {{}};
  for (const it of tabPool) srcCounts[it.source_name] = (srcCounts[it.source_name] || 0) + 1;
  const srcNames = Object.keys(srcCounts).sort();
  document.getElementById("source-pills").innerHTML =
    `<button class="pill ${{activeSource === 'ALL' ? 'active' : ''}}" onclick="setSource('ALL')">All Sources (${{tabPool.length}})</button>` +
    srcNames.map(s => `<button class="pill ${{activeSource === s ? 'active' : ''}}" onclick="setSource('${{s}}')">${{s}} (${{srcCounts[s]}})</button>`).join("");

  if (activeTab === "quar") {{
    const rsnCounts = {{}};
    for (const it of tabPool) {{
      if (activeSource !== "ALL" && it.source_name !== activeSource) continue;
      rsnCounts[it.reason_code] = (rsnCounts[it.reason_code] || 0) + 1;
    }}
    const rsnNames = Object.keys(rsnCounts).sort();
    document.getElementById("reason-pills").innerHTML =
      `<button class="pill ${{activeReason === 'ALL' ? 'active' : ''}}" onclick="setReason('ALL')">All Reasons</button>` +
      rsnNames.map(r => `<button class="pill ${{activeReason === r ? 'active' : ''}}" onclick="setReason('${{r}}')">${{r}} (${{rsnCounts[r]}})</button>`).join("");
  }}
}}

function getDec(id) {{
  if (!decisions[id]) decisions[id] = {{ decision: "", style_tags: [], false_positive: false, note: "" }};
  return decisions[id];
}}
function save() {{
  try {{ localStorage.setItem(STORE_KEY, JSON.stringify(decisions)); }} catch {{}}
  updateStats();
}}
function updateStats() {{
  let keep = 0, rej = 0, gold = 0, fp = 0;
  for (const it of ITEMS) {{
    const d = decisions[it.sample_id];
    if (!d) continue;
    if (d.decision === "keep") keep++;
    else if (d.decision === "reject") rej++;
    else if (d.decision === "gold") gold++;
    if (d.false_positive) fp++;
  }}
  document.getElementById("stats").textContent =
    `${{ITEMS.length}} items | Keep: ${{keep}} | Gold: ${{gold}} | Reject: ${{rej}} | FP: ${{fp}}`;
}}
function setDecision(id, val) {{
  const d = getDec(id);
  d.decision = (d.decision === val ? "" : val);
  save(); renderCard(id);
}}
function toggleFP(id) {{
  const d = getDec(id);
  d.false_positive = !d.false_positive;
  save(); renderCard(id);
}}
function toggleTag(id, tag) {{
  const d = getDec(id);
  const idx = d.style_tags.indexOf(tag);
  if (idx >= 0) d.style_tags.splice(idx, 1);
  else d.style_tags.push(tag);
  save(); renderCard(id);
}}
function cardHtml(it, idx) {{
  const d = getDec(it.sample_id);
  const cls = ["card"];
  if (idx === focusIdx) cls.push("focused");
  if (d.decision) cls.push("state-" + d.decision);
  const badges = [
    `<span class="badge">${{it.source_name}}</span>`,
    `<span class="badge">${{it.origin_type}}</span>`,
    `<span class="badge ${{it.license_tier === 'research_nc' || it.license_tier === 'private_reference' ? 'nc' : ''}}">${{it.license_tier}}</span>`,
    `<span class="badge">${{it.token_count}} tok</span>`,
    `<span class="badge">${{it.width}}x${{it.height}}</span>`,
    it.ssim !== undefined && it.ssim >= 0
      ? `<span class="badge" style="${{it.reason_code === 'LOW_SSIM_FIDELITY' ? 'background:#78350f;color:#fde68a;' : 'background:#064e3b;color:#6ee7b7;'}}">SSIM ${{it.ssim.toFixed(3)}}</span>`
      : "",
    `<span class="badge ${{it.bucket !== 'accepted' ? 'warn' : ''}}">${{it.reason_code}}</span>`,
  ].join("");
  const rightUri = (showPaintOverlay && it.paint_overlay_uri) ? it.paint_overlay_uri : it.overlay_uri;
  const img2 = rightUri ? `<img src="${{rightUri}}" title="${{it.right_label || 'Takumi Re-render / Overlay'}}" />` : "";
  const imgsCls = img2 ? "imgs" : "imgs single";
  const tagsHtml = STYLES.map(s =>
    `<button class="tag-btn ${{d.style_tags.includes(s.id) ? 'active' : ''}}" onclick="toggleTag('${{it.sample_id}}','${{s.id}}')">${{s.shortcut ? s.shortcut+':' : ''}}${{s.label}}</button>`
  ).join("");
  return `<div class="${{cls.join(" ")}}" id="card-${{it.sample_id}}" onclick="setFocus(${{idx}})">
    <div class="${{imgsCls}}">
      ${{it.img_uri ? `<img src="${{it.img_uri}}" title="Rendered preview" />` : `<div style="height:220px;display:flex;align-items:center;justify-content:center;color:#94a3b8;font-size:12px;">No render</div>`}}
      ${{img2}}
    </div>
    <div class="meta">
      <div class="badges">${{badges}}</div>
      <div class="prompt" title="${{(it.prompt || '').replace(/"/g, '&quot;')}}">${{it.prompt || it.sample_id}}</div>
      <div class="sub">${{it.meta_line || it.sample_id}}</div>
    </div>
    <div class="actions">
      <button class="ok ${{d.decision === 'keep' ? 'active' : ''}}" onclick="event.stopPropagation();setDecision('${{it.sample_id}}','keep')">A: Keep</button>
      <button class="gold ${{d.decision === 'gold' ? 'active' : ''}}" onclick="event.stopPropagation();setDecision('${{it.sample_id}}','gold')">G: Gold SFT</button>
      <button class="bad ${{d.decision === 'reject' ? 'active' : ''}}" onclick="event.stopPropagation();setDecision('${{it.sample_id}}','reject')">R: Reject</button>
      <button class="fp ${{d.false_positive ? 'active' : ''}}" onclick="event.stopPropagation();toggleFP('${{it.sample_id}}')">F: False-Pos</button>
    </div>
    <div class="tags">${{tagsHtml}}</div>
  </div>`;
}}
function renderAll() {{
  const vis = visibleItems();
  if (!vis.length) {{
    document.getElementById("grid").innerHTML =
      `<div style="grid-column:1/-1;padding:40px;text-align:center;color:#94a3b8;font-size:14px;">No items in this view. Switch tabs or clear source filters.</div>`;
  }} else {{
    document.getElementById("grid").innerHTML = vis.map((it, i) => cardHtml(it, i)).join("");
  }}
  updateStats();
}}
function renderCard(id) {{
  const vis = visibleItems();
  const idx = vis.findIndex(x => x.sample_id === id);
  if (idx < 0) return;
  const el = document.getElementById("card-" + id);
  if (el) el.outerHTML = cardHtml(vis[idx], idx);
}}
function setFocus(idx) {{
  const vis = visibleItems();
  if (!vis.length) return;
  const old = vis[focusIdx];
  focusIdx = Math.max(0, Math.min(vis.length - 1, idx));
  if (old) renderCard(old.sample_id);
  const cur = vis[focusIdx];
  if (cur) renderCard(cur.sample_id);
}}
function exportDecisions() {{
  const out = {{
    gate: GATE,
    exported_at: new Date().toISOString(),
    decisions,
  }};
  const blob = new Blob([JSON.stringify(out, null, 2)], {{ type: "application/json" }});
  const a = document.createElement("a");
  a.href = URL.createObjectURL(blob);
  a.download = `human_decisions_${{GATE}}.json`;
  a.click();
}}
function resetAll() {{
  if (!confirm("Clear all saved review decisions for Gate " + GATE + "?")) return;
  decisions = {{}};
  save(); renderAll();
}}
document.addEventListener("keydown", (e) => {{
  const vis = visibleItems();
  if (!vis.length) return;
  const cur = vis[focusIdx] || vis[0];
  const k = e.key.toLowerCase();
  if (k === "arrowright" || k === "j") {{ setFocus(focusIdx + 1); document.getElementById("card-" + vis[focusIdx].sample_id)?.scrollIntoView({{block: "center", behavior: "smooth"}}); }}
  else if (k === "arrowleft" || k === "k") {{ setFocus(focusIdx - 1); document.getElementById("card-" + vis[focusIdx].sample_id)?.scrollIntoView({{block: "center", behavior: "smooth"}}); }}
  else if (k === "a") setDecision(cur.sample_id, "keep");
  else if (k === "r") setDecision(cur.sample_id, "reject");
  else if (k === "g") setDecision(cur.sample_id, "gold");
  else if (k === "f") toggleFP(cur.sample_id);
  else if (k >= "1" && k <= "9") {{
    const st = STYLES.find(s => s.shortcut === k);
    if (st) toggleTag(cur.sample_id, st.id);
  }}
}});
// Default to Valid Designs tab; auto-note count
renderFilters();
renderAll();
</script>
</body>
</html>
"""


def _build_cards(records: list[CanonicalRecord], workdir: Path, prefer_512: bool = False) -> list[dict[str, Any]]:
    cards: list[dict[str, Any]] = []
    for r in records:
        p_main = workdir / (r.preview_512_path if prefer_512 and r.preview_512_path else r.preview_native_path) if (r.preview_native_path or r.preview_512_path) else None
        p_ov = workdir / r.overlay_path if r.overlay_path else None
        meta_line = f"{r.source_item_id} · task={r.task_type} · subs={len(json.loads(r.font_substitutions_json or '[]'))}"
        try:
            hyg = json.loads(r.hygiene_details_json or "{}")
            if "source_ssim" in hyg:
                ssim_val = float(hyg["source_ssim"])
            elif "chromium_ssim" in hyg:
                ssim_val = float(hyg["chromium_ssim"])
            else:
                ssim_val = -1.0
        except Exception:
            ssim_val = -1.0
        cards.append(
            {
                "sample_id": r.sample_id,
                "source_name": r.source_name,
                "origin_type": r.origin_type,
                "license_tier": r.license_tier,
                "token_count": r.token_count,
                "width": r.width,
                "height": r.height,
                "bucket": r.bucket,
                "reason_code": r.reason_code,
                "prompt": r.prompt[:240],
                "meta_line": meta_line,
                "ssim": ssim_val,
                "right_label": "Takumi Re-render" if ssim_val >= 0 else "Overlay / Paint-Tree",
                "img_uri": _img_to_data_uri(p_main),
                "overlay_uri": _img_to_data_uri(p_ov),
                "paint_overlay_uri": "",
            }
        )
    return cards


def write_gate_a_smoke_sheet(
    records: list[CanonicalRecord],
    workdir: Path,
    out_path: Path,
    styles: Optional[list[dict[str, Any]]] = None,
) -> Path:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    cards = _build_cards(records, workdir)
    html = _render_html_shell(
        gate="A",
        title="Adapter & Compilation Smoke Test",
        subtitle="Verify font substitutions, Crello/Figma positions, SVG Y-axis orientation, and DaTikZ human filtering.",
        cards_data=cards,
        styles=styles or _STYLE_JS_DEFAULT,
    )
    out_path.write_text(html, encoding="utf-8")
    return out_path


def write_gate_b_quarantine_audit(
    quarantined: list[CanonicalRecord],
    workdir: Path,
    out_path: Path,
    samples_per_reason: int = 100,
    styles: Optional[list[dict[str, Any]]] = None,
) -> Path:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    grouped: dict[str, list[CanonicalRecord]] = {}
    for r in quarantined:
        grouped.setdefault(r.reason_code, []).append(r)
    chosen: list[CanonicalRecord] = []
    for reason in sorted(grouped.keys()):
        chosen.extend(grouped[reason][:samples_per_reason])
    cards = _build_cards(chosen, workdir)
    html = _render_html_shell(
        gate="B",
        title="Hygiene Filter & Quarantine Audit",
        subtitle="Audit red defect boxes. Press F on any bold/Brutalist/Editorial design falsely flagged!",
        cards_data=cards,
        styles=styles or _STYLE_JS_DEFAULT,
    )
    out_path.write_text(html, encoding="utf-8")
    return out_path


def write_gate_c_contact_sheets(
    records: list[CanonicalRecord],
    workdir: Path,
    out_dir: Path,
    per_page: int = 100,
    styles: Optional[list[dict[str, Any]]] = None,
) -> list[Path]:
    out_dir.mkdir(parents=True, exist_ok=True)
    by_source: dict[str, list[CanonicalRecord]] = {}
    for r in records:
        if r.bucket == Bucket.ACCEPTED.value:
            by_source.setdefault(r.source_name, []).append(r)
    written: list[Path] = []
    for src, recs in sorted(by_source.items()):
        for page_idx in range(0, len(recs), per_page):
            chunk = recs[page_idx : page_idx + per_page]
            pno = page_idx // per_page + 1
            out_path = out_dir / f"gate_C_sheet_{src}_{pno}.html"
            cards = _build_cards(chunk, workdir)
            html = _render_html_shell(
                gate="C",
                title=f"Stratified Visual Contact Sheet — {src} (Page {pno})",
                subtitle="Keep all valid styles, Reject subtle broken layouts, Promote standouts to Gold SFT (G).",
                cards_data=cards,
                styles=styles or _STYLE_JS_DEFAULT,
            )
            out_path.write_text(html, encoding="utf-8")
            written.append(out_path)
    return written


def write_gate_d_vis_targets_sheet(
    vis_cards: list[dict[str, Any]],
    out_path: Path,
    styles: Optional[list[dict[str, Any]]] = None,
) -> Path:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    legend = (
        '<div style="display:flex;gap:12px;font-size:12px;color:#cbd5e1;">'
        '<span><b style="color:#f59e0b;">■</b> Text</span>'
        '<span><b style="color:#22c55e;">■</b> Image / Hero</span>'
        '<span><b style="color:#38bdf8;">■</b> Vector / Shape</span>'
        '<span><b style="color:#94a3b8;">■</b> Background</span>'
        '</div>'
    )
    html = _render_html_shell(
        gate="D",
        title="8x8 <vis_plan> Occupancy Mask & Target Alignment Audit",
        subtitle="Verify mask cells align accurately with the 512x512 letterboxed render (no transposed axes or stretching).",
        cards_data=vis_cards,
        styles=styles or _STYLE_JS_DEFAULT,
        extra_header_html=legend,
    )
    out_path.write_text(html, encoding="utf-8")
    return out_path


def write_gate_e_final_audit(
    sample_records: list[CanonicalRecord],
    stats_markdown: str,
    workdir: Path,
    out_path: Path,
    styles: Optional[list[dict[str, Any]]] = None,
) -> Path:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    cards = _build_cards(sample_records[:60], workdir)
    extra = f"<pre>{html_lib.escape(stats_markdown)}</pre>"
    html = _render_html_shell(
        gate="E",
        title="Final Packed Shards & 60-Prompt Blind Eval Lock",
        subtitle="Verify distributions, provenance ratios, decoded sample slice, and zero-leakage proof.",
        cards_data=cards,
        styles=styles or _STYLE_JS_DEFAULT,
        extra_header_html=extra,
    )
    out_path.write_text(html, encoding="utf-8")
    return out_path


def apply_human_decisions(records: list[CanonicalRecord], decisions_path: str | Path) -> tuple[list[CanonicalRecord], dict[str, int]]:
    """Deterministically apply an exported `human_decisions_<GATE>.json` file onto records."""
    payload = json.loads(Path(decisions_path).read_text(encoding="utf-8"))
    dec_map: dict[str, dict[str, Any]] = payload.get("decisions", {})
    counts = {"keep": 0, "gold": 0, "reject": 0, "false_positive": 0}
    for r in records:
        d = dec_map.get(r.sample_id)
        if not d:
            continue
        choice = str(d.get("decision") or "").lower()
        if choice == "reject":
            r.bucket = Bucket.HUMAN_REJECTED.value
            r.reason_code = ReasonCode.HUMAN_REJECT.value
            r.human_decision = "reject"
            counts["reject"] += 1
        elif choice == "gold":
            r.bucket = Bucket.ACCEPTED.value
            r.is_gold_sft = True
            r.human_decision = "gold"
            counts["gold"] += 1
        elif choice == "keep":
            r.bucket = Bucket.ACCEPTED.value
            r.human_decision = "keep"
            counts["keep"] += 1
        if d.get("false_positive"):
            r.false_positive_flag = True
            counts["false_positive"] += 1
        tags = d.get("style_tags")
        if isinstance(tags, list) and tags:
            r.style_tags = sorted(set(str(t) for t in tags))
    return records, counts
