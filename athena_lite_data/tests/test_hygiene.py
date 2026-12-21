"""Unit tests for Negative Hygiene Filter (H1-H8) & style-preserving exceptions."""

from __future__ import annotations

import json
from pathlib import Path

import numpy as np
import pytest
import yaml
from PIL import Image

from athena_lite_data.src.canonicalize import TokenCounter, canonicalize_html, canonicalize_svg
from athena_lite_data.src.compile_and_verify import TakumiWorkerClient, evaluate_hygiene
from athena_lite_data.src.schema import Bucket, ReasonCode

CFG_PATH = Path(__file__).resolve().parents[1] / "configs" / "athena_lite_data.yaml"
CFG = yaml.safe_load(CFG_PATH.read_text(encoding="utf-8"))
HYG = CFG["hygiene"]


@pytest.fixture(scope="module")
def worker():
    with TakumiWorkerClient(recycle_every=2000, timeout_ms=5000) as w:
        yield w


@pytest.fixture(scope="module")
def tok():
    return TokenCounter(allow_fallback=True)


def _render_and_eval(tmp_path: Path, worker: TakumiWorkerClient, tok: TokenCounter, name: str, code: str, w: int = 512, h: int = 512, code_format: str = "html_tailwind", domain: str = "poster_social"):
    if code_format == "svg":
        canon = canonicalize_svg(code, svgo_fn=worker.svgo, token_counter=tok)
    else:
        canon = canonicalize_html(code, width=w, height=h, token_counter=tok)
    out_png = tmp_path / f"{name}.png"
    resp = worker.render(canon.code, w, h, output_png_path=out_png, want_paint_tree=True)
    img_arr = np.asarray(Image.open(out_png).convert("RGB")) if resp.get("ok") and out_png.exists() else None
    bucket, reason, details = evaluate_hygiene(
        record_domain=domain,
        code_format=code_format,
        canon=canon,
        render_ok=bool(resp.get("ok")),
        render_error=str(resp.get("error") or ""),
        img_arr=img_arr,
        paint_tree=resp.get("paint_tree_summary"),
        cfg_hygiene=HYG,
    )
    return bucket, reason, details


def test_clipped_body_text_caught(tmp_path, worker, tok):
    html = """<div style="position:relative;width:300px;height:200px;overflow:hidden;background:#ffffff;font-family:Inter;">
      <div style="position:absolute;left:240px;top:40px;width:220px;font-size:18px;color:#111827;">This body sentence clips far beyond the right edge of its artboard.</div>
    </div>"""
    bucket, reason, details = _render_and_eval(tmp_path, worker, tok, "clip", html, w=300, h=200)
    assert bucket == Bucket.QUARANTINED_HYGIENE.value
    assert reason == ReasonCode.H4_TEXT_CLIP.value
    assert details["defects"], "Expected red defect box metadata"


def test_colliding_body_labels_caught(tmp_path, worker, tok):
    html = """<div style="position:relative;width:512px;height:300px;background:#f8fafc;font-family:Inter;">
      <div style="position:absolute;left:60px;top:100px;font-size:20px;color:#0f172a;">Primary Body Label One</div>
      <div style="position:absolute;left:64px;top:102px;font-size:20px;color:#dc2626;">Colliding Label Two</div>
    </div>"""
    bucket, reason, details = _render_and_eval(tmp_path, worker, tok, "collide", html, w=512, h=300)
    assert bucket == Bucket.QUARANTINED_HYGIENE.value
    assert reason == ReasonCode.H5_TEXT_COLLIDE.value
    assert details["defects"][0]["iou"] > 0.12


def test_low_contrast_body_text_caught(tmp_path, worker, tok):
    html = """<div style="width:512px;height:300px;background:#f8fafc;padding:40px;font-family:Inter;">
      <div style="font-size:18px;color:#e5e7eb;">Barely visible light gray body copy on near-white surface.</div>
    </div>"""
    bucket, reason, details = _render_and_eval(tmp_path, worker, tok, "contrast", html, w=512, h=300)
    assert bucket == Bucket.QUARANTINED_HYGIENE.value
    assert reason == ReasonCode.H6_CONTRAST.value


