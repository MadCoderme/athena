"""Standalone offline HTML Contact Sheets & Multi-Model Bake-Off UI for Master Study reviews."""

from __future__ import annotations

import base64
import html as html_lib
import io
import json
from pathlib import Path
from typing import Any, Optional

from PIL import Image


def _img_data_uri(path_str: str, max_side: int = 420) -> str:
    if not path_str:
        return ""
    p = Path(path_str)
    if not p.exists():
        return ""
    try:
        im = Image.open(p).convert("RGB")
        im.thumbnail((max_side, max_side))
        buf = io.BytesIO()
        im.save(buf, format="JPEG", quality=84)
        return "data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode("ascii")
    except Exception:
        return ""


def write_single_model_review_html(
    model_key: str,
    records: list[dict[str, Any]],
    out_path: Path,
) -> Path:
    """Generate `reviews/master_study_<model>.html`: `[Ref | v1 | v2]` + Critique + HTML + Overlay toggle."""
    out_path.parent.mkdir(parents=True, exist_ok=True)
    cards = []
    for r in records:
        h1 = r.get("hygiene_v1") or {}
        h2 = r.get("hygiene_v2") or {}
        n1 = len(h1.get("issues") or [])
        n2 = len(h2.get("issues") or [])
        cards.append(
            {
                "ref_id": r["ref_id"],
                "model_key": r.get("model_key", model_key),
                "status": r.get("status", "OK"),
                "selected_version": r.get("selected_version", "v2"),
                "error_reason": r.get("error_reason", ""),
                "size": f"{r['target_size'][0]}x{r['target_size'][1]}",
                "tok_v1": r.get("token_count_v1", 0),
                "tok_v2": r.get("token_count_v2", 0),
                "hyg": f"v1:{n1} -> v2:{n2}",
                "sec": round(float(r.get("gen_time_s", 0.0)), 1),
                "ref_uri": _img_data_uri(r.get("ref_path", "")),
                "v1_uri": _img_data_uri(r.get("v1_png", "")),
                "v1_ov_uri": _img_data_uri(r.get("v1_overlay", "")),
                "v2_uri": _img_data_uri(r.get("v2_png", "")),
                "v2_ov_uri": _img_data_uri(r.get("v2_overlay", "")),
                "critique": r.get("critique_v1", ""),
                "html_v2": r.get("html_v2") or r.get("html_v1") or "",
                "plan_v2": r.get("design_plan_v2_raw") or r.get("design_plan_v1_raw") or "",
            }
        )

    payload = json.dumps(cards, ensure_ascii=False)
    html = f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Athena Master Study — {html_lib.escape(model_key)}</title>
