"""Strict output parser for VLM Master Study responses.

Cleanly separates:
  - Reasoning / thinking traces (`reasoning_content` or `<think>...</think>`)
  - `<design_plan>` YAML block
  - `<critique>` block (Turn 2+)
  - Self-contained `<!DOCTYPE html>...` document

Also runs static offline hygiene checks (`H1_PARSE`) to catch Tailwind leaks,
external URLs, `<script>`, and `data:image/` base64 blobs immediately.
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass, field
from typing import Any, Optional

import yaml

# Common Tailwind utility signatures that shouldn't appear in Pure Semantic HTML + Modern CSS
_TAILWIND_CLASS_PATTERNS = [
    r"\b(?:bg|text|border)-(?:slate|gray|zinc|neutral|stone|red|orange|amber|yellow|lime|green|emerald|teal|cyan|sky|blue|indigo|violet|purple|fuchsia|pink|rose)-(?:50|100|200|300|400|500|600|700|800|900|950)\b",
    r"\b(?:flex|grid)-(?:col|row|cols-\d+|rows-\d+)\b",
    r"\b(?:px|py|mx|my|p|m|gap|space-x|space-y)-\d+(?:\.\d+)?\b",
    r"\b(?:rounded|shadow)-(?:sm|md|lg|xl|2xl|3xl|full)\b",
    r"\b(?:items-center|justify-between|justify-center|tracking-tight|leading-relaxed)\b",
    r"\b(?:w|h|min-w|max-w|min-h|max-h)-\[\d+px\]",
]
_TW_RE = re.compile("|".join(_TAILWIND_CLASS_PATTERNS))
_CLASS_ATTR_RE = re.compile(r'class\s*=\s*["\']([^"\']+)["\']', flags=re.IGNORECASE)
_THINK_RE = re.compile(r"<think>([\s\S]*?)</think>", flags=re.IGNORECASE)
_GEMMA_CHANNEL_RE = re.compile(r"<\|channel>thought([\s\S]*?)<channel\|>", flags=re.IGNORECASE)
_UNCLOSED_GEMMA_CHANNEL_RE = re.compile(r"<\|channel>thought[\s\S]*$", flags=re.IGNORECASE)
_PLAN_RE = re.compile(r"<design_plan>([\s\S]*?)</design_plan>", flags=re.IGNORECASE)
_CRITIQUE_RE = re.compile(r"<critique>([\s\S]*?)</critique>", flags=re.IGNORECASE)
_HTML_FENCE_RE = re.compile(r"```(?:html|htm)?\s*\n([\s\S]*?)```", flags=re.IGNORECASE)
_UNCLOSED_HTML_FENCE_RE = re.compile(r"```(?:html|htm)?\s*\n([\s\S]+)$", flags=re.IGNORECASE)
_EXT_URL_RE = re.compile(r"""(?:src|href|url\s*\()\s*(?:=\s*)?["']?\s*(https?://[^"')\s>]+)""", flags=re.IGNORECASE)
_DATA_IMG_RE = re.compile(r"data:image/", flags=re.IGNORECASE)
_SCRIPT_RE = re.compile(r"<script\b", flags=re.IGNORECASE)
_SCRIPT_BLOCK_RE = re.compile(r"<script\b[\s\S]*?</script>", flags=re.IGNORECASE)
_SELF_CLOSE_SCRIPT_RE = re.compile(r"<script\b[^>]*/>", flags=re.IGNORECASE)
_EXT_LINK_RE = re.compile(r"<link\b[^>]*href\s*=\s*['\"]https?://[^'\"]+['\"][^>]*/?>", flags=re.IGNORECASE)
_IMPORT_LINE_RE = re.compile(r"@import\s+url\s*\(\s*['\"]?https?://[^)]+\)\s*;?", flags=re.IGNORECASE)
_STYLE_BLOCK_RE = re.compile(r"<style[^>]*>([\s\S]*?)</style>", flags=re.IGNORECASE)
_TW_LEAK_RE = re.compile(
    r"\b(?:bg-|text-|px-|py-|pt-|pb-|pl-|pr-|mx-|my-|mt-|mb-|ml-|mr-|p-\d|m-\d|gap-|space-x-|space-y-|rounded-|shadow-|grid-cols-|grid-rows-|flex-col|flex-row|items-|justify-|font-(?:bold|semibold|medium|normal|light)|tracking-|leading-|w-\[|h-\[)[A-Za-z0-9\[\]/:.#%-]*"
)
_SVG_XMLNS_ALLOW = "http://www.w3.org/2000/svg"
_XLINK_XMLNS_ALLOW = "http://www.w3.org/1999/xlink"


@dataclass
class ParsedMasterStudy:
    thinking: str = ""
    design_plan_raw: str = ""
    design_plan: dict[str, Any] = field(default_factory=dict)
    critique: str = ""
    html: str = ""
    truncated: bool = False
    leaked_cdn: bool = False
    cdn_warnings: list[str] = field(default_factory=list)
    static_issues: list[dict[str, str]] = field(default_factory=list)

    @property
    def parse_ok(self) -> bool:
        blocking = {"H1_PARSE", "H1_TAILWIND_LEAK"}
        return bool(self.html and not any(i["code"] in blocking for i in self.static_issues))


def strip_thinking(text: str, reasoning_content: str = "") -> tuple[str, str]:
    """Extract `<|channel>thought...<channel|>` and `<think>...</think>` blocks plus `reasoning_content`."""
    thoughts: list[str] = []
    if reasoning_content and reasoning_content.strip():
        thoughts.append(reasoning_content.strip())
    work = text or ""
    for m in _GEMMA_CHANNEL_RE.finditer(work):
        inner = m.group(1).strip()
        if inner:
            thoughts.append(inner)
    work = _GEMMA_CHANNEL_RE.sub("", work)
    # Handle an unclosed Gemma thought channel at the end (e.g. truncated mid-thought)
    if "<|channel>thought" in work.lower():
        m_un = _UNCLOSED_GEMMA_CHANNEL_RE.search(work)
        if m_un:
            thoughts.append(m_un.group(0).strip())
            work = _UNCLOSED_GEMMA_CHANNEL_RE.sub("", work)
    for m in _THINK_RE.finditer(work):
        inner = m.group(1).strip()
        if inner:
            thoughts.append(inner)
    cleaned = _THINK_RE.sub("", work).strip()
    return cleaned, "\n\n".join(thoughts)


def _extract_design_plan(text: str) -> tuple[str, dict[str, Any]]:
    m = _PLAN_RE.search(text)
    if not m:
        return "", {}
    raw = m.group(1).strip()
    # Strip optional wrapping ```yaml fences inside <design_plan>
    raw = re.sub(r"^```(?:ya?ml)?\s*\n?", "", raw, flags=re.IGNORECASE)
    raw = re.sub(r"\n?```\s*$", "", raw).strip()
    try:
        parsed = yaml.safe_load(raw)
        return raw, parsed if isinstance(parsed, dict) else {}
    except Exception:
        return raw, {}


def _extract_html_with_meta(text: str) -> tuple[str, bool]:
    """Extract HTML in strict fallback order.

    Returns `(html, truncated)`.
      (a) Complete fenced ```html ... ``` block
      (b) Unclosed ```html ... block if truncated (NEVER silently returns "")
      (c) Direct <!DOCTYPE html> ... </html> or <html ...> ... </html>
    """
    # (a) Complete fenced ```html block containing <!DOCTYPE html> or <html
    fenced = _HTML_FENCE_RE.findall(text)
    for block in fenced:
        s = block.strip()
        low = s.lower()
        if "<!doctype html" in low or "<html" in low:
            return s, False
    for block in fenced:
        s = block.strip()
        if "<style" in s.lower() and ("<div" in s.lower() or "<main" in s.lower() or "<section" in s.lower()):
            return s, False

    # (b) Unclosed fenced ```html block (truncated mid-output)
    m_open = _UNCLOSED_HTML_FENCE_RE.search(text)
    if m_open:
        tail = m_open.group(1).strip()
        low = tail.lower()
        if any(tok in low for tok in ["<!doctype html", "<html", "<style", "<body", "<main"]):
            return tail, True

    # (c) Direct <!DOCTYPE html> ... </html> or <html ...> ... </html> anywhere in content
    m = re.search(r"(<!DOCTYPE\s+html[\s\S]*?</html>|<html[\s\S]*?</html>)", text, flags=re.IGNORECASE)
    if m:
        return m.group(1).strip(), False
    m_unclosed = re.search(r"(<!DOCTYPE\s+html[\s\S]+|<html[\s\S]+)", text, flags=re.IGNORECASE)
    if m_unclosed:
        return m_unclosed.group(1).strip(), True

    return "", False


def sanitize_leaked_externals(html: str) -> tuple[str, bool, list[str]]:
    """Strip stray `<script>...</script>`, `@import url(http...)`, and external `<link>` tags.

    Returns `(cleaned_html, leaked_cdn, warnings)`.
    """
    if not html:
        return html, False, []
    warnings: list[str] = []
    cleaned = html
    if _SCRIPT_BLOCK_RE.search(cleaned) or _SELF_CLOSE_SCRIPT_RE.search(cleaned):
        warnings.append("stripped_script_tag")
        cleaned = _SCRIPT_BLOCK_RE.sub("", cleaned)
        cleaned = _SELF_CLOSE_SCRIPT_RE.sub("", cleaned)
    if _EXT_LINK_RE.search(cleaned):
        warnings.append("stripped_external_link")
        cleaned = _EXT_LINK_RE.sub("", cleaned)
    if _IMPORT_LINE_RE.search(cleaned):
        warnings.append("stripped_external_import")
        cleaned = _IMPORT_LINE_RE.sub("", cleaned)
    return cleaned, bool(warnings), warnings


def detect_tailwind_leak_classes(html: str) -> list[str]:
    """Return distinct Tailwind utility classes used in HTML that are NOT defined in `<style>`."""
    style_text = "\n".join(_STYLE_BLOCK_RE.findall(html or ""))
    defined_classes = set(re.findall(r"\.([A-Za-z_][A-Za-z0-9_-]*)", style_text))
    leaks: set[str] = set()
    for cm in _CLASS_ATTR_RE.finditer(html or ""):
        for tok in cm.group(1).split():
            if tok in defined_classes:
                continue
            if _TW_LEAK_RE.fullmatch(tok) or _TW_RE.fullmatch(tok):
                leaks.add(tok)
    return sorted(leaks)


def check_static_offline_rules(html: str, require_plan: bool = True, design_plan_raw: str = "") -> list[dict[str, str]]:
    """Validate strict Pure-Semantic-HTML + offline rules."""
    issues: list[dict[str, str]] = []
    if require_plan and not design_plan_raw:
        issues.append({"code": "H1_PARSE", "message": "Missing <design_plan> YAML block."})
    if not html:
        issues.append({"code": "H1_PARSE", "message": "Missing self-contained HTML document."})
        return issues

    low = html.lower()
    if "<style" not in low:
        issues.append({"code": "H1_PARSE", "message": "Missing <style> block in HTML document."})
    if _SCRIPT_RE.search(html):
        issues.append({"code": "H1_PARSE", "message": "Forbidden <script> tag detected."})
    if _DATA_IMG_RE.search(html):
        issues.append({"code": "H1_PARSE", "message": "Forbidden data:image/ base64 blob detected."})

    # External URL check (explicitly allow SVG XML namespaces)
    ext_hits: list[str] = []
    for m in _EXT_URL_RE.finditer(html):
        url = m.group(1)
        if url.startswith((_SVG_XMLNS_ALLOW, _XLINK_XMLNS_ALLOW)):
            continue
        ext_hits.append(url)
    if ext_hits:
        issues.append(
            {
                "code": "H1_PARSE",
                "message": f"Forbidden external URL(s) detected: {', '.join(ext_hits[:3])}",
            }
        )

    # Tailwind utility-class-without-CSS leak check (>= 5 distinct undefined utility classes)
    tw_leaks = detect_tailwind_leak_classes(html)
    if len(tw_leaks) >= 5:
        issues.append(
            {
                "code": "H1_TAILWIND_LEAK",
                "message": f"Undefined Tailwind utility classes detected ({', '.join(tw_leaks[:6])}). Define pure CSS in <style>.",
            }
        )

    return issues


def parse_master_study_response(
    raw_content: str,
    reasoning_content: str = "",
    require_plan: bool = True,
) -> ParsedMasterStudy:
    """Parse a Turn-1, Turn-2, or Turn-3 VLM response into structured fields + static checks."""
    cleaned, thinking = strip_thinking(raw_content or "", reasoning_content=reasoning_content)
    plan_raw, plan_dict = _extract_design_plan(cleaned)
    crit_m = _CRITIQUE_RE.search(cleaned)
    critique = crit_m.group(1).strip() if crit_m else ""
    html, truncated = _extract_html_with_meta(cleaned)
    html, leaked_cdn, cdn_warnings = sanitize_leaked_externals(html)
    issues = check_static_offline_rules(html, require_plan=require_plan, design_plan_raw=plan_raw)
    if truncated:
        issues.append({"code": "H1_INCOMPLETE", "message": "HTML output appears truncated (unclosed fence or missing </html>)."})
    return ParsedMasterStudy(
        thinking=thinking,
        design_plan_raw=plan_raw,
        design_plan=plan_dict,
        critique=critique,
        html=html,
        truncated=truncated,
        leaked_cdn=leaked_cdn,
        cdn_warnings=cdn_warnings,
        static_issues=issues,
    )


def extract_plan_canvas(
    design_plan: dict[str, Any],
    fallback_w: int,
    fallback_h: int,
    min_dim: int = 480,
    max_dim: int = 1440,
) -> tuple[int, int]:
    """Extract & safely clamp dynamic inner `canvas: [W, H]` from `<design_plan>`.

    Preserves the model's declared inner artwork aspect ratio (clamped to `[min_dim..max_dim]`
    and rounded to nearest 8px). Falls back cleanly to `(fallback_w, fallback_h)`.
    """
    raw = design_plan.get("canvas") if isinstance(design_plan, dict) else None
    if not isinstance(raw, (list, tuple)) or len(raw) != 2:
        return int(fallback_w), int(fallback_h)
    try:
        w, h = float(raw[0]), float(raw[1])
    except Exception:
        return int(fallback_w), int(fallback_h)
    if w <= 0 or h <= 0:
        return int(fallback_w), int(fallback_h)
    # Guard against wildly degenerate aspect ratios (> 5:1 or < 1:5)
    aspect = w / h
    if aspect > 5.0 or aspect < 0.2:
        return int(fallback_w), int(fallback_h)
    # Scale proportionally if outside [min_dim, max_dim]
    if max(w, h) > max_dim:
        s = float(max_dim) / max(w, h)
        w, h = w * s, h * s
    if min(w, h) < min_dim:
        s = float(min_dim) / min(w, h)
        if max(w * s, h * s) <= max_dim:
            w, h = w * s, h * s
    cw = max(360, min(max_dim, int(round(w / 8.0)) * 8))
    ch = max(360, min(max_dim, int(round(h / 8.0)) * 8))
    return cw, ch


def _norm_bbox_iou(a: list[int], b: list[int]) -> float:
    """IoU for normalized `[ymin, xmin, ymax, xmax]` boxes in `0..1000`."""
    iy1, ix1 = max(a[0], b[0]), max(a[1], b[1])
    iy2, ix2 = min(a[2], b[2]), min(a[3], b[3])
    ih, iw = max(0, iy2 - iy1), max(0, ix2 - ix1)
    inter = ih * iw
    if inter <= 0:
        return 0.0
    area_a = max(0, a[2] - a[0]) * max(0, a[3] - a[1])
    area_b = max(0, b[2] - b[0]) * max(0, b[3] - b[1])
    union = area_a + area_b - inter
    return float(inter) / float(union) if union > 0 else 0.0


def dedup_bboxes_nms(
    designs: list[dict[str, Any]],
    iou_threshold: float = 0.70,
    max_designs: int = 8,
) -> list[dict[str, Any]]:
    """Drop heavily overlapping duplicate boxes (keeping larger/earlier boxes first)."""
    kept: list[dict[str, Any]] = []
    # Sort descending by area so fuller boxes win ties
    ranked = sorted(
        designs,
        key=lambda d: max(0, d["bbox"][2] - d["bbox"][0]) * max(0, d["bbox"][3] - d["bbox"][1]),
        reverse=True,
    )
    for d in ranked:
        if any(_norm_bbox_iou(d["bbox"], k["bbox"]) >= iou_threshold for k in kept):
            continue
        kept.append(d)
        if len(kept) >= max_designs:
            break
    # Restore natural reading order (top-to-bottom, left-to-right)
    kept.sort(key=lambda d: (d["bbox"][0] // 150, d["bbox"][1]))
    return kept


def parse_multi_design_detection(
    raw_content: str,
    reasoning_content: str = "",
    max_designs: int = 8,
    dedup_iou: float = 0.70,
) -> list[dict[str, Any]]:
    """Parse VLM multi-design bounding-box JSON into validated, deduplicated entries.

    Returns a list of `{"id": ..., "label": ..., "domain": ..., "bbox": [ymin, xmin, ymax, xmax]}`.
    Always falls back cleanly to a single full-frame box `[0, 0, 1000, 1000]` on parse error.
    """
    cleaned, _ = strip_thinking(raw_content or "", reasoning_content=reasoning_content)
    default_full = [{"id": "d1", "label": "", "domain": "", "bbox": [0, 0, 1000, 1000]}]

    json_str = ""
    m_fence = re.search(r"```(?:json)?\s*\n([\s\S]*?)```", cleaned, flags=re.IGNORECASE)
    if m_fence:
        json_str = m_fence.group(1).strip()
    else:
        m_obj = re.search(r"(\{[\s\S]*\})", cleaned)
        if m_obj:
            json_str = m_obj.group(1).strip()

    if not json_str:
        return default_full
    try:
        obj = json.loads(json_str)
    except Exception:
        return default_full

    raw_designs = obj.get("designs") if isinstance(obj, dict) else (obj if isinstance(obj, list) else None)
    if not isinstance(raw_designs, list) or not raw_designs:
        return default_full

    valid: list[dict[str, Any]] = []
    for idx, entry in enumerate(raw_designs, start=1):
        if not isinstance(entry, dict):
            continue
        bbox = entry.get("bbox")
        if not isinstance(bbox, (list, tuple)) or len(bbox) != 4:
            continue
        try:
            y1, x1, y2, x2 = [int(round(float(v))) for v in bbox]
        except Exception:
            continue
        # Clamp strictly to 0..1000
        y1 = max(0, min(1000, y1))
        x1 = max(0, min(1000, x1))
        y2 = max(0, min(1000, y2))
        x2 = max(0, min(1000, x2))
        # Reject degenerate/tiny sliver boxes (< 8% height or width)
        if (y2 - y1) < 80 or (x2 - x1) < 80:
            continue
        valid.append(
            {
                "id": str(entry.get("id") or f"d{idx}"),
                "label": str(entry.get("label") or "").strip()[:80],
                "domain": str(entry.get("domain") or "").strip()[:40],
                "bbox": [y1, x1, y2, x2],
            }
        )

    if not valid:
        return default_full
    return dedup_bboxes_nms(valid, iou_threshold=dedup_iou, max_designs=max_designs)