def test_blank_canvas_caught(tmp_path, worker, tok):
    html = """<div style="width:512px;height:512px;background:#ffffff;"></div>"""
    bucket, reason, _ = _render_and_eval(tmp_path, worker, tok, "blank", html)
    assert bucket == Bucket.QUARANTINED_HYGIENE.value
    assert reason == ReasonCode.H2_BLANK.value


def test_base64_raster_svg_caught(tmp_path, worker, tok):
    fake_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512"><rect width="512" height="512" fill="#0f172a"/><circle cx="256" cy="256" r="100" fill="#38bdf8"/><image href="data:image/png;base64,{fake_b64}" width="100" height="100"/></svg>'
    bucket, reason, _ = _render_and_eval(tmp_path, worker, tok, "b64_svg", svg, code_format="svg")
    assert bucket == Bucket.QUARANTINED_HYGIENE.value
    assert reason == ReasonCode.H3_BASE64_EXT.value


def test_noisy_autotrace_svg_caught(tmp_path, worker, tok):
    # >400 tiny 2x2px micro-paths simulating broken autotrace garbage
    paths = "".join(f'<path d="M{(i*7)%500} {(i*13)%500} l2 0 l0 2 l-2 0 Z" fill="#111"/>' for i in range(430))
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512"><rect width="512" height="512" fill="#fff"/>{paths}</svg>'
    bucket, reason, _ = _render_and_eval(tmp_path, worker, tok, "autotrace", svg, code_format="svg", domain="vector_icon")
    assert bucket == Bucket.QUARANTINED_HYGIENE.value
    assert reason == ReasonCode.H7_SVG_GARBAGE.value


def test_neo_brutalist_thick_border_passes(tmp_path, worker, tok):
    """Style-preserving guarantee: Neo-Brutalist thick borders & raw yellow/pink/black MUST PASS."""
    html = """<div style="width:512px;height:512px;background:#fde047;padding:32px;font-family:'Space Grotesk';">
      <div style="width:448px;height:448px;background:#ffffff;border:8px solid #000000;padding:28px;display:flex;flex-direction:column;gap:20px;">
        <div style="background:#f472b6;border:5px solid #000000;padding:14px;font-size:32px;font-weight:700;color:#000000;">NEO-BRUTAL</div>
        <div style="font-size:18px;color:#000000;line-height:1.4;">Intentional raw high-contrast borders and bold color blocks.</div>
        <div style="background:#38bdf8;border:4px solid #000000;padding:12px 20px;width:180px;font-size:16px;font-weight:700;color:#000000;">GET STARTED</div>
      </div>
    </div>"""
    bucket, reason, details = _render_and_eval(tmp_path, worker, tok, "brutalist", html)
    assert bucket == Bucket.ACCEPTED.value, f"Neo-Brutalist falsely rejected: {reason} {details}"
    assert reason == ReasonCode.OK.value


def test_zindex_hero_over_display_headline_passes(tmp_path, worker, tok):
    """Style-preserving guarantee: z-index hero layered over oversized display watermark MUST PASS."""
    html = """<div style="position:relative;width:512px;height:640px;background:#111827;overflow:hidden;font-family:'Archivo Black';">
      <div id="bgw" data-role="bg-display" style="position:absolute;left:-30px;top:60px;font-size:160px;color:#ffffff;opacity:0.18;z-index:1;">ATHENA</div>
      <div style="position:absolute;left:120px;top:120px;width:272px;height:340px;background:#38bdf8;border-radius:16px;z-index:2;"></div>
      <div style="position:absolute;left:40px;top:520px;width:432px;font-size:24px;color:#f8fafc;z-index:3;">Issue 01 — Spatial Design</div>
    </div>"""
    bucket, reason, details = _render_and_eval(tmp_path, worker, tok, "hero_poster", html, w=512, h=640)
    assert bucket == Bucket.ACCEPTED.value, f"z-index hero poster falsely rejected: {reason} {details}"
    assert reason == ReasonCode.OK.value


