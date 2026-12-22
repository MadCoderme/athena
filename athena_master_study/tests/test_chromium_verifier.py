"""Unit tests for Playwright Chromium DOM verifier and Pure Semantic HTML output parser."""

from __future__ import annotations

from pathlib import Path

from athena_master_study.src.chromium_renderer import ChromiumRenderer
from athena_master_study.src.parse_output import parse_master_study_response

CLEAN_HTML = """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<style>
  :root {
    --bg: #0f172a;
    --surface: #1e293b;
    --ink: #f8fafc;
    --muted: #cbd5e1;
    --accent: #e63946;
    --font-display: 'Space Grotesk', sans-serif;
    --font-body: 'Inter', sans-serif;
  }
  * { box-sizing: border-box; }
  html, body { margin: 0; padding: 0; background: var(--bg); }
  .artboard {
    width: 640px; height: 360px; position: relative; overflow: hidden;
    display: grid; grid-template-columns: 1.2fr 0.8fr; gap: 24px; padding: 40px;
    background: radial-gradient(circle at 85% 20%, rgba(230,57,70,0.28), transparent 55%), var(--bg);
    color: var(--ink); font-family: var(--font-body);
  }
  .grain {
    position: absolute; inset: 0; pointer-events: none; mix-blend-mode: overlay; opacity: 0.25;
  }
  .eyebrow {
    font-size: 12px; letter-spacing: 0.14em; text-transform: uppercase;
    color: var(--muted); margin: 0 0 12px;
  }
  h1 {
    font-family: var(--font-display); font-size: 40px; line-height: 1.05;
    margin: 0 0 14px; color: var(--ink);
  }
  p { font-size: 15px; line-height: 1.5; color: var(--muted); margin: 0 0 22px; }
  .cta {
    display: inline-block; padding: 10px 18px; border-radius: 999px;
    background: var(--accent); color: #ffffff; font-size: 14px; font-weight: 600;
  }
  .visual {
    background: var(--surface); border-radius: 16px; display: flex;
    align-items: center; justify-content: center; border: 1px solid rgba(255,255,255,0.08);
  }
</style>
</head>
<body>
  <main class="artboard">
    <svg class="grain" viewBox="0 0 200 200" width="640" height="360" xmlns="http://www.w3.org/2000/svg">
      <filter id="n"><feTurbulence type="fractalNoise" baseFrequency="0.8" numOctaves="2" /></filter>
      <rect width="100%" height="100%" filter="url(#n)" />
    </svg>
    <section>
      <div class="eyebrow">Issue 04 · Design Systems</div>
      <h1>Crafted for Precision.</h1>
      <p>Deterministic graphic layouts built with pure semantic HTML, modern CSS tokens, and bundled offline typography.</p>
      <span class="cta">Explore Archive</span>
    </section>
    <figure class="visual" style="margin:0;">
      <svg viewBox="0 0 120 120" width="120" height="120" xmlns="http://www.w3.org/2000/svg">
        <circle cx="60" cy="60" r="42" fill="#e63946" opacity="0.9" />
        <rect x="34" y="34" width="52" height="52" rx="12" fill="none" stroke="#f8fafc" stroke-width="5" />
      </svg>
    </figure>
  </main>
</body>
</html>"""


def test_clean_modern_css_svg_and_offline_fonts_pass(tmp_path: Path) -> None:
    with ChromiumRenderer() as renderer:
        res = renderer.render_and_verify(
            CLEAN_HTML,
            width=640,
            height=360,
            out_png_path=tmp_path / "clean.png",
            out_overlay_path=tmp_path / "clean_ov.png",
        )
    assert res.ok is True
    assert res.passed is True, f"Expected clean pass, got issues: {res.issues}"
    assert (tmp_path / "clean.png").exists()
    assert (tmp_path / "clean_ov.png").exists()
    loaded = {f.lower() for f in res.loaded_fonts}
    assert "inter" in loaded or "space grotesk" in loaded, f"Offline fonts not loaded: {res.loaded_fonts}"


