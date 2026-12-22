"""Persistent Playwright Headless Chromium renderer & exact DOM `Range.getClientRects()` verifier.

Guarantees 100% W3C browser truth:
  - Blocks ALL external `http(s)://` network requests (strict offline mode)
  - Injects bundled 15 OFL `.woff2` fonts via render-time-only `@font-face` CSS
  - Waits for `document.fonts.ready` + 2 `requestAnimationFrame`s
  - Evaluates `H2_BLANK`, `H4_TEXT_CLIP`, `H5_TEXT_COLLIDE`, `H6_CONTRAST`, `H8_TOKEN_BUDGET`
  - Captures native PNG + DOM box overlay PNG (red for defects, cyan for clean text runs)
"""

from __future__ import annotations

import base64
import json
import re
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Optional

import numpy as np
from PIL import Image, ImageDraw
from playwright.sync_api import sync_playwright

PKG_DIR = Path(__file__).resolve().parents[1]
DEFAULT_FONTS_DIR = PKG_DIR / "assets" / "fonts"
DEFAULT_FONTS_MANIFEST = PKG_DIR / "configs" / "fonts_manifest.json"


def build_offline_font_face_css(
    fonts_dir: Path = DEFAULT_FONTS_DIR,
    manifest_path: Path = DEFAULT_FONTS_MANIFEST,
) -> str:
    """Build render-time-only `@font-face` rules with embedded local `.woff2` bytes."""
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    blocks: list[str] = []
    for entry in data.get("fonts") or []:
        fp = fonts_dir / entry["filename"]
        if not fp.exists():
            continue
        b64 = base64.b64encode(fp.read_bytes()).decode("ascii")
        fam = entry["family"]
        wt = entry.get("weight", 400)
        st = entry.get("style", "normal")
        blocks.append(
            f"@font-face {{ font-family: '{fam}'; font-style: {st}; font-weight: {wt}; "
            f"font-display: block; src: url('data:font/woff2;base64,{b64}') format('woff2'); }}"
        )
    return "\n".join(blocks)


def inject_font_css(html: str, font_face_css: str) -> str:
    """Inject offline `@font-face` CSS right after `<head>` (render-time only; never saved in HTML)."""
    style_tag = f"<style id=\"__athena_offline_fonts__\">{font_face_css}</style>"
    if re.search(r"<head[^>]*>", html, flags=re.IGNORECASE):
        return re.sub(r"(<head[^>]*>)", r"\1\n" + style_tag, html, count=1, flags=re.IGNORECASE)
    return f"<!DOCTYPE html><html><head>{style_tag}</head><body>{html}</body></html>"


def _srgb_to_linear(c: float) -> float:
    x = max(0.0, min(1.0, c / 255.0))
    return x / 12.92 if x <= 0.03928 else ((x + 0.055) / 1.055) ** 2.4


def relative_luminance(rgb: tuple[float, float, float]) -> float:
    return (
        0.2126 * _srgb_to_linear(rgb[0])
        + 0.7152 * _srgb_to_linear(rgb[1])
        + 0.0722 * _srgb_to_linear(rgb[2])
    )


def wcag_contrast(rgb1: tuple[float, float, float], rgb2: tuple[float, float, float]) -> float:
    l1, l2 = relative_luminance(rgb1), relative_luminance(rgb2)
    return (max(l1, l2) + 0.05) / (min(l1, l2) + 0.05)


def _box_iou(a: dict[str, float], b: dict[str, float]) -> float:
    ix1 = max(a["x"], b["x"])
    iy1 = max(a["y"], b["y"])
    ix2 = min(a["x"] + a["w"], b["x"] + b["w"])
    iy2 = min(a["y"] + a["h"], b["y"] + b["h"])
    iw, ih = max(0.0, ix2 - ix1), max(0.0, iy2 - iy1)
    inter = iw * ih
    if inter <= 0.0:
        return 0.0
    union = a["w"] * a["h"] + b["w"] * b["h"] - inter
    return inter / union if union > 0.0 else 0.0