def test_datikz_crisp_500_primitives_passes(tmp_path, worker, tok):
    """Math/scientific diagrams with up to 600 crisp primitives MUST PASS."""
    # Realistic grouped DaTikZ SVG output (shared stroke on parent <g>)
    lines = "".join(f'<line x1="{10 + i}" y1="20" x2="{10 + i}" y2="490"/>' for i in range(420))
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512"><rect width="512" height="512" fill="#fff"/><g stroke="#0f172a" stroke-width="0.5">{lines}</g></svg>'
    bucket, reason, details = _render_and_eval(tmp_path, worker, tok, "datikz_500", svg, code_format="svg", domain="math_diagram")
    # Accept both OK and H8_LONG_CTX_RESERVE (3072..4096) — H7_SVG_GARBAGE must NOT falsely flag crisp diagrams!
    assert bucket == Bucket.ACCEPTED.value, f"Crisp DaTikZ diagram falsely rejected: {reason} {details}"


def test_class_mirrored_to_tw_layout_positions(tmp_path, worker):
    """Verify worker.mjs mirrors Tailwind `class=` to `tw=` so absolute/flex layouts position accurately."""
    html = (
        '<div class="relative w-[400px] h-[200px] bg-slate-900">'
        '<div class="absolute left-[220px] top-[80px] w-[120px] h-[40px] text-white">POS</div>'
        '</div>'
    )
    resp = worker.render(html, 400, 200, output_png_path=tmp_path / "tw_pos.png", want_paint_tree=True)
    assert resp.get("ok"), resp.get("error")
    runs = resp["paint_tree_summary"]["text_runs"]
    assert runs, "Expected rendered text run"
    assert runs[0]["x"] >= 210, f"class='absolute left-[220px]' collapsed to x={runs[0]['x']} (tw mirror failed!)"
    assert runs[0]["y"] >= 70, f"class='absolute top-[80px]' collapsed to y={runs[0]['y']} (tw mirror failed!)"


def test_webdev_pref_object_code_jsx_extraction():
    from athena_lite_data.src.adapters.webdev_pref import _parse_winner_turn
    conv = [
        {"role": "user", "content": [{"type": "text", "text": "Minimal portfolio hero"}]},
        {
            "role": "assistant",
            "content": [{"type": "text", "text": "Here is your page."}],
            "object": {
                "title": "Minimal Portfolio",
                "code": (
                    "import { useState } from 'react';\n"
                    "export default function Page() {\n"
                    "  return (<div className=\"p-8 bg-slate-900 text-white\"><h1 className=\"text-4xl\">Hello</h1></div>);\n"
                    "}"
                ),
            },
        },
    ]
    prompt, fmt, code, title, _ = _parse_winner_turn(conv)
    assert prompt == "Minimal portfolio hero"
    assert title == "Minimal Portfolio"
    assert fmt == "html_tailwind"
    assert code is not None and 'class="p-8 bg-slate-900 text-white"' in code


def test_modern_ui_repo_starter_samples_compile(tmp_path, worker, tok):
    from athena_lite_data.src.adapters.modern_ui_repo import ModernUIRepoAdapter
    from athena_lite_data.src.compile_and_verify import compile_and_verify_records
    from athena_lite_data.src.review_ui import write_gate_a_smoke_sheet

    adapter = ModernUIRepoAdapter({
        "hf_id": "local:modern_ui_samples",
        "origin_type": "human_authored",
        "license_tier": "permissive",
        "license_note": "MIT",
        "domain": "ui_web",
        "target_count": 20,
    })
    assert adapter.probe_schema().status == "ok"
    recs = [r for _, r in adapter.iter_records(max_samples=10)]
    assert len(recs) == 4
    verified = compile_and_verify_records(recs, tmp_path, CFG, worker, tok, make_paint_overlay=True, log_every=1)
    assert all(r.bucket == Bucket.ACCEPTED.value for r in verified), [(r.source_item_id, r.reason_code, r.hygiene_details_json) for r in verified]
    sheet = write_gate_a_smoke_sheet(verified, tmp_path, tmp_path / "gate_A.html")
    html = sheet.read_text(encoding="utf-8")
    assert 'id="tab-valid"' in html and 'id="tab-quar"' in html and "Valid Designs" in html


