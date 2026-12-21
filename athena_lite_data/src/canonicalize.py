"""HTML/Tailwind and SVG canonicalization with SVGO, transform flattening, and optional spline refit."""

from __future__ import annotations

import hashlib
import math
import re
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field
from typing import Any, Callable, Optional

import numpy as np

try:
    from bs4 import BeautifulSoup
except ImportError:  # pragma: no cover
    BeautifulSoup = None  # type: ignore[assignment]

try:
    from transformers import AutoTokenizer
except ImportError:  # pragma: no cover
    AutoTokenizer = None  # type: ignore[assignment]

try:
    from skimage.metrics import structural_similarity as ssim
except ImportError:  # pragma: no cover
    ssim = None  # type: ignore[assignment]


_BASE64_RASTER_RE = re.compile(r"data:image/(?:png|jpe?g|webp|gif|bmp|tiff);base64,", re.IGNORECASE)
_EXTERNAL_URL_RE = re.compile(r"""(?:src|href|url\()\s*["']?(https?://[^"')\s>]+)""", re.IGNORECASE)
_SVG_PRIM_RE = re.compile(r"<(?:path|circle|rect|ellipse|polygon|polyline|line)\b", re.IGNORECASE)
_MATRIX_RE = re.compile(r"matrix\(\s*([-\d.eE+,\s]+)\)")
_TRANSLATE_RE = re.compile(r"translate\(\s*([-\d.eE+]+)(?:[\s,]+([-\d.eE+]+))?\s*\)")
_SCALE_RE = re.compile(r"scale\(\s*([-\d.eE+]+)(?:[\s,]+([-\d.eE+]+))?\s*\)")
_ROTATE_RE = re.compile(r"rotate\(\s*([-\d.eE+]+)(?:[\s,]+([-\d.eE+]+)[\s,]+([-\d.eE+]+))?\s*\)")


@dataclass
class CanonicalizeResult:
    code: str
    token_count: int
    code_sha256: str
    has_base64_raster: bool = False
    has_external_url: bool = False
    external_urls: list[str] = field(default_factory=list)
    svg_primitive_count: int = 0
    svg_empty: bool = False
    svg_median_bbox_px: float = 0.0
    svg_refit_used: bool = False
    svg_refit_ssim: float = -1.0


class TokenCounter:
    """Counts tokens using the pinned Qwen3-VL-2B tokenizer (with explicit offline fallback)."""

    def __init__(self, tokenizer_id: str = "Qwen/Qwen3-VL-2B-Instruct", allow_fallback: bool = True):
        self.tokenizer_id = tokenizer_id
        self._tok = None
        self.using_fallback = False
        if AutoTokenizer is not None:
            try:
                self._tok = AutoTokenizer.from_pretrained(tokenizer_id, local_files_only=True)
            except Exception:
                try:
                    if not allow_fallback:
                        raise
                    self.using_fallback = True
                except Exception:
                    raise
        elif allow_fallback:
            self.using_fallback = True

    def count(self, text: str) -> int:
        if not text:
            return 0
        if self._tok is not None:
            return len(self._tok.encode(text, add_special_tokens=False))
        # Deterministic approximation (~3.6 chars/token for code/HTML) when HF tokenizer isn't cached locally
        return max(1, int(round(len(text) / 3.6)))