def test_clipped_text_caught_by_range_client_rects(tmp_path: Path) -> None:
    html = """<!DOCTYPE html><html><head><style>
      html,body{margin:0;}
      .artboard{width:400px;height:200px;position:relative;overflow:hidden;background:#ffffff;}
      .box{width:90px;height:40px;overflow:hidden;background:#f1f5f9;font-family:'Inter',sans-serif;font-size:18px;white-space:nowrap;}
    </style></head><body><div class="artboard"><div class="box">This sentence definitely overflows way outside</div></div></body></html>"""
    with ChromiumRenderer() as renderer:
        res = renderer.render_and_verify(html, 400, 200, tmp_path / "clip.png")
    codes = {i["code"] for i in res.issues}
    assert "H4_TEXT_CLIP" in codes, f"Expected H4_TEXT_CLIP, got {res.issues}"


def test_colliding_body_text_caught(tmp_path: Path) -> None:
    html = """<!DOCTYPE html><html><head><style>
      html,body{margin:0;}
      .artboard{width:400px;height:200px;position:relative;overflow:hidden;background:#ffffff;font-family:'Inter',sans-serif;}
      p{position:absolute;left:40px;top:40px;margin:0;font-size:18px;color:#0f172a;}
    </style></head><body><div class="artboard"><p>Alpha label</p><p style="left:44px;top:42px;">Beta label</p></div></body></html>"""
    with ChromiumRenderer() as renderer:
        res = renderer.render_and_verify(html, 400, 200, tmp_path / "collide.png")
    codes = {i["code"] for i in res.issues}
    assert "H5_TEXT_COLLIDE" in codes, f"Expected H5_TEXT_COLLIDE, got {res.issues}"


def test_low_contrast_body_text_caught(tmp_path: Path) -> None:
    html = """<!DOCTYPE html><html><head><style>
      html,body{margin:0;}
      .artboard{width:400px;height:200px;position:relative;overflow:hidden;background:#ffffff;font-family:'Inter',sans-serif;}
      p{padding:40px;margin:0;font-size:16px;color:#d4d4d8;}
    </style></head><body><div class="artboard"><p>Barely visible body copy</p></div></body></html>"""
    with ChromiumRenderer() as renderer:
        res = renderer.render_and_verify(html, 400, 200, tmp_path / "contrast.png")
    codes = {i["code"] for i in res.issues}
    assert "H6_CONTRAST" in codes, f"Expected H6_CONTRAST, got {res.issues}"


def test_parser_separates_thinking_plan_and_rejects_tailwind_or_external() -> None:
    raw_ok = (
        "<think>Plan color hierarchy first.</think>\n"
        "<design_plan>\n"
        "canvas: [640, 360]\n"
        "domain: poster\n"
        "style_tags: [editorial]\n"
        "palette: { bg: '#0f172a', surface: '#1e293b', ink: '#f8fafc', accent: '#e63946' }\n"
        "fonts: { display: 'Space Grotesk', body: 'Inter' }\n"
        "composition: 'Split grid with bold display heading.'\n"
        "</design_plan>\n"
        f"```html\n{CLEAN_HTML}\n```"
    )
    parsed = parse_master_study_response(raw_ok, reasoning_content="Extra reasoning trace")
    assert parsed.parse_ok is True, parsed.static_issues
    assert "Extra reasoning trace" in parsed.thinking
    assert "Plan color hierarchy" in parsed.thinking
    assert parsed.design_plan["domain"] == "poster"
    assert "<think>" not in parsed.html

    bad_tw = (
        "<design_plan>\ncanvas: [400, 200]\n</design_plan>\n"
        "```html\n<!DOCTYPE html><html><head><style>body{margin:0;}</style></head>"
        "<body><div class='bg-slate-900 text-white flex items-center justify-between p-6 rounded-xl'>"
        "<img src='https://example.com/a.png' /></div></body></html>\n```"
    )
    parsed_bad = parse_master_study_response(bad_tw)
    assert parsed_bad.parse_ok is False
    msgs = " ".join(i["message"] for i in parsed_bad.static_issues)
    assert "external URL" in msgs
    assert "Tailwind" in msgs