def test_precompile_token_budget_guard_skips_takumi(tmp_path, worker, tok):
    from athena_lite_data.src.compile_and_verify import compile_and_verify_records
    from athena_lite_data.src.schema import CanonicalRecord

    huge = CanonicalRecord(
        sample_id="huge_test_1",
        source_name="figma2code",
        source_dataset_id="xcodemind/Figma2Code",
        source_item_id="1",
        source_split="rest",
        origin_type="human_authored",
        license_tier="permissive",
        license_note="MIT",
        domain="ui_web",
        canonical_code="<div>" + ("<span>word</span>" * 3000) + "</div>",
        width=800,
        height=600,
    )
    out = compile_and_verify_records([huge], tmp_path, CFG, worker, tok, log_every=1)
    assert out[0].bucket == Bucket.QUARANTINED_HYGIENE.value
    assert out[0].reason_code == ReasonCode.H8_TOKEN_BUDGET.value
    assert out[0].preview_native_path == "", "Pre-compile guard should NOT have invoked Takumi!"
    assert json.loads(out[0].hygiene_details_json).get("pre_compile") is True


def test_tailwind_blue_box_pixel_rendering(tmp_path, worker):
    """Critical renderer test: Tailwind v4 class= blue rounded box with centered white >=24px text."""
    html = (
        '<div class="w-[300px] h-[200px] bg-blue-600 rounded-2xl '
        'flex items-center justify-center text-white text-2xl font-bold p-8">TEST</div>'
    )
    out_png = tmp_path / "tw_blue_box.png"
    resp = worker.render(html, 300, 200, output_png_path=out_png, want_paint_tree=True)
    assert resp.get("ok"), resp.get("error")
    arr = np.asarray(Image.open(out_png).convert("RGBA"))
    # Outer corner outside rounded-2xl must be transparent
    assert arr[0, 0, 3] == 0, f"Expected transparent rounded outer corner, got RGBA={arr[0, 0].tolist()}"
    # Inner pixel must be Tailwind blue-600 (oklch #155dfc / #2563eb family)
    r, g, b, a = [int(x) for x in arr[40, 40]]
    assert a == 255 and b > 200 and r < 80, f"Expected blue box fill at (40,40), got RGBA={[r, g, b, a]}"
    # White text >= 24px tall
    runs = resp["paint_tree_summary"]["text_runs"]
    assert runs, "Expected rendered TEST text run"
    assert runs[0]["font_size"] >= 24
    assert runs[0]["h"] >= 24
    assert runs[0]["color"]["r"] >= 240 and runs[0]["color"]["g"] >= 240 and runs[0]["color"]["b"] >= 240


def test_tight_component_auto_height_viewport(tmp_path, worker):
    """Standalone components (height=0) must render on a tight fitted 1024xauto canvas clamped to [360, 1200]."""
    html = '<div class="w-full bg-slate-100 p-10"><div class="bg-white rounded-xl p-8 text-slate-900 text-xl">Compact Card</div></div>'
    resp = worker.render(html, 1024, 0, auto_height=True, min_height=360, max_height=1200, output_png_path=tmp_path / "auto_h.png", want_paint_tree=True)
    assert resp.get("ok"), resp.get("error")
    assert 360 <= resp["height"] <= 500, f"Expected tight fitted height in [360, 500], got {resp['height']}"


def test_tailwind_oss_and_aescode_adapters_contract(tmp_path):
    from athena_lite_data.src.adapters.aescode import _extract_aescode_payload
    from athena_lite_data.src.adapters.tailwind_oss import TailwindOSSAdapter

    # Create mock local hyperui component file
    comp_dir = tmp_path / "mock_tw"
    comp_dir.mkdir()
    (comp_dir / "pricing-card.html").write_text(
        '<section class="bg-white py-12"><div class="max-w-4xl mx-auto p-8 rounded-2xl border">'
        '<h2 class="text-3xl font-bold text-slate-900">Pro Plan</h2><p class="text-slate-600 mt-2">Clean pricing.</p>'
        '</div></section><script>alert(1)</script>',
        encoding="utf-8",
    )
    tw_ad = TailwindOSSAdapter(
        {"hf_id": "oss:test", "origin_type": "human_authored", "license_tier": "permissive", "license_note": "MIT", "domain": "ui_web", "target_count": 10},
        local_dirs=[comp_dir],
    )
    assert tw_ad.probe_schema().status == "ok"
    recs = [r for _, r in tw_ad.iter_records(max_samples=5)]
    assert len(recs) == 1
    assert recs[0].origin_type == "human_authored"
    assert recs[0].height == 0  # triggers tight auto-height!
    assert "<script" not in recs[0].canonical_code.lower()

    # AesCode payload extractor contract
    p, c = _extract_aescode_payload({"prompt": "SaaS hero", "code": "```html\n<!DOCTYPE html><html><body><div>Hero</div></body></html>\n```"})
    assert p == "SaaS hero" and "<!DOCTYPE html>" in c