def _sample_bg_median(img_arr: np.ndarray, box: dict[str, float]) -> Optional[tuple[float, float, float]]:
    h, w = img_arr.shape[:2]
    x1 = max(0, min(w - 1, int(box["x"])))
    y1 = max(0, min(h - 1, int(box["y"])))
    x2 = max(x1 + 1, min(w, int(box["x"] + box["w"])))
    y2 = max(y1 + 1, min(h, int(box["y"] + box["h"])))
    ox1, oy1 = max(0, x1 - 4), max(0, y1 - 4)
    ox2, oy2 = min(w, x2 + 4), min(h, y2 + 4)
    rings = []
    if oy1 < y1:
        rings.append(img_arr[oy1:y1, ox1:ox2, :3].reshape(-1, 3))
    if y2 < oy2:
        rings.append(img_arr[y2:oy2, ox1:ox2, :3].reshape(-1, 3))
    if ox1 < x1:
        rings.append(img_arr[y1:y2, ox1:x1, :3].reshape(-1, 3))
    if x2 < ox2:
        rings.append(img_arr[y1:y2, x2:ox2, :3].reshape(-1, 3))
    patch = np.concatenate(rings, axis=0) if rings else img_arr[y1:y2, x1:x2, :3].reshape(-1, 3)
    if patch.shape[0] == 0:
        return None
    med = np.median(patch, axis=0)
    return (float(med[0]), float(med[1]), float(med[2]))


class SimpleTokenCounter:
    """Uses Qwen3-VL-2B tokenizer when available, else deterministic fast code-token estimator."""

    def __init__(self, tokenizer_id: str = "Qwen/Qwen3-VL-2B-Instruct"):
        self.tokenizer_id = tokenizer_id
        self._tok: Any = None
        self.using_fallback = True
        try:
            from transformers import AutoTokenizer  # noqa: PLC0415

            self._tok = AutoTokenizer.from_pretrained(tokenizer_id, local_files_only=True)
            self.using_fallback = False
        except Exception:
            self._tok = None
            self.using_fallback = True

    def count(self, text: str) -> int:
        if not text:
            return 0
        if self._tok is not None:
            return len(self._tok.encode(text, add_special_tokens=False))
        return len(re.findall(r"[A-Za-z0-9_]+|[^\sA-Za-z0-9_]", text))