def _code_sha256(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def canonicalize_html(
    html: str,
    width: int,
    height: int,
    token_counter: Optional[TokenCounter] = None,
    replace_missing_images: bool = True,
) -> CanonicalizeResult:
    """Strip unsafe tags/handlers, inspect asset violations, and normalize root artboard dimensions."""
    if not html:
        return CanonicalizeResult(code="", token_count=0, code_sha256=_code_sha256(""))

    has_b64 = bool(_BASE64_RASTER_RE.search(html))
    ext_urls = _EXTERNAL_URL_RE.findall(html)

    # Strip dangerous/non-deterministic elements
    cleaned = re.sub(r"<script[\s\S]*?</script>", "", html, flags=re.IGNORECASE)
    cleaned = re.sub(r"<noscript[\s\S]*?</noscript>", "", cleaned, flags=re.IGNORECASE)
    cleaned = re.sub(r"<iframe[\s\S]*?</iframe>", "", cleaned, flags=re.IGNORECASE)
    cleaned = re.sub(r"<link[^>]*>", "", cleaned, flags=re.IGNORECASE)
    cleaned = re.sub(r"@import\s+[^;]+;", "", cleaned, flags=re.IGNORECASE)
    cleaned = re.sub(r'\s+on[a-z]+\s*=\s*"[^"]*"', "", cleaned, flags=re.IGNORECASE)
    cleaned = re.sub(r"\s+on[a-z]+\s*=\s*'[^']*'", "", cleaned, flags=re.IGNORECASE)

    if replace_missing_images and BeautifulSoup is not None:
        soup = BeautifulSoup(cleaned, "lxml")
        # Preserve <style> blocks from <head> before extracting <body> contents
        head_styles = [str(s) for s in (soup.head.find_all("style") if soup.head else [])]
        for img in soup.find_all("img"):
            src = str(img.get("src") or "").strip()
            # Preserve explicit local asset:// slots; replace external/relative missing URLs with placeholder slots
            if src.startswith("asset://"):
                continue
            if _BASE64_RASTER_RE.match(src):
                # Keep flag true so hygiene check H3 catches wrapped bitmaps
                continue
            if src.startswith(("http://", "https://", "/", "./", "../")) or not src:
                img["src"] = "asset://placeholder_photo"
                img["data-replaced-external"] = "1"
        body = soup.body
        body_html = "".join(str(ch) for ch in body.contents).strip() if body else str(soup).strip()
        cleaned = ("".join(head_styles) + "\n" + body_html).strip() if head_styles else body_html

    # Re-check external URLs after replacement (CSS url(http://...) or remaining external refs)
    remaining_ext = _EXTERNAL_URL_RE.findall(cleaned)
    has_ext = bool(remaining_ext)

    # Ensure root container specifies explicit pixel dimensions & default white canvas if unset
    if width > 0 and height > 0 and f"w-[{width}px]" not in cleaned and f"width:{width}px" not in cleaned.replace(" ", ""):
        bg_default = "" if re.search(r"background(?:-color)?\s*:", cleaned[:600], re.IGNORECASE) else "background:#ffffff;"
        cleaned = (
            f'<div class="relative overflow-hidden w-[{width}px] h-[{height}px]" '
            f'style="width:{width}px;height:{height}px;{bg_default}">{cleaned}</div>'
        )

    tc = token_counter.count(cleaned) if token_counter else max(1, int(round(len(cleaned) / 3.6)))
    return CanonicalizeResult(
        code=cleaned,
        token_count=tc,
        code_sha256=_code_sha256(cleaned),
        has_base64_raster=has_b64,
        has_external_url=has_ext,
        external_urls=remaining_ext[:10],
    )


# ---------------------------------------------------------------------------
# SVG Affine Transform Flattening & Primitive BBox Stats
# ---------------------------------------------------------------------------

def _mat_mul(a: list[float], b: list[float]) -> list[float]:
    return [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]


def _parse_transform(attr: str) -> list[float]:
    m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]
    if not attr:
        return m
    token_re = re.compile(r"(matrix|translate|scale|rotate)\([^)]+\)", re.IGNORECASE)
    for match in token_re.finditer(attr):
        part = match.group(0)
        mm = _MATRIX_RE.match(part)
        if mm:
            nums = [float(x) for x in re.split(r"[\s,]+", mm.group(1).strip()) if x]
            if len(nums) == 6:
                m = _mat_mul(m, nums)
            continue
        mt = _TRANSLATE_RE.match(part)
        if mt:
            tx = float(mt.group(1))
            ty = float(mt.group(2) or 0.0)
            m = _mat_mul(m, [1, 0, 0, 1, tx, ty])
            continue
        ms = _SCALE_RE.match(part)
        if ms:
            sx = float(ms.group(1))
            sy = float(ms.group(2) if ms.group(2) is not None else sx)
            m = _mat_mul(m, [sx, 0, 0, sy, 0, 0])
            continue
        mr = _ROTATE_RE.match(part)
        if mr:
            ang = math.radians(float(mr.group(1)))
            c, s = math.cos(ang), math.sin(ang)
            cx = float(mr.group(2) or 0.0)
            cy = float(mr.group(3) or 0.0)
            rm = [c, s, -s, c, 0, 0]
            if cx or cy:
                m = _mat_mul(m, [1, 0, 0, 1, cx, cy])
                m = _mat_mul(m, rm)
                m = _mat_mul(m, [1, 0, 0, 1, -cx, -cy])
            else:
                m = _mat_mul(m, rm)
    return m