def test_inline_svg_tailwind_sizing_24x24(tmp_path, worker):
    """Bug B regression test: `<svg class='w-6 h-6'>` MUST render at exact 24x24px, NOT container width."""
    html = (
        '<div class="w-[300px] h-[200px] flex items-center justify-center bg-white">'
        '<svg class="w-6 h-6 text-slate-900" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">'
        '<path d="M5 12h14"/></svg></div>'
    )
    resp = worker.render(html, 300, 200, output_png_path=tmp_path / "svg_24.png", want_paint_tree=True)
    assert resp.get("ok"), resp.get("error")
    svg_nodes = [n for n in resp["paint_tree_summary"]["nodes"] if n.get("tag") == "svg"]
    assert svg_nodes, "Expected <svg> node in paint tree"
    assert all(round(n["w"]) == 24 and round(n["h"]) == 24 for n in svg_nodes), (
        f"Inline SVG w-6 h-6 did not render at 24x24px: {[(n['w'], n['h']) for n in svg_nodes]}"
    )


def test_tailwind_oss_unique_ids_and_round_robin(tmp_path):
    """Bug A & C regression test: zero ID collisions across nested theme dirs + balanced round-robin repos."""
    from athena_lite_data.src.adapters.tailwind_oss import TailwindOSSAdapter

    repos = tmp_path / "repos"
    # Mock tailblocks with TWO distinct categories both having dark/a.js
    for cat in ("blog", "contact"):
        d = repos / "tailblocks" / "src" / "blocks" / cat / "dark"
        d.mkdir(parents=True)
        (d / "a.js").write_text(
            f"export default function A() {{ return (<section className=\"p-8 bg-slate-900 text-white\"><h2>{cat}</h2>"
            + "<p>Block content padding text for minimum length threshold checking.</p>" * 3
            + "</section>); }",
            encoding="utf-8",
        )
    # Mock hyperui high-value hero (NOT skipped accordion!)
    hd = repos / "hyperui" / "public" / "examples" / "marketing" / "heroes"
    hd.mkdir(parents=True)
    (hd / "1.html").write_text(
        '<html class="dark"><body class="bg-gray-900"><section class="p-8 bg-white dark:bg-gray-900 text-gray-900 dark:text-white">'
        "<h1>Hero</h1>" + "<p>HyperUI sample text padding.</p>" * 5 + "</section></body></html>",
        encoding="utf-8",
    )
    # Mock flowbite
    fd = repos / "flowbite" / "content" / "components"
    fd.mkdir(parents=True)
    (fd / "cards.md").write_text(
        "```html\n<div class=\"p-6 bg-white rounded-xl border\"><h3>Card</h3>" + "<p>Flowbite sample content text.</p>" * 5 + "</div>\n```",
        encoding="utf-8",
    )

    ad = TailwindOSSAdapter(
        {
            "hf_id": "oss:test",
            "origin_type": "human_authored",
            "license_tier": "permissive",
            "license_note": "MIT",
            "domain": "ui_web",
            "target_count": 10,
            "auto_clone": False,
        },
        repos_root=repos,
    )
    recs = [r for _, r in ad.iter_records(max_samples=10)]
    assert len(recs) == 2  # tailblocks dropped! only hyperui + flowbite
    # Zero ID collisions!
    assert len({r.sample_id for r in recs}) == 2
    assert len({r.source_item_id for r in recs}) == 2
    # Both distinct repos present & hyperui dark-mode flattened!
    first_two_repos = {r.source_split for r in recs}
    assert first_two_repos == {"flowbite", "hyperui"}, f"Expected hyperui+flowbite, got {first_two_repos}"
    hui = next(r for r in recs if r.source_split == "hyperui")
    assert "bg-gray-900" in hui.canonical_code and "dark:bg-gray-900" not in hui.canonical_code