_JS_COLLECT_TEXT_RUNS = """
() => {
  function parseRgb(str) {
    if (!str) return null;
    const m = str.match(/rgba?\\((\\d+(?:\\.\\d+)?),\\s*(\\d+(?:\\.\\d+)?),\\s*(\\d+(?:\\.\\d+)?)(?:,\\s*(\\d+(?:\\.\\d+)?))?\\)/);
    if (!m) return null;
    return [parseFloat(m[1]), parseFloat(m[2]), parseFloat(m[3]), m[4] !== undefined ? parseFloat(m[4]) : 1.0];
  }

  function effectiveOpacity(el) {
    let op = 1.0;
    let cur = el;
    while (cur && cur.nodeType === 1) {
      const s = getComputedStyle(cur);
      const v = parseFloat(s.opacity);
      if (!Number.isNaN(v)) op *= v;
      cur = cur.parentElement;
    }
    return op;
  }

  function isBgDisplay(el) {
    let cur = el;
    while (cur && cur.nodeType === 1) {
      if (cur.getAttribute && cur.getAttribute('data-role') === 'bg-display') return true;
      cur = cur.parentElement;
    }
    return false;
  }

  function clipAncestors(el, rootRect) {
    const clips = [{ x: rootRect.left, y: rootRect.top, w: rootRect.width, h: rootRect.height, src: 'artboard' }];
    let cur = el.parentElement;
    while (cur && cur.nodeType === 1) {
      const s = getComputedStyle(cur);
      const ox = s.overflowX;
      const oy = s.overflowY;
      if (ox === 'hidden' || ox === 'clip' || oy === 'hidden' || oy === 'clip') {
        const r = cur.getBoundingClientRect();
        if (r.width > 0 && r.height > 0) {
          clips.push({ x: r.left, y: r.top, w: r.width, h: r.height, src: cur.tagName.toLowerCase() });
        }
      }
      cur = cur.parentElement;
    }
    return clips;
  }

  const root = document.querySelector('.artboard') || document.body;
  const rootRect = root.getBoundingClientRect();
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const runs = [];
  let nodeId = 0;
  let node;
  while ((node = walker.nextNode())) {
    const text = (node.nodeValue || '').replace(/\\s+/g, ' ').trim();
    if (!text) continue;
    const el = node.parentElement;
    if (!el) continue;
    const tag = el.tagName.toLowerCase();
    if (tag === 'style' || tag === 'script' || tag === 'noscript' || tag === 'title') continue;
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden') continue;
    const op = effectiveOpacity(el);
    if (op <= 0.01) continue;
    const fs = parseFloat(cs.fontSize) || 16;
    const rgb = parseRgb(cs.color) || [0, 0, 0, 1];
    const bgDisp = isBgDisplay(el);
    const clips = clipAncestors(el, rootRect);

    nodeId += 1;
    const range = document.createRange();
    range.selectNodeContents(node);
    const rects = Array.from(range.getClientRects());
    for (const r of rects) {
      if (r.width < 1 || r.height < 1) continue;
      runs.push({
        node_id: nodeId,
        text: text.slice(0, 60),
        x: r.left - rootRect.left,
        y: r.top - rootRect.top,
        w: r.width,
        h: r.height,
        font_size: fs,
        font_family: cs.fontFamily || '',
        opacity: op * rgb[3],
        color_rgb: [rgb[0], rgb[1], rgb[2]],
        is_bg_display: bgDisp,
        clips: clips.map(c => ({
          x: c.x - rootRect.left,
          y: c.y - rootRect.top,
          w: c.w,
          h: c.h,
          src: c.src,
        })),
      });
    }
  }
  const loadedFonts = Array.from(document.fonts)
    .filter(f => f.status === 'loaded')
    .map(f => f.family.replace(/['"]/g, ''));
  const bodyInnerTextLen = (document.body && document.body.innerText ? document.body.innerText.trim().length : 0);
  const allEls = Array.from(root.querySelectorAll('*'));
  let visibleAreaEls = 0;
  for (const el of allEls) {
    const t = (el.tagName || '').toLowerCase();
    if (t === 'style' || t === 'script' || t === 'meta' || t === 'link' || t === 'title') continue;
    const r = el.getBoundingClientRect();
    if (r.width * r.height > 100) visibleAreaEls += 1;
  }
  return {
    root_w: rootRect.width,
    root_h: rootRect.height,
    text_runs: runs,
    loaded_fonts: Array.from(new Set(loadedFonts)),
    body_inner_text_len: bodyInnerTextLen,
    visible_area_els: visibleAreaEls,
  };
}
"""


@dataclass
class RenderVerifyResult:
    ok: bool
    width: int
    height: int
    png_path: str = ""
    overlay_path: str = ""
    token_count: int = 0
    pixel_stddev: float = 0.0
    single_color_fraction: float = 0.0
    loaded_fonts: list[str] = field(default_factory=list)
    console_errors: list[str] = field(default_factory=list)
    issues: list[dict[str, Any]] = field(default_factory=list)

    @property
    def passed(self) -> bool:
        return self.ok and len(self.issues) == 0

    def to_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "passed": self.passed,
            "width": self.width,
            "height": self.height,
            "png_path": self.png_path,
            "overlay_path": self.overlay_path,
            "token_count": self.token_count,
            "pixel_stddev": self.pixel_stddev,
            "single_color_fraction": self.single_color_fraction,
            "loaded_fonts": self.loaded_fonts,
            "console_errors": self.console_errors,
            "issues": self.issues,
        }


