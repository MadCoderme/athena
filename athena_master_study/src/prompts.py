"""Strict Turn-1 Master Study, Turn-2 Visual-Diff Critique, and Turn-3 Repair prompts.

Enforces Pure Semantic HTML + Modern CSS (`:root` custom properties) + Inline `<svg>` only:
  - NO Tailwind CSS utility classes or CDNs
  - NO external URLs, webfont imports, `<script>`, or `data:image/` base64 blobs
  - ONLY the 15 pinned offline OFL `.woff2` font families bundled in `assets/fonts/`
  - Original domain-authentic copy (Master Study, not verbatim clone)
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Optional

DEFAULT_FONTS_MANIFEST = Path(__file__).resolve().parents[1] / "configs" / "fonts_manifest.json"


def load_pinned_font_families(manifest_path: Optional[Path] = None) -> list[str]:
    p = manifest_path or DEFAULT_FONTS_MANIFEST
    data = json.loads(p.read_text(encoding="utf-8"))
    return list(data.get("families") or [])


def format_metadata_hints(meta: Optional[dict[str, Any]]) -> str:
    if not meta:
        return ""
    lines: list[str] = []
    for key, label in [
        ("title", "Reference title"),
        ("category", "Category"),
        ("style_hint", "Style hint"),
        ("domain", "Domain"),
        ("description", "Notes / description"),
        ("alt_text", "Alt text"),
        ("notes", "Extra notes"),
    ]:
        val = str(meta.get(key) or "").strip()
        if val:
            lines.append(f"- {label}: {val[:240]}")
    tags = meta.get("tags") or []
    if isinstance(tags, str):
        tags = [t.strip() for t in tags.split(",") if t.strip()]
    if tags:
        lines.append("- Tags: " + ", ".join(str(t) for t in tags[:12]))
    return ("Reference context hints:\n" + "\n".join(lines) + "\n\n") if lines else ""


def build_multi_design_detect_prompt(max_designs: int = 8) -> str:
    """Fast pre-scan prompt asking the VLM to locate distinct standalone designs in one image."""
    return (
        f"Inspect this image carefully. It may contain EITHER a single design OR a collage/showcase "
        f"of multiple distinct designs (e.g., 2+ posters, mobile UI screens, cards, banners, or slides "
        f"arranged in a grid or side-by-side).\n\n"
        f"Identify each DISTINCT standalone graphic/UI design (up to {max_designs} max). "
        f"Do NOT split a single cohesive webpage/poster into its internal buttons or sections — "
        f"only split genuinely separate designs/screens/posters.\n\n"
        f"If there is only ONE design filling the image, return a single box `[0, 0, 1000, 1000]`.\n"
        f"Coordinates are normalized integers `[ymin, xmin, ymax, xmax]` in `0..1000`.\n\n"
        f"Return ONLY valid JSON inside a single ```json ... ``` fenced block:\n"
        f"```json\n"
        f"{{\n"
        f'  "is_multi_design": true,\n'
        f'  "designs": [\n'
        f'    {{"id": "d1", "label": "short descriptive name", "domain": "poster|ui_hero|social_card|slide|banner|infographic|illustration", "bbox": [ymin, xmin, ymax, xmax]}}\n'
        f"  ]\n"
        f"}}\n"
        f"```"
    )


def build_turn1_prompt(
    width: int,
    height: int,
    font_families: list[str],
    meta: Optional[dict[str, Any]] = None,
) -> str:
    fonts_str = ", ".join(font_families)
    ctx_block = format_metadata_hints(meta)
    return (
        f"You are a master graphic designer and front-end craftsperson executing a **Master Study** "
        f"in Pure Semantic HTML + Modern CSS + Inline `<svg>`.\n\n"
        f"{ctx_block}"
        f"Study the attached reference design closely and recreate its **layout architecture, grid rhythm, "
        f"typographic hierarchy, negative space, color harmony, surface texture, geometric framing, and artistic personality** "
        f"— while replacing any third-party brand names, logos, or copyrighted text with **fresh, domain-authentic original copy**.\n\n"
        f"## MOCKUP-UNWRAPPING & CANVAS MODE (CRITICAL!)\n"
        f"- **Mode A (Web / App UI Reference):** If the image is a website, dashboard, landing page, or app interface, "
        f"recreate the UI itself cleanly at its natural aspect ratio (default suggestion: **{width}×{height} px**).\n"
        f"- **Mode B (Graphic Design inside a Social Post / Dribbble / Behance Mockup):** If the image displays a poster, "
        f"banner, flyer, card, or social graphic *inside* a Facebook/Instagram post frame (profile header, post caption, "
        f"Like/Comment/Share buttons), phone/laptop bezel, Dribbble showcase header/footer (\"Social Media Cover\", "
        f"\"PSD Template\"), or designer watermark — **COMPLETELY IGNORE all outer mockup chrome, post captions, "
        f"Like/Comment/Share bars, showcase margins, and watermarks.** Extract and recreate **ONLY the inner graphic design "
        f"itself**, filling **100% edge-to-edge** of the artboard!\n"
        f"- **True Inner Canvas Size:** Set `canvas: [W, H]` in `<design_plan>` to the **true inner artwork aspect ratio** "
        f"(clamped so both `W` and `H` are in `[480..1440]`, e.g. `[1200, 460]` for a `2.6:1` banner or `[1080, 1080]` for a "
        f"`1:1` square post). If the reference is already full-bleed, use **`[{width}, {height}]`**.\n"
        f"- **Fidelity Rule:** Match the exact visual hierarchy, typography proportions, color palette, geometric framing, "
        f"and layout grid closely while keeping fresh original copy (never copy third-party brand names or watermarks).\n\n"
        f"## STRICT OUTPUT CONTRACT\n"
        f"1. First output a compact YAML **`<design_plan>`** block:\n"
        f"```yaml\n"
        f"<design_plan>\n"
        f"mode: A | B\n"
        f"canvas: [W, H]\n"
        f"domain: ui_hero | slide | poster | banner | social_card | infographic | illustration\n"
        f"style_tags: [e.g., swiss_minimalist, editorial_serif, neo_brutalist]\n"
        f"palette: {{ bg: \"#...\", surface: \"#...\", ink: \"#...\", accent: \"#...\" }}\n"
        f"fonts: {{ display: \"<from pinned 15>\", body: \"<from pinned 15>\" }}\n"
        f"composition: \"<1-2 concise sentences on grid, hierarchy, negative space & visual anchor>\"\n"
        f"</design_plan>\n"
        f"```\n\n"
        f"2. Then output ONE self-contained fenced HTML document (` ```html ... ``` `) starting with `<!DOCTYPE html>`:\n"
        f"- Put ALL CSS inside `<style>` in `<head>`, starting with `:root` design tokens "
        f"(`--bg`, `--surface`, `--ink`, `--muted`, `--accent`, `--font-display`, `--font-body`, radii, spacing).\n"
        f"- Use **Pure Semantic HTML** (`<header>`, `<main>`, `<section>`, `<article>`, `<nav>`, `<figure>`, `<footer>`, etc.) "
        f"with **modern CSS** (Grid, Flexbox, `clamp()`, gradients, `mix-blend-mode`, `box-shadow`, subtle SVG `feTurbulence` grain when fitting).\n"
        f"- Root container: `.artboard {{ width: 100vw; height: 100vh; position: relative; overflow: hidden; }}` "
        f"(or exact matching `Wpx × Hpx` from your `<design_plan>` `canvas`) with `html, body {{ margin: 0; padding: 0; background: var(--bg); }}`.\n"
        f"- **Fonts — STRICTLY ONLY** from these 15 pinned offline OFL families: `{fonts_str}`.\n"
        f"- Use crisp inline `<svg>` (with explicit `viewBox`, `width`, `height`) for icons, logos, geometric accents, charts, or stylized artwork.\n"
        f"- If the reference has a complex photograph/portrait, either compose a cohesive editorial/geometric CSS+SVG artwork "
        f"matching the exact palette and visual weight, OR create an intentional styled `data-slot=\"hero-art\"` visual frame — "
        f"**NEVER** draw ugly grey wireframe/mountain placeholder boxes.\n"
        f"- **FORBIDDEN:** NO Tailwind classes, NO `<script>`, NO `http://`/`https://` URLs, NO `@import`, NO `data:image/` base64 blobs, "
        f"NO copied third-party brand names/trademarks.\n"
        f"- **COMPACT CSS RULE:** Write compact single-line CSS rules (e.g. `.title{{font-size:4rem;line-height:0.9;margin:0}}` — "
        f"NO blank lines, NO redundant comments, NO unused selectors). Keep the entire `<style>` block concise (`<= 450` tokens) "
        f"so you reach `<body>` quickly, and always close `</style></head><body>...</body></html>`.\n"
        f"- Keep the full HTML+CSS concise, clean, and readable (`<= 3,500` tokens).\n"
        f"- Ensure high body text readability (WCAG contrast >= 3.0:1), zero clipped text, and zero overlapping body labels.\n"
        f"- Output **ZERO** prose after the closing ``` fence."
    )


def build_turn2_critique_prompt(
    width: int,
    height: int,
    font_families: list[str],
    html_v1: str,
    hygiene_issues: list[dict[str, Any]],
) -> str:
    fonts_str = ", ".join(font_families)
    if hygiene_issues:
        issues_lines = "\n".join(
            f"- [{it.get('code', 'HYGIENE')}] {it.get('message', it)}" for it in hygiene_issues[:12]
        )
        hygiene_block = f"## Automated Chromium DOM Hygiene Issues Detected in v1\n{issues_lines}\n\n"
    else:
        hygiene_block = "## Automated Chromium DOM Hygiene Status\nPass (0 hard DOM defects detected in v1). Focus on visual craft and proportion parity.\n\n"

    return (
        f"You are reviewing your Turn 1 Master Study render against the original reference design.\n"
        f"- **Image 1** = Original Reference Design\n"
        f"- **Image 2** = Your Turn 1 Playwright Chromium Render ({width}×{height} px)\n\n"
        f"{hygiene_block}"
        f"## Instructions\n"
        f"1. Write a concise **`<critique>`** block listing the **top 5 specific visual differences** "
        f"between Image 1 and Image 2 (proportion, whitespace balance, font scale/weight, alignment, "
        f"color/contrast harmony, missing decorative detail, or any DOM defect above).\n"
        f"2. Write the updated **`<design_plan>`** YAML block.\n"
        f"3. Output ONE complete improved self-contained HTML document (` ```html ... ``` `) starting with "
        f"`<!DOCTYPE html>` at exact **{width}×{height} px** fixing every issue above.\n\n"
        f"**COPY RULE:** Keep Turn 1's original placeholder/brand copy — do NOT revert to the reference image's "
        f"brand names, logos, or author watermarks. Focus critique strictly on layout, overlap, proportions, "
        f"typography hierarchy, spacing, color harmony, and decorative craft.\n\n"
        f"Rules remain strict: Pure Semantic HTML + Modern CSS (`:root` tokens) + inline `<svg>`, "
        f"ONLY pinned fonts (`{fonts_str}`), NO Tailwind, NO `<script>`, NO external URLs, NO `data:image/` blobs, "
        f"NO copied third-party brand names, concise (`<= 3,500` tokens).\n"
        f"Write compact single-line CSS rules (NO blank lines, NO comments, `<style>` <= 450 tokens), always close "
        f"`</style></head><body>...</body></html>`, and output **ZERO** prose after the closing ``` fence.\n\n"
        f"Previous Turn 1 HTML:\n```html\n{html_v1[:14000]}\n```"
    )


def build_turn3_repair_prompt(
    width: int,
    height: int,
    font_families: list[str],
    html_v2: str,
    hygiene_issues: list[dict[str, Any]],
) -> str:
    fonts_str = ", ".join(font_families)
    issues_lines = "\n".join(
        f"- [{it.get('code', 'HYGIENE')}] {it.get('message', it)}" for it in hygiene_issues[:12]
    )
    return (
        f"Your Turn 2 render at **{width}×{height} px** still has hard DOM/hygiene defects that MUST be fixed:\n"
        f"{issues_lines}\n\n"
        f"- Image 1 = Original Reference Design\n"
        f"- Image 2 = Your Turn 2 Chromium Render\n\n"
        f"Fix EVERY listed defect cleanly while preserving visual craft and original copy.\n"
        f"Output `<critique>`, `<design_plan>`, and ONE complete corrected ` ```html ... ``` ` document "
        f"starting with `<!DOCTYPE html>`. Only pinned fonts (`{fonts_str}`), NO Tailwind, NO `<script>`, "
        f"NO external URLs, NO `data:image/` blobs, concise (`<= 3,500` tokens).\n\n"
        f"Previous Turn 2 HTML:\n```html\n{html_v2[:14000]}\n```"
    )