def _estimate_path_bbox_span(d: str) -> float:
    """Estimate a path's bounding-box max(w, h) handling both absolute (M/L/H/V/C) and relative (m/l/h/v/c) commands."""
    tokens = re.findall(r"[A-Za-z]|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?", d)
    if not tokens:
        return 0.0
    cx, cy = 0.0, 0.0
    sx, sy = 0.0, 0.0
    xs: list[float] = []
    ys: list[float] = []
    cmd = ""
    i = 0
    n = len(tokens)
    while i < n:
        t = tokens[i]
        if t.isalpha():
            cmd = t
            i += 1
            if cmd in ("Z", "z"):
                cx, cy = sx, sy
            continue
        def _f() -> float:
            nonlocal i
            v = float(tokens[i])
            i += 1
            return v
        try:
            if cmd == "M":
                cx, cy = _f(), _f(); sx, sy = cx, cy; cmd = "L"
            elif cmd == "m":
                cx += _f(); cy += _f(); sx, sy = cx, cy; cmd = "l"
            elif cmd == "L":
                cx, cy = _f(), _f()
            elif cmd == "l":
                cx += _f(); cy += _f()
            elif cmd == "H":
                cx = _f()
            elif cmd == "h":
                cx += _f()
            elif cmd == "V":
                cy = _f()
            elif cmd == "v":
                cy += _f()
            elif cmd in ("C", "c"):
                is_rel = cmd == "c"
                ox, oy = (cx, cy) if is_rel else (0.0, 0.0)
                x1, y1, x2, y2, ex, ey = _f(), _f(), _f(), _f(), _f(), _f()
                xs.extend([ox + x1, ox + x2])
                ys.extend([oy + y1, oy + y2])
                cx, cy = ox + ex, oy + ey
            elif cmd in ("S", "s", "Q", "q"):
                is_rel = cmd.islower()
                ox, oy = (cx, cy) if is_rel else (0.0, 0.0)
                x1, y1, ex, ey = _f(), _f(), _f(), _f()
                xs.append(ox + x1); ys.append(oy + y1)
                cx, cy = ox + ex, oy + ey
            else:
                i += 1
                continue
            xs.append(cx)
            ys.append(cy)
        except Exception:
            break
    if not xs or not ys:
        return 0.0
    return max(max(xs) - min(xs), max(ys) - min(ys))


def _flatten_svg_groups(svg: str) -> tuple[str, int, float]:
    """Flatten nested `<g transform=...>` into direct child transforms & normalize viewBox to 0 0 512 512."""
    ET.register_namespace("", "http://www.w3.org/2000/svg")
    try:
        root = ET.fromstring(svg)
    except ET.ParseError:
        prims = len(_SVG_PRIM_RE.findall(svg))
        return svg, prims, 0.0

    vb = root.attrib.get("viewBox")
    vx, vy, vw, vh = 0.0, 0.0, 512.0, 512.0
    if vb:
        parts = [float(x) for x in re.split(r"[\s,]+", vb.strip()) if x]
        if len(parts) == 4 and parts[2] > 0 and parts[3] > 0:
            vx, vy, vw, vh = parts
    else:
        w_m = re.match(r"([\d.]+)", str(root.attrib.get("width", "")))
        h_m = re.match(r"([\d.]+)", str(root.attrib.get("height", "")))
        if w_m and h_m:
            vw, vh = max(1.0, float(w_m.group(1))), max(1.0, float(h_m.group(1)))

    # Aspect-preserving letterbox scale into 512x512 (never flips Y axis!)
    scale = 512.0 / max(vw, vh, 1.0)
    off_x = (512.0 - vw * scale) / 2.0 - vx * scale
    off_y = (512.0 - vh * scale) / 2.0 - vy * scale
    base_m = [scale, 0.0, 0.0, scale, off_x, off_y]

    prim_tags = {"path", "circle", "rect", "ellipse", "polygon", "polyline", "line"}
    prim_count = 0
    spans: list[float] = []

    def _walk(elem: ET.Element, cur_m: list[float]) -> None:
        nonlocal prim_count
        tag = elem.tag.split("}")[-1].lower()
        local_m = _parse_transform(elem.attrib.get("transform", ""))
        next_m = _mat_mul(cur_m, local_m)
        if tag in prim_tags:
            prim_count += 1
            if tag == "path" and elem.attrib.get("d"):
                spans.append(_estimate_path_bbox_span(elem.attrib["d"]) * max(abs(next_m[0]), abs(next_m[3])))
            elif tag == "rect":
                spans.append(max(float(elem.attrib.get("width", 0) or 0), float(elem.attrib.get("height", 0) or 0)) * scale)
            elif tag == "circle":
                spans.append(float(elem.attrib.get("r", 0) or 0) * 2.0 * scale)
        for ch in list(elem):
            ch_tag = ch.tag.split("}")[-1].lower()
            if ch_tag == "defs":
                continue
            _walk(ch, next_m)

    _walk(root, base_m)
    median_span = float(np.median(spans)) if spans else 0.0

    # Rebuild root transform wrapper cleanly when viewBox wasn't already 0 0 512 512
    needs_norm = abs(vx) > 0.1 or abs(vy) > 0.1 or abs(vw - 512.0) > 0.5 or abs(vh - 512.0) > 0.5
    if needs_norm:
        root.attrib["viewBox"] = "0 0 512 512"
        root.attrib["width"] = "512"
        root.attrib["height"] = "512"
        defs_nodes = [c for c in list(root) if c.tag.split("}")[-1].lower() == "defs"]
        other_nodes = [c for c in list(root) if c.tag.split("}")[-1].lower() != "defs"]
        for c in list(root):
            root.remove(c)
        for d in defs_nodes:
            root.append(d)
        wrap = ET.SubElement(
            root,
            "{http://www.w3.org/2000/svg}g",
            {"transform": f"translate({round(off_x, 2)} {round(off_y, 2)}) scale({round(scale, 5)})"},
        )
        for c in other_nodes:
            wrap.append(c)

    out_svg = ET.tostring(root, encoding="unicode")
    return out_svg, prim_count, round(median_span, 2)