<style>
  :root {{ --bg:#0b1120; --card:#111827; --border:#243044; --text:#f1f5f9; --muted:#94a3b8; --accent:#38bdf8; --ok:#22c55e; --bad:#ef4444; --gold:#f59e0b; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; font-family:system-ui,-apple-system,sans-serif; background:var(--bg); color:var(--text); }}
  header {{ position:sticky; top:0; z-index:20; background:rgba(11,17,32,.95); border-bottom:1px solid var(--border); padding:14px 20px; display:flex; justify-content:space-between; align-items:center; flex-wrap:wrap; gap:10px; }}
  h1 {{ margin:0; font-size:17px; }}
  .sub {{ font-size:12px; color:var(--muted); }}
  button {{ background:#1e293b; color:var(--text); border:1px solid var(--border); border-radius:6px; padding:6px 10px; cursor:pointer; font-size:12px; font-weight:600; }}
  button.primary {{ background:#0284c7; border-color:#0284c7; }}
  button.active {{ border-color:var(--accent); background:#0c4a6e; }}
  main {{ padding:18px 20px 60px; display:flex; flex-direction:column; gap:16px; }}
  .card {{ background:var(--card); border:2px solid var(--border); border-radius:10px; overflow:hidden; }}
  .card.state-keep_v2, .card.state-keep_v1 {{ border-color:var(--ok); }}
  .card.state-gold {{ border-color:var(--gold); }}
  .card.state-reject {{ border-color:var(--bad); opacity:.78; }}
  .trio {{ display:grid; grid-template-columns:repeat(3,1fr); gap:4px; background:#020617; padding:6px; }}
  .pane {{ display:flex; flex-direction:column; gap:4px; }}
  .pane span {{ font-size:11px; color:var(--muted); text-align:center; }}
  .pane img {{ width:100%; height:290px; object-fit:contain; background:#fff; border-radius:4px; }}
  .meta {{ padding:10px 14px; display:flex; flex-wrap:wrap; gap:6px; align-items:center; justify-content:space-between; }}
  .badges {{ display:flex; gap:6px; flex-wrap:wrap; }}
  .badge {{ font-size:11px; padding:2px 8px; border-radius:999px; background:#1e293b; color:#e2e8f0; }}
  .actions {{ display:flex; gap:6px; flex-wrap:wrap; padding:0 14px 12px; }}
  details {{ margin:0 14px 12px; background:#020617; border:1px solid var(--border); border-radius:8px; padding:8px 10px; }}
  summary {{ cursor:pointer; font-size:12px; font-weight:600; color:var(--accent); }}
  pre {{ margin:8px 0 0; font-size:11px; overflow:auto; max-height:280px; color:#cbd5e1; white-space:pre-wrap; }}
</style>
</head>
<body>
<header>
  <div>
    <h1>Athena Master Study — {html_lib.escape(model_key)} ({len(cards)} designs)</h1>
    <div class="sub">Keys: A=Keep v2 | 1=Keep v1 | G=Gold SFT | R=Reject | ←/→ Focus</div>
  </div>
  <div style="display:flex;gap:8px;align-items:center;">
    <button id="ov-btn" onclick="toggleOverlay()">Toggle DOM Box Overlay</button>
    <button class="primary" onclick="downloadDecisions()">Download human_decisions_master_study.json</button>
  </div>
</header>
<main id="root"></main>
<script>
const ITEMS = {payload};
let showOv = false;
let decisions = {{}};
let focusIdx = 0;

function toggleOverlay() {{ showOv = !showOv; document.getElementById('ov-btn').classList.toggle('active', showOv); render(); }}
function setDec(id, val) {{ decisions[id] = decisions[id] === val ? '' : val; render(); }}
function downloadDecisions() {{
  const blob = new Blob([JSON.stringify({{ model_key: {json.dumps(model_key)}, decisions }}, null, 2)], {{ type: 'application/json' }});
  const a = document.createElement('a'); a.href = URL.createObjectURL(blob); a.download = 'human_decisions_master_study.json'; a.click();
}}
function render() {{
  document.getElementById('root').innerHTML = ITEMS.map((it, i) => {{
    const d = decisions[it.ref_id] || '';
    const v1 = showOv && it.v1_ov_uri ? it.v1_ov_uri : it.v1_uri;
    const v2 = showOv && it.v2_ov_uri ? it.v2_ov_uri : it.v2_uri;
    const imgOrMsg = (uri, label) => uri
      ? `<img src="${{uri}}" />`
      : `<div style="height:290px;background:#020617;border:1px dashed #ef4444;border-radius:4px;display:flex;align-items:center;justify-content:center;padding:12px;text-align:center;color:#fca5a5;font-size:12px;">${{label}}: ${{escapeHtml(it.status)}} ${{escapeHtml(it.error_reason || 'No render')}}</div>`;
    const stColor = it.status === 'OK' ? 'background:#166534;color:#dcfce7;' : 'background:#7f1d1d;color:#fecaca;';
    return `<div class="card ${{d ? 'state-'+d : ''}}" onclick="focusIdx=${{i}}">
      <div class="trio">
        <div class="pane"><span>Reference</span>${{imgOrMsg(it.ref_uri, 'Reference')}}</div>
        <div class="pane"><span>Turn 1 (v1)</span>${{imgOrMsg(v1, 'v1')}}</div>
        <div class="pane"><span>Turn 2 (v2)</span>${{imgOrMsg(v2, 'v2')}}</div>
      </div>
      <div class="meta">
        <div class="badges">
          <span class="badge" style="${{stColor}}">${{escapeHtml(it.status)}} (${{escapeHtml(it.selected_version)}})</span>
          <span class="badge">${{it.ref_id}}</span>
          <span class="badge">${{it.model_key}}</span>
          <span class="badge">${{it.size}}</span>
          <span class="badge">${{it.tok_v1}}→${{it.tok_v2}} tok</span>
          <span class="badge">${{it.hyg}}</span>
          <span class="badge">${{it.sec}}s</span>
        </div>
        ${{it.error_reason ? `<div class="sub" style="color:#fca5a5;">${{escapeHtml(it.error_reason)}}</div>` : ''}}
      </div>
      <div class="actions">
        <button class="${{d==='keep_v2'?'active':''}}" onclick="event.stopPropagation();setDec('${{it.ref_id}}','keep_v2')">A: Keep v2</button>
        <button class="${{d==='keep_v1'?'active':''}}" onclick="event.stopPropagation();setDec('${{it.ref_id}}','keep_v1')">1: Keep v1</button>
        <button class="${{d==='gold'?'active':''}}" onclick="event.stopPropagation();setDec('${{it.ref_id}}','gold')">G: Gold SFT</button>
        <button class="${{d==='reject'?'active':''}}" onclick="event.stopPropagation();setDec('${{it.ref_id}}','reject')">R: Reject</button>
      </div>
      <details><summary>Critique &amp; Design Plan</summary><pre>${{escapeHtml(it.critique + "\\n\\n" + it.plan_v2)}}</pre></details>
      <details><summary>View HTML (v2)</summary><pre>${{escapeHtml(it.html_v2)}}</pre></details>
    </div>`;
  }}).join('');
}}
function escapeHtml(s) {{ return String(s||'').replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;'); }}
document.addEventListener('keydown', (e) => {{
  const it = ITEMS[focusIdx]; if (!it) return;
  const k = e.key.toLowerCase();
  if (k==='arrowright') focusIdx = Math.min(ITEMS.length-1, focusIdx+1);
  else if (k==='arrowleft') focusIdx = Math.max(0, focusIdx-1);
  else if (k==='a') setDec(it.ref_id, 'keep_v2');
  else if (k==='1') setDec(it.ref_id, 'keep_v1');
  else if (k==='g') setDec(it.ref_id, 'gold');
  else if (k==='r') setDec(it.ref_id, 'reject');
}});
render();
</script>
</body>
</html>"""
    out_path.write_text(html, encoding="utf-8")
    return out_path


def write_bakeoff_html(
    model_keys: list[str],
    records_by_model: dict[str, list[dict[str, Any]]],
    summary_stats: dict[str, dict[str, Any]],
    out_path: Path,
) -> Path:
    """Generate `reviews/bakeoff_<ts>.html`: `[Ref | model1 (v2) | model2 (v2) | model3 (v2)]`."""
    out_path.parent.mkdir(parents=True, exist_ok=True)
    ref_ids: list[str] = []
    by_model_ref: dict[str, dict[str, dict[str, Any]]] = {}
    for mk in model_keys:
        m: dict[str, dict[str, Any]] = {}
        for r in records_by_model.get(mk, []):
            rid = r["ref_id"]
            m[rid] = r
            if rid not in ref_ids:
                ref_ids.append(rid)
        by_model_ref[mk] = m

    rows = []
    for rid in ref_ids:
        ref_path = ""
        cols = []
        for mk in model_keys:
            rec = by_model_ref[mk].get(rid)
            if rec:
                if not ref_path:
                    ref_path = rec.get("ref_path", "")
                n2 = len((rec.get("hygiene_v2") or {}).get("issues") or [])
                cols.append(
                    {
                        "model_key": mk,
                        "img": _img_data_uri(rec.get("v2_png") or rec.get("v1_png") or ""),
                        "sec": round(float(rec.get("gen_time_s", 0.0)), 1),
                        "tok": rec.get("token_count_v2") or rec.get("token_count_v1") or 0,
                        "defects": len(((rec.get("hygiene_v2") if rec.get("v2_png") else rec.get("hygiene_v1")) or {}).get("issues") or []),
                    }
                )
            else:
                cols.append({"model_key": mk, "img": "", "sec": 0, "tok": 0, "defects": -1})
        rows.append({"ref_id": rid, "ref_uri": _img_data_uri(ref_path), "cols": cols})

    summary_rows_html = "".join(
        f"<tr><td>{html_lib.escape(mk)}</td>"
        f"<td>{summary_stats.get(mk, {}).get('count', 0)}</td>"
        f"<td>{summary_stats.get(mk, {}).get('avg_sec_per_design', 0)}s</td>"
        f"<td>{summary_stats.get(mk, {}).get('clean_v2_count', 0)}</td>"
        f"<td>{summary_stats.get(mk, {}).get('smoke_prefill_tok_s', 0)} / {summary_stats.get(mk, {}).get('smoke_decode_tok_s', 0)}</td></tr>"
        for mk in model_keys
    )

    payload = json.dumps(rows, ensure_ascii=False)
    html = f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Athena Master Study — Multi-Model Bake-Off</title>
<style>
  body {{ margin:0; font-family:system-ui,-apple-system,sans-serif; background:#0b1120; color:#f1f5f9; }}
  header {{ padding:16px 22px; background:#111827; border-bottom:1px solid #243044; display:flex; justify-content:space-between; align-items:center; }}
  table {{ width:calc(100% - 44px); margin:16px 22px; border-collapse:collapse; font-size:13px; background:#111827; }}
  th, td {{ border:1px solid #243044; padding:8px 12px; text-align:left; }}
  main {{ padding:8px 22px 60px; display:flex; flex-direction:column; gap:16px; }}
  .row {{ background:#111827; border:1px solid #243044; border-radius:10px; padding:10px; }}
  .grid {{ display:grid; grid-template-columns:repeat({len(model_keys) + 1}, 1fr); gap:8px; }}
  .cell {{ display:flex; flex-direction:column; gap:4px; }}
  .cell img {{ width:100%; height:260px; object-fit:contain; background:#fff; border-radius:6px; }}
  .cell button {{ background:#1e293b; color:#e2e8f0; border:1px solid #334155; border-radius:6px; padding:5px; cursor:pointer; font-size:11px; font-weight:600; }}
  .cell button.win {{ background:#166534; border-color:#22c55e; color:#fff; }}
  .primary {{ background:#0284c7; color:#fff; border:none; border-radius:6px; padding:8px 14px; font-weight:600; cursor:pointer; }}
</style>
</head>
<body>
<header>
  <div><strong>Athena Master Study — Multi-Model Bake-Off</strong> ({len(rows)} refs × {len(model_keys)} models)</div>
  <button class="primary" onclick="downloadWinners()">Download bakeoff_winners.json</button>
</header>
<table>
  <thead><tr><th>Model</th><th>Designs</th><th>Avg sec / 2-turn</th><th>Clean v2 (0 defects)</th><th>Smoke prefill / decode tok/s</th></tr></thead>
  <tbody>{summary_rows_html}</tbody>
</table>
<main id="root"></main>
<script>
const ROWS = {payload};
const winners = {{}};
function pick(rid, mk) {{ winners[rid] = mk; render(); }}
function downloadWinners() {{
  const blob = new Blob([JSON.stringify({{ winners }}, null, 2)], {{ type: 'application/json' }});
  const a = document.createElement('a'); a.href = URL.createObjectURL(blob); a.download = 'bakeoff_winners.json'; a.click();
}}
function render() {{
  document.getElementById('root').innerHTML = ROWS.map(r => `
    <div class="row">
      <div style="font-size:12px;color:#94a3b8;margin-bottom:6px;"><strong>${{r.ref_id}}</strong></div>
      <div class="grid">
        <div class="cell"><span style="font-size:11px;color:#94a3b8;">Reference</span><img src="${{r.ref_uri}}" /></div>
        ${{r.cols.map(c => `<div class="cell">
          <span style="font-size:11px;color:#cbd5e1;">${{c.model_key}} · ${{c.sec}}s · ${{c.tok}} tok · ${{c.defects}} def</span>
          ${{c.img ? `<img src="${{c.img}}" />` : `<div style="height:260px;background:#020617;border-radius:6px;display:flex;align-items:center;justify-content:center;color:#64748b;">No render</div>`}}
          <button class="${{winners[r.ref_id]===c.model_key?'win':''}}" onclick="pick('${{r.ref_id}}','${{c.model_key}}')">Pick Winner</button>
        </div>`).join('')}}
      </div>
    </div>
  `).join('');
}}
render();
</script>
</body>
</html>"""
    out_path.write_text(html, encoding="utf-8")
    return out_path