def _draw_overlay(png_path: Path, overlay_path: Path, text_runs: list[dict[str, Any]], defect_boxes: list[dict[str, Any]]) -> None:
    im = Image.open(png_path).convert("RGBA")
    ov = Image.new("RGBA", im.size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(ov)
    for r in text_runs:
        x1, y1 = int(r["x"]), int(r["y"])
        x2, y2 = int(r["x"] + r["w"]), int(r["y"] + r["h"])
        draw.rectangle([x1, y1, x2, y2], outline=(56, 189, 248, 120), width=1)
    for d in defect_boxes:
        x1, y1 = int(d["x"]), int(d["y"])
        x2, y2 = int(d["x"] + d["w"]), int(d["y"] + d["h"])
        draw.rectangle([x1, y1, x2, y2], outline=(239, 68, 68, 255), fill=(239, 68, 68, 45), width=2)
        if "x2" in d:
            bx1, by1 = int(d["x2"]), int(d["y2"])
            bx2, by2 = int(d["x2"] + d["w2"]), int(d["y2"] + d["h2"])
            draw.rectangle([bx1, by1, bx2, by2], outline=(239, 68, 68, 255), fill=(239, 68, 68, 45), width=2)
    out = Image.alpha_composite(im, ov).convert("RGB")
    overlay_path.parent.mkdir(parents=True, exist_ok=True)
    out.save(overlay_path, format="PNG")


class ChromiumRenderer:
    """Persistent Playwright Headless Chromium renderer + DOM hygiene verifier."""

    def __init__(
        self,
        hygiene_cfg: Optional[dict[str, Any]] = None,
        fonts_dir: Path = DEFAULT_FONTS_DIR,
        fonts_manifest: Path = DEFAULT_FONTS_MANIFEST,
        tokenizer_id: str = "Qwen/Qwen3-VL-2B-Instruct",
    ):
        self.hygiene_cfg = hygiene_cfg or {}
        self.font_face_css = build_offline_font_face_css(fonts_dir, fonts_manifest)
        self.token_counter = SimpleTokenCounter(tokenizer_id)
        self._pw: Any = None
        self._browser: Any = None

    def start(self) -> None:
        if self._browser is not None:
            return
        self._pw = sync_playwright().start()
        self._browser = self._pw.chromium.launch(
            headless=True,
            args=["--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu-sandbox"],
        )

    def close(self) -> None:
        if self._browser is not None:
            try:
                self._browser.close()
            except Exception:
                pass
            self._browser = None
        if self._pw is not None:
            try:
                self._pw.stop()
            except Exception:
                pass
            self._pw = None

    def __enter__(self) -> "ChromiumRenderer":
        self.start()
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()

    def render_and_verify(
        self,
        html: str,
        width: int,
        height: int,
        out_png_path: Path,
        out_overlay_path: Optional[Path] = None,
        finish_reason: str = "",
    ) -> RenderVerifyResult:
        self.start()
        out_png_path.parent.mkdir(parents=True, exist_ok=True)
        tok_count = self.token_counter.count(html)
        console_errors: list[str] = []
        issues: list[dict[str, Any]] = []
        defect_boxes: list[dict[str, Any]] = []

        # Hard H1_INCOMPLETE static checks BEFORE accepting any render as OK
        low_html = (html or "").lower()
        missing_tags = [tag for tag in ("</style>", "<body", "</body>", "</html>") if tag not in low_html]
        if finish_reason == "length":
            issues.append({"code": "H1_INCOMPLETE", "message": "Output hit max_tokens (finish_reason=length)."})
        if missing_tags:
            issues.append({"code": "H1_INCOMPLETE", "message": f"HTML missing required closing/body tag(s): {', '.join(missing_tags)}."})

        context = self._browser.new_context(
            viewport={"width": int(width), "height": int(height)},
            device_scale_factor=1,
            offline=True,
        )
        page = context.new_page()

        # Hard offline firewall: abort any external http(s) requests
        def _block_ext(route: Any) -> None:
            url = route.request.url
            if url.startswith(("http://", "https://")):
                console_errors.append(f"blocked_external:{url[:100]}")
                route.abort()
            else:
                route.continue_()

        page.route("**/*", _block_ext)
        page.on("pageerror", lambda err: console_errors.append(f"pageerror:{str(err)[:160]}"))
        page.on("console", lambda msg: console_errors.append(f"console:{msg.text[:160]}") if msg.type == "error" else None)

        try:
            full_html = inject_font_css(html, self.font_face_css)
            page.set_content(full_html, wait_until="domcontentloaded", timeout=15000)
            page.evaluate(
                "() => document.fonts.ready.then(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))))"
            )
            page.screenshot(path=str(out_png_path), full_page=False, timeout=15000)
            dom_data = page.evaluate(_JS_COLLECT_TEXT_RUNS)
            # Verify PNG actually landed on disk, > 1024 bytes, and is PIL-readable
            if not out_png_path.exists():
                raise RuntimeError(f"Playwright screenshot missing at {out_png_path}")
            fsize = out_png_path.stat().st_size
            if fsize <= 1024:
                raise RuntimeError(f"Playwright screenshot too small ({fsize} bytes <= 1024) at {out_png_path}")
            with Image.open(out_png_path) as check_im:
                check_im.verify()
        except Exception as exc:
            context.close()
            issues.append({"code": "RENDER_FAIL", "message": f"Chromium render failed: {exc}"})
            return RenderVerifyResult(
                ok=False,
                width=width,
                height=height,
                token_count=tok_count,
                console_errors=console_errors,
                issues=issues,
            )
        finally:
            try:
                context.close()
            except Exception:
                pass

        if console_errors:
            issues.append({"code": "H1_PARSE", "message": f"Console/page errors: {'; '.join(console_errors[:3])}"})

        # Optional minimum PNG size check (production study_config sets H1_min_png_bytes: 15360)
        min_png_bytes = int(self.hygiene_cfg.get("H1_min_png_bytes", 0))
        if min_png_bytes > 0 and out_png_path.exists():
            actual_bytes = out_png_path.stat().st_size
            if actual_bytes < min_png_bytes:
                issues.append(
                    {
                        "code": "H1_INCOMPLETE",
                        "message": f"Rendered PNG too small ({actual_bytes} < {min_png_bytes} bytes).",
                    }
                )

        # Hard H1_INCOMPLETE DOM checks (catches empty solid-color background rectangles!)
        body_text_len = int(dom_data.get("body_inner_text_len") or 0)
        vis_els = int(dom_data.get("visible_area_els") or 0)
        if body_text_len < 10:
            issues.append(
                {
                    "code": "H1_INCOMPLETE",
                    "message": f"Visible body text too short ({body_text_len} < 10 chars).",
                }
            )
        if vis_els < 4:
            issues.append(
                {
                    "code": "H1_INCOMPLETE",
                    "message": f"Too few visible elements inside .artboard ({vis_els} < 4 with area > 100px^2).",
                }
            )

        img_arr = np.asarray(Image.open(out_png_path).convert("RGB"))
        rgb_f = img_arr.astype(np.float32)
        pixel_std = round(float(np.std(rgb_f)), 3)
        q = (rgb_f // 16).astype(np.int32)
        packed = (q[:, :, 0] << 8) + (q[:, :, 1] << 4) + q[:, :, 2]
        _, counts = np.unique(packed, return_counts=True)
        dom_frac = round(float(counts.max() / packed.size), 4)

        min_std = float(self.hygiene_cfg.get("H2_min_pixel_stddev", 2.0))
        max_dom = float(self.hygiene_cfg.get("H2_max_single_color_fraction", 0.985))
        text_runs: list[dict[str, Any]] = dom_data.get("text_runs") or []
        if pixel_std < min_std or (dom_frac > max_dom and not text_runs):
            issues.append(
                {
                    "code": "H2_BLANK",
                    "message": f"Blank/flat render (std={pixel_std}, dominant_color_frac={dom_frac}).",
                }
            )

        # H4_TEXT_CLIP
        clip_tol = float(self.hygiene_cfg.get("H4_clip_tolerance_px", 4.0))
        bg_disp_fs = float(self.hygiene_cfg.get("H4_bg_display_min_font_px", 96.0))
        bg_disp_op = float(self.hygiene_cfg.get("H4_bg_display_max_opacity", 0.25))
        for run in text_runs:
            if run.get("is_bg_display") or (run["font_size"] >= bg_disp_fs and run["opacity"] <= bg_disp_op):
                continue
            for cb in run.get("clips") or []:
                over_l = cb["x"] - run["x"]
                over_t = cb["y"] - run["y"]
                over_r = (run["x"] + run["w"]) - (cb["x"] + cb["w"])
                over_b = (run["y"] + run["h"]) - (cb["y"] + cb["h"])
                max_over = max(over_l, over_t, over_r, over_b)
                if max_over > clip_tol:
                    defect_boxes.append({"x": run["x"], "y": run["y"], "w": run["w"], "h": run["h"]})
                    issues.append(
                        {
                            "code": "H4_TEXT_CLIP",
                            "message": f"Text '{run['text'][:28]}' clips {max_over:.1f}px past {cb['src']}.",
                        }
                    )
                    break

        # H5_TEXT_COLLIDE
        body_max_fs = float(self.hygiene_cfg.get("H5_body_max_font_px", 48.0))
        max_iou = float(self.hygiene_cfg.get("H5_max_text_iou", 0.12))
        min_vis_op = float(self.hygiene_cfg.get("H6_min_visible_opacity", 0.30))
        body_runs = [
            r for r in text_runs
            if r["font_size"] < body_max_fs and r["opacity"] >= min_vis_op and not r.get("is_bg_display")
        ]
        for i in range(len(body_runs)):
            a = body_runs[i]
            for j in range(i + 1, len(body_runs)):
                b = body_runs[j]
                if a["node_id"] == b["node_id"]:
                    continue
                iou = _box_iou(a, b)
                if iou > max_iou:
                    defect_boxes.append(
                        {
                            "x": a["x"], "y": a["y"], "w": a["w"], "h": a["h"],
                            "x2": b["x"], "y2": b["y"], "w2": b["w"], "h2": b["h"],
                        }
                    )
                    issues.append(
                        {
                            "code": "H5_TEXT_COLLIDE",
                            "message": f"Text overlap IoU={iou:.2f}: '{a['text'][:20]}' vs '{b['text'][:20]}'.",
                        }
                    )

        # H6_CONTRAST
        c_max_fs = float(self.hygiene_cfg.get("H6_body_max_font_px", 24.0))
        min_wcag = float(self.hygiene_cfg.get("H6_min_wcag_contrast", 3.0))
        for run in text_runs:
            if run["font_size"] >= c_max_fs or run["opacity"] < min_vis_op or run.get("is_bg_display"):
                continue
            bg_rgb = _sample_bg_median(img_arr, run)
            if bg_rgb is None:
                continue
            fg_raw = run.get("color_rgb") or [0, 0, 0]
            fg_rgb = (float(fg_raw[0]), float(fg_raw[1]), float(fg_raw[2]))
            ratio = wcag_contrast(fg_rgb, bg_rgb)
            if ratio < min_wcag:
                defect_boxes.append({"x": run["x"], "y": run["y"], "w": run["w"], "h": run["h"]})
                issues.append(
                    {
                        "code": "H6_CONTRAST",
                        "message": f"Low contrast {ratio:.2f}:1 (<{min_wcag}:1) on '{run['text'][:24]}'.",
                    }
                )

        # H8_TOKEN_BUDGET
        max_toks = int(self.hygiene_cfg.get("H8_max_tokens", 3500))
        if tok_count > max_toks:
            issues.append(
                {
                    "code": "H8_TOKEN_BUDGET",
                    "message": f"HTML token count {tok_count} exceeds budget {max_toks}.",
                }
            )

        overlay_str = ""
        if out_overlay_path is not None:
            _draw_overlay(out_png_path, out_overlay_path, text_runs, defect_boxes)
            overlay_str = str(out_overlay_path)

        return RenderVerifyResult(
            ok=True,
            width=width,
            height=height,
            png_path=str(out_png_path),
            overlay_path=overlay_str,
            token_count=tok_count,
            pixel_stddev=pixel_std,
            single_color_fraction=dom_frac,
            loaded_fonts=list(dom_data.get("loaded_fonts") or []),
            console_errors=console_errors,
            issues=issues,
        )