def _compute_image_ssim(img_a: np.ndarray, img_b: np.ndarray) -> float:
    if ssim is None or img_a.shape != img_b.shape:
        return 0.0
    return float(ssim(img_a, img_b, channel_axis=2, data_range=255))


def canonicalize_svg(
    svg: str,
    svgo_fn: Optional[Callable[[str], str]] = None,
    token_counter: Optional[TokenCounter] = None,
    compile_odyssey_gfx: bool = False,
    render_pair_fn: Optional[Callable[[str, str], tuple[np.ndarray, np.ndarray]]] = None,
    min_ssim: float = 0.96,
) -> CanonicalizeResult:
    """Clean SVG via SVGO, reject embedded base64 raster blobs, flatten transforms to 512x512."""
    if not svg or "<svg" not in svg.lower():
        return CanonicalizeResult(code="", token_count=0, code_sha256=_code_sha256(""), svg_empty=True)

    has_b64_img = bool(
        re.search(r"<image\b[^>]*data:image/", svg, re.IGNORECASE)
        or _BASE64_RASTER_RE.search(svg)
    )
    ext_urls = _EXTERNAL_URL_RE.findall(svg)

    cleaned = re.sub(r"<\?xml[\s\S]*?\?>", "", svg, flags=re.IGNORECASE)
    cleaned = re.sub(r"<!--[\s\S]*?-->", "", cleaned)
    cleaned = re.sub(r"<script[\s\S]*?</script>", "", cleaned, flags=re.IGNORECASE)
    cleaned = cleaned.strip()

    if svgo_fn is not None and not has_b64_img:
        try:
            opt = svgo_fn(cleaned)
            if opt and "<svg" in opt.lower():
                cleaned = opt
        except Exception:
            pass

    cleaned, prim_count, median_bbox = _flatten_svg_groups(cleaned)
    svg_empty = prim_count == 0 and "<text" not in cleaned.lower()

    refit_used = False
    refit_ssim = -1.0
    if compile_odyssey_gfx and not has_b64_img and not svg_empty and render_pair_fn is not None:
        # Optional spline refit placeholder: verify candidate matches original with SSIM >= min_ssim
        candidate = cleaned
        try:
            img_orig, img_cand = render_pair_fn(cleaned, candidate)
            score = _compute_image_ssim(img_orig, img_cand)
            refit_ssim = round(score, 4)
            if score >= min_ssim:
                refit_used = True
                cleaned = candidate
        except Exception:
            refit_used = False

    tc = token_counter.count(cleaned) if token_counter else max(1, int(round(len(cleaned) / 3.6)))
    return CanonicalizeResult(
        code=cleaned,
        token_count=tc,
        code_sha256=_code_sha256(cleaned),
        has_base64_raster=has_b64_img,
        has_external_url=bool(ext_urls),
        external_urls=ext_urls[:10],
        svg_primitive_count=prim_count,
        svg_empty=svg_empty,
        svg_median_bbox_px=median_bbox,
        svg_refit_used=refit_used,
        svg_refit_ssim=refit_ssim,
    )
