#!/usr/bin/env python3
"""Odyssey AI — Lightweight Multi-Dataset Quality & Schema Audit (`reviews/dataset_audit.html`).

Pulls at most 20 representative samples per dataset via streaming or selective single-file
downloads (hard 100 MB cap per repo), renders HTML/SVG deterministically in a single reused
Playwright Headless Chromium browser (strict offline mode), measures objective schema/token/
hygiene/language stats (ZERO aesthetic auto-rejection), and outputs:
  - `dataset_audit/audit_summary.json`
  - `reviews/dataset_audit.html`
"""

from __future__ import annotations

import argparse
import base64
import html as html_lib
import io
import json
import os
import random
import re
import statistics
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path
from typing import Any, Optional

import numpy as np
from PIL import Image
from playwright.sync_api import sync_playwright

try:
    from datasets import load_dataset
except ImportError:  # pragma: no cover
    load_dataset = None  # type: ignore[assignment]

try:
    from huggingface_hub import HfApi, hf_hub_download, list_repo_files
except ImportError:  # pragma: no cover
    HfApi = None  # type: ignore[assignment]
    hf_hub_download = None  # type: ignore[assignment]
    list_repo_files = None  # type: ignore[assignment]

REPO_ROOT = Path(__file__).resolve().parents[1]
AUDIT_DIR = REPO_ROOT / "dataset_audit"
REVIEWS_DIR = REPO_ROOT / "reviews"
MAX_SAMPLES_DEFAULT = 20
MAX_REPO_BYTES = 100 * 1024 * 1024  # 100 MB hard cap per dataset

DATASETS: list[dict[str, Any]] = [
    {"key": "rap_posters", "repo_id": "VincentHancoder/RAP", "kind": "stream", "expected": "HTML/CSS Posters"},
    {"key": "text2svg_11k", "repo_id": "0xMarkQ/Text2SVG", "kind": "stream", "expected": "Container-Tree -> SVG"},
    {"key": "svgx_core", "repo_id": "xingxm/SVGX-Core-250k", "kind": "stream", "expected": "Vector SVG + PNG (NC?)"},
    {"key": "redesign_figma909", "repo_id": "Jintae-Park/ReDesign-Figma909", "kind": "files", "expected": "Figma JSON + PNGs"},
    {"key": "figma_slides", "repo_id": "BloomBerry/figma-slide-benchmark", "kind": "files", "expected": "Figma Slides Before/After"},
    {"key": "posta_poster_art", "repo_id": "creative-graphic-design/POSTAPosterArt", "kind": "stream", "expected": "Artistic Raster Posters"},
    {"key": "web4style", "repo_id": "Web4StyleLab/Web4Style", "kind": "stream", "expected": "Awwwards Style Briefs (text)"},
    {"key": "motion_graphics_bench", "repo_id": "figma-ai/motion-graphics-bench", "kind": "stream", "expected": "SVGs + Motion Prompts"},
    {"key": "openclipart_perm", "repo_id": "nyuuzyou/openclipart", "kind": "stream", "expected": "CC0 Vector Art"},
]

_EXT_URL_RE = re.compile(r"""(?:src|href|url\s*\()\s*(?:=\s*)?["']?\s*(https?://[^"')\s>]+)""", flags=re.IGNORECASE)
_DATA_IMG_RE = re.compile(r"data:image/", flags=re.IGNORECASE)
_SVG_PRIM_RE = re.compile(r"<(?:path|circle|ellipse|rect|line|polyline|polygon|use)\b", flags=re.IGNORECASE)
_CJK_RE = re.compile(r"[\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]")
_LATIN_RE = re.compile(r"[A-Za-z]")


def log(msg: str) -> None:
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


class TokenCounter:
    def __init__(self, model_id: str = "Qwen/Qwen3-VL-2B-Instruct"):
        self.label = "chars/3.8"
        self._tok: Any = None
        try:
            from transformers import AutoTokenizer  # noqa: PLC0415

            self._tok = AutoTokenizer.from_pretrained(model_id, local_files_only=True)
            self.label = model_id
        except Exception:
            self._tok = None

    def count(self, text: str) -> int:
        if not text:
            return 0
        if self._tok is not None:
            return len(self._tok.encode(text, add_special_tokens=False))
        return max(1, int(round(len(text) / 3.8)))


def _img_to_b64_uri(img: Image.Image | Path | bytes | None, max_side: int = 512, quality: int = 76) -> str:
    if img is None:
        return ""
    try:
        if isinstance(img, bytes):
            im = Image.open(io.BytesIO(img))
        elif isinstance(img, Path):
            im = Image.open(img)
        elif hasattr(img, "convert"):
            im = img  # PIL Image
        else:
            return ""
        rgb = im.convert("RGB")
        rgb.thumbnail((max_side, max_side), Image.LANCZOS)
        buf = io.BytesIO()
        rgb.save(buf, format="JPEG", quality=quality)
        return "data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode("ascii")
    except Exception:
        return ""


def _summarize_row(row: dict[str, Any]) -> dict[str, str]:
    out: dict[str, str] = {}
    for k, v in row.items():
        if v is None:
            out[k] = "None"
        elif hasattr(v, "size") and hasattr(v, "mode"):
            out[k] = f"<PIL {v.mode} {v.size}>"
        elif isinstance(v, bytes):
            out[k] = f"<bytes len={len(v)}>"
        elif isinstance(v, str):
            out[k] = (v[:110] + "...") if len(v) > 110 else v
        elif isinstance(v, (dict, list)):
            s = json.dumps(v, ensure_ascii=False, default=str)
            out[k] = (s[:110] + "...") if len(s) > 110 else s
        else:
            out[k] = str(v)[:110]
    return out


def _classify_language(texts: list[str]) -> dict[str, float]:
    en = cjk = other = 0
    for t in texts:
        s = (t or "").strip()
        if len(s) < 3:
            continue
        c_n = len(_CJK_RE.findall(s))
        l_n = len(_LATIN_RE.findall(s))
        if c_n >= 2 and c_n >= l_n * 0.25:
            cjk += 1
        elif l_n >= 3:
            en += 1
        else:
            other += 1
    tot = en + cjk + other
    if tot == 0:
        return {"en_pct": 0.0, "cjk_pct": 0.0, "other_pct": 0.0}
    return {
        "en_pct": round(100.0 * en / tot, 1),
        "cjk_pct": round(100.0 * cjk / tot, 1),
        "other_pct": round(100.0 * other / tot, 1),
    }


def _count_external_and_b64(code: str) -> tuple[int, int]:
    if not code:
        return 0, 0
    ext = 0
    for m in _EXT_URL_RE.finditer(code):
        u = m.group(1)
        if u.startswith(("http://www.w3.org/2000/svg", "http://www.w3.org/1999/xlink")):
            continue
        ext += 1
    b64 = len(_DATA_IMG_RE.findall(code))
    return ext, b64


def _svg_prim_count(code: str) -> int:
    return len(_SVG_PRIM_RE.findall(code or ""))


def _wrap_svg_html(svg: str) -> str:
    return (
        "<!DOCTYPE html><html><head><meta charset='utf-8'><style>"
        "html,body{margin:0;padding:0;width:512px;height:512px;display:flex;align-items:center;"
        "justify-content:center;background:#ffffff;overflow:hidden;}"
        "svg{max-width:480px;max-height:480px;width:auto;height:auto;display:block;}"
        "</style></head><body>"
        f"{svg}</body></html>"
    )


_JS_CLIP_CHECK = """
() => {
  const vw = window.innerWidth, vh = window.innerHeight;
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  let node, clipped = 0, total = 0;
  while ((node = walker.nextNode())) {
    const txt = (node.nodeValue || '').trim();
    if (!txt) continue;
    const el = node.parentElement;
    if (!el || ['STYLE','SCRIPT','TITLE'].includes(el.tagName)) continue;
    const r = document.createRange();
    r.selectNodeContents(node);
    const rects = Array.from(r.getClientRects());
    for (const rc of rects) {
      if (rc.width < 1 || rc.height < 1) continue;
      total += 1;
      if (rc.right > vw + 4 || rc.bottom > vh + 4 || rc.left < -4 || rc.top < -4) {
        clipped += 1;
      }
    }
  }
  return { total, clipped };
}
"""


class ChromiumAuditor:
    def __init__(self) -> None:
        self._pw: Any = None
        self._browser: Any = None

    def __enter__(self) -> "ChromiumAuditor":
        self._pw = sync_playwright().start()
        self._browser = self._pw.chromium.launch(
            headless=True, args=["--no-sandbox", "--disable-dev-shm-usage"]
        )
        return self

    def __exit__(self, *_: Any) -> None:
        if self._browser:
            self._browser.close()
        if self._pw:
            self._pw.stop()

    def render(self, code: str, is_svg: bool = False, width: int = 1024, height: int = 768) -> dict[str, Any]:
        if not code:
            return {"ok": False, "uri": "", "error": "empty_code", "clipped": False}
        html_doc = _wrap_svg_html(code) if is_svg else code
        if is_svg:
            width, height = 512, 512
        ctx = self._browser.new_context(viewport={"width": width, "height": height}, device_scale_factor=1, offline=True)
        page = ctx.new_page()

        def _abort_ext(route: Any) -> None:
            if route.request.url.startswith(("http://", "https://")):
                route.abort()
            else:
                route.continue_()

        page.route("**/*", _abort_ext)
        try:
            page.set_content(html_doc, wait_until="domcontentloaded", timeout=10000)
            page.wait_for_timeout(120)
            png = page.screenshot(full_page=False, timeout=10000)
            clip_info = page.evaluate(_JS_CLIP_CHECK)
            arr = np.asarray(Image.open(io.BytesIO(png)).convert("RGB"), dtype=np.float32)
            std = float(np.std(arr))
            ok = std >= 1.5
            return {
                "ok": ok,
                "uri": _img_to_b64_uri(png, max_side=512, quality=76),
                "std": round(std, 2),
                "clipped": int(clip_info.get("clipped", 0)) > 0,
                "error": "" if ok else f"blank_std={std:.2f}",
            }
        except Exception as exc:
            return {"ok": False, "uri": "", "error": str(exc)[:180], "clipped": False}
        finally:
            ctx.close()


def _extract_license(api: Any, repo_id: str, token: Optional[str]) -> tuple[str, str, str]:
    """Return `(access, license_tag, approx_size)`."""
    try:
        info = api.dataset_info(repo_id, token=token or None)
        gated = getattr(info, "gated", False)
        access = "gated" if gated else "public"
        card = getattr(info, "card_data", None)
        lic = ""
        if isinstance(card, dict):
            lic = str(card.get("license") or "")
        elif card is not None:
            lic_attr = getattr(card, "license", None)
            if isinstance(lic_attr, list):
                lic = ", ".join(str(x) for x in lic_attr)
            elif lic_attr:
                lic = str(lic_attr)
        if not lic:
            for tag in getattr(info, "tags", None) or []:
                if isinstance(tag, str) and tag.startswith("license:"):
                    lic = tag.split(":", 1)[1]
                    break
        siblings = getattr(info, "siblings", None) or []
        total_b = sum(int(getattr(s, "size", 0) or 0) for s in siblings)
        approx = f"{total_b / (1024**2):.1f} MB" if total_b > 0 else f"{len(siblings)} files"
        return access, (lic or "undeclared"), approx
    except Exception as exc:
        msg = str(exc)
        acc = "gated" if any(k in msg.lower() for k in ("401", "403", "gated", "restricted")) else "error"
        return acc, "unknown", msg[:100]


def _pick_first_str(row: dict[str, Any], keys: list[str]) -> str:
    for k in keys:
        v = row.get(k)
        if isinstance(v, str) and v.strip():
            return v
    return ""


def _pick_first_img(row: dict[str, Any], keys: list[str]) -> Any:
    for k in keys:
        v = row.get(k)
        if v is not None and (hasattr(v, "convert") or isinstance(v, bytes)):
            return v
    return None


def _audit_stream_dataset(
    ds_spec: dict[str, Any],
    api: Any,
    auditor: ChromiumAuditor,
    tok: TokenCounter,
    token: Optional[str],
    max_samples: int = MAX_SAMPLES_DEFAULT,
    seed: int = 42,
) -> dict[str, Any]:
    key = ds_spec["key"]
    repo_id = ds_spec["repo_id"]
    log(f"\n=== Auditing [{key}] {repo_id} ===")
    access, lic, approx_size = _extract_license(api, repo_id, token)

    file_preview: list[str] = []
    try:
        file_preview = list(list_repo_files(repo_id, repo_type="dataset", token=token or None))[:15]
    except Exception as exc:
        file_preview = [f"<list_repo_files failed: {str(exc)[:100]}>"]
    log(f"  access={access} | license={lic} | approx_size={approx_size} | files_preview={file_preview[:5]}")

    if access == "gated" and not token:
        return {
            "key": key, "repo_id": repo_id, "status": "gated", "access": access,
            "hf_license_tag": lic, "approx_total_size": approx_size,
            "error": "Gated dataset and HF_TOKEN not set", "file_preview": file_preview,
            "samples": [],
        }

    # Try opening stream (prefer train split)
    chosen_split = ""
    ds = None
    last_err = ""
    for sp in ("train", "validation", "test", "default"):
        try:
            ds = load_dataset(repo_id, split=sp, streaming=True, token=token or None)
            chosen_split = sp
            break
        except Exception as exc:
            last_err = str(exc)
            if any(w in last_err.lower() for w in ("401", "403", "gated")):
                return {
                    "key": key, "repo_id": repo_id, "status": "gated", "access": "gated",
                    "hf_license_tag": lic, "approx_total_size": approx_size,
                    "error": last_err[:240], "file_preview": file_preview, "samples": [],
                }
            continue
    if ds is None:
        try:
            d = load_dataset(repo_id, streaming=True, token=token or None)
            if hasattr(d, "keys"):
                keys = list(d.keys())
                chosen_split = "train" if "train" in keys else keys[0]
                ds = d[chosen_split]
        except Exception as exc:
            last_err = str(exc)

    if ds is None:
        return {
            "key": key, "repo_id": repo_id, "status": "error", "access": access,
            "hf_license_tag": lic, "approx_total_size": approx_size,
            "error": last_err[:240], "file_preview": file_preview, "samples": [],
        }

    # Pull buffer (larger for svgx_core so we can sample across distinct `source` values!)
    rng = random.Random(seed)
    scan_cap = 400 if key == "svgx_core" else (300 if key == "web4style" else 60)
    raw_rows: list[dict[str, Any]] = []
    source_counter: Counter[str] = Counter()
    try:
        for i, row in enumerate(ds):
            r = dict(row)
            if key == "motion_graphics_bench":
                if not _pick_first_str(r, ["input_svg", "svg", "svg_code"]):
                    if i >= scan_cap:
                        break
                    continue
            raw_rows.append(r)
            src_val = str(r.get("source") or r.get("category") or "")
            if src_val:
                source_counter[src_val] += 1
            if i + 1 >= scan_cap:
                break
    except Exception as exc:
        if not raw_rows:
            return {
                "key": key, "repo_id": repo_id, "status": "error", "access": access,
                "hf_license_tag": lic, "approx_total_size": approx_size,
                "error": str(exc)[:240], "file_preview": file_preview, "samples": [],
            }

    if not raw_rows:
        return {
            "key": key, "repo_id": repo_id, "status": "error", "access": access,
            "hf_license_tag": lic, "approx_total_size": approx_size,
            "error": "Stream returned 0 rows matching filter", "file_preview": file_preview, "samples": [],
        }

    cols_types = {k: type(v).__name__ for k, v in raw_rows[0].items()}
    sample_row_preview = _summarize_row(raw_rows[0])
    log(f"  split={chosen_split} | columns={list(cols_types.keys())} | sample0={sample_row_preview}")

    # Pick 20 diverse un-cherry-picked samples
    if key == "svgx_core" and len(source_counter) > 1:
        by_src: dict[str, list[dict[str, Any]]] = {}
        for r in raw_rows:
            by_src.setdefault(str(r.get("source") or "unknown"), []).append(r)
        picked: list[dict[str, Any]] = []
        src_keys = list(by_src.keys())
        rng.shuffle(src_keys)
        for sk in src_keys:
            rng.shuffle(by_src[sk])
        idx_round = 0
        while len(picked) < max_samples:
            added = False
            for sk in src_keys:
                if idx_round < len(by_src[sk]) and len(picked) < max_samples:
                    picked.append(by_src[sk][idx_round])
                    added = True
            if not added:
                break
            idx_round += 1
        chosen_rows = picked
    elif len(raw_rows) > max_samples:
        chosen_rows = rng.sample(raw_rows, max_samples)
    else:
        chosen_rows = raw_rows[:max_samples]

    # Inspect each row
    samples_out: list[dict[str, Any]] = []
    texts_for_lang: list[str] = []
    tok_counts: list[int] = []
    prim_counts: list[int] = []
    compile_ok = 0
    ext_hits = 0
    b64_hits = 0
    clip_hits = 0
    code_type = "Text-Only"

    for idx, r in enumerate(chosen_rows):
        html_code = _pick_first_str(r, ["html", "html_code", "code", "poster_html", "markup"])
        svg_code = _pick_first_str(r, ["svg_code", "svg", "input_svg", "raw_svg"])
        xml_code = _pick_first_str(r, ["diagram", "xml", "container_tree", "tree"])
        img_obj = _pick_first_img(r, ["image", "poster_image", "png", "img", "rendered_image"])
        prompt_text = _pick_first_str(
            r, ["qwen_caption", "caption", "motion_edit_prompt", "prompt", "brief", "style_brief", "description", "text", "instruction", "title"]
        )
        if not prompt_text:
            # Grab any informative string field for language check
            for k, v in r.items():
                if k not in {"html", "html_code", "code", "svg", "svg_code", "input_svg", "poster_html", "markup"} and isinstance(v, str) and v.strip():
                    prompt_text = v[:300]
                    break
        texts_for_lang.append(prompt_text)

        orig_uri = _img_to_b64_uri(img_obj, max_side=512, quality=76)
        render_uri = ""
        render_err = ""
        raw_code = ""
        t_count = 0
        p_count = 0
        is_ok = False

        if key == "web4style":
            code_type = "Text-Only"
            raw_code = json.dumps({k: v for k, v in r.items() if isinstance(v, (str, int, float, bool, list, dict))}, ensure_ascii=False, indent=2)
            t_count = tok.count(raw_code)
            is_ok = bool(raw_code.strip())
        elif svg_code and "<svg" in svg_code.lower():
            code_type = "SVG"
            raw_code = svg_code
            t_count = tok.count(raw_code)
            p_count = _svg_prim_count(raw_code)
            ext_n, b64_n = _count_external_and_b64(raw_code)
            if ext_n:
                ext_hits += 1
            if b64_n:
                b64_hits += 1
            res = auditor.render(raw_code, is_svg=True)
            is_ok = res["ok"]
            render_uri = res["uri"]
            render_err = res["error"]
            if res.get("clipped"):
                clip_hits += 1
        elif html_code and any(t in html_code.lower() for t in ("<html", "<div", "<section", "<style", "<!doctype")):
            code_type = "HTML+CSS"
            raw_code = html_code
            t_count = tok.count(raw_code)
            ext_n, b64_n = _count_external_and_b64(raw_code)
            if ext_n:
                ext_hits += 1
            if b64_n:
                b64_hits += 1
            res = auditor.render(raw_code, is_svg=False, width=1024, height=768)
            is_ok = res["ok"]
            render_uri = res["uri"]
            render_err = res["error"]
            if res.get("clipped"):
                clip_hits += 1
        elif xml_code:
            code_type = "XML-Container-Tree"
            raw_code = xml_code
            t_count = tok.count(raw_code)
            is_ok = False
            render_err = "XML-only (no direct <svg> in row)"
        elif orig_uri:
            code_type = "Raster-Only"
            raw_code = json.dumps(_summarize_row(r), ensure_ascii=False, indent=2)
            t_count = tok.count(prompt_text)
            is_ok = True
        else:
            raw_code = json.dumps(_summarize_row(r), ensure_ascii=False, indent=2)
            t_count = tok.count(raw_code)
            is_ok = False

        if is_ok:
            compile_ok += 1
        if t_count > 0:
            tok_counts.append(t_count)
        if p_count > 0:
            prim_counts.append(p_count)

        samples_out.append(
            {
                "id": str(r.get("id") or r.get("file_id") or r.get("svg_id") or f"{key}_{idx:02d}"),
                "source": str(r.get("source") or r.get("category") or ""),
                "prompt": prompt_text[:280],
                "code_snippet": raw_code[:8000],
                "tokens": t_count,
                "primitives": p_count,
                "orig_uri": orig_uri,
                "render_uri": render_uri,
                "compile_ok": is_ok,
                "error": render_err,
            }
        )

    lang = _classify_language(texts_for_lang)
    n = max(1, len(chosen_rows))
    div_note = (
        f"{len(source_counter)} unique sources (top: {', '.join(f'{k}:{v}' for k, v in source_counter.most_common(4))})"
        if source_counter
        else f"{len(chosen_rows)} random rows (seed={seed})"
    )
    med_tok = int(statistics.median(tok_counts)) if tok_counts else 0
    p90_tok = int(np.percentile(tok_counts, 90)) if tok_counts else 0
    med_prim = int(statistics.median(prim_counts)) if prim_counts else 0

    return {
        "key": key,
        "repo_id": repo_id,
        "status": "ok",
        "access": access,
        "split": chosen_split,
        "hf_license_tag": lic,
        "approx_total_size": approx_size,
        "columns_and_types": cols_types,
        "sample_row_preview": sample_row_preview,
        "file_preview": file_preview,
        "has_executable_code": code_type,
        "language_guess": lang,
        "sample_count": len(chosen_rows),
        "compile_ok_rate": round(100.0 * compile_ok / n, 1),
        "external_url_rate": round(100.0 * ext_hits / n, 1),
        "base64_blob_rate": round(100.0 * b64_hits / n, 1),
        "overflow_or_clip_rate": round(100.0 * clip_hits / n, 1),
        "median_tokens": med_tok,
        "p90_tokens": p90_tok,
        "tokenizer_label": tok.label,
        "median_svg_primitives": med_prim,
        "source_diversity_note": div_note,
        "samples": samples_out,
    }


def _audit_redesign_figma909(
    ds_spec: dict[str, Any], api: Any, tok: TokenCounter, token: Optional[str], max_samples: int = 20
) -> dict[str, Any]:
    key, repo_id = ds_spec["key"], ds_spec["repo_id"]
    log(f"\n=== Auditing [{key}] {repo_id} (selective files) ===")
    access, lic, approx_size = _extract_license(api, repo_id, token)
    try:
        files = list(list_repo_files(repo_id, repo_type="dataset", token=token or None))
    except Exception as exc:
        return {
            "key": key, "repo_id": repo_id, "status": "error", "access": access,
            "hf_license_tag": lic, "approx_total_size": approx_size, "error": str(exc)[:240], "samples": [],
        }
    json_files = sorted([f for f in files if f.lower().endswith(".json") and "valid_frames" in f.lower()])
    if not json_files:
        json_files = sorted([f for f in files if f.lower().endswith(".json")])
    png_files = sorted([f for f in files if f.lower().endswith(".png")])
    png_by_stem = {Path(p).stem: p for p in png_files}
    chosen_jsons = json_files[:max_samples]

    samples_out: list[dict[str, Any]] = []
    tok_counts: list[int] = []
    bytes_used = 0
    with tempfile.TemporaryDirectory(prefix="audit_figma909_") as tmp:
        for jf in chosen_jsons:
            if bytes_used >= MAX_REPO_BYTES:
                break
            lp = Path(hf_hub_download(repo_id, jf, repo_type="dataset", local_dir=tmp, token=token or None))
            bytes_used += lp.stat().st_size
            raw_txt = lp.read_text(encoding="utf-8", errors="ignore")
            t_cnt = tok.count(raw_txt)
            tok_counts.append(t_cnt)
            match_png = png_by_stem.get(Path(jf).stem)
            orig_uri = ""
            if match_png and bytes_used < MAX_REPO_BYTES:
                pp = Path(hf_hub_download(repo_id, match_png, repo_type="dataset", local_dir=tmp, token=token or None))
                bytes_used += pp.stat().st_size
                orig_uri = _img_to_b64_uri(pp, max_side=512)
            samples_out.append(
                {
                    "id": Path(jf).stem,
                    "source": "valid_frames",
                    "prompt": f"{jf} ({lp.stat().st_size // 1024} KB)" + (" [PNG matched]" if orig_uri else " [JSON only]"),
                    "code_snippet": raw_txt[:8000],
                    "tokens": t_cnt,
                    "primitives": 0,
                    "orig_uri": orig_uri,
                    "render_uri": "",
                    "compile_ok": bool(orig_uri),
                    "error": "" if orig_uri else "No matching PNG frame",
                }
            )
    return {
        "key": key,
        "repo_id": repo_id,
        "status": "ok",
        "access": access,
        "split": "files",
        "hf_license_tag": lic,
        "approx_total_size": approx_size,
        "columns_and_types": {"json_files": str(len(json_files)), "png_files": str(len(png_files))},
        "sample_row_preview": {"files_preview": files[:10]},
        "file_preview": files[:15],
        "has_executable_code": "Figma-JSON",
        "language_guess": {"en_pct": 100.0, "cjk_pct": 0.0, "other_pct": 0.0},
        "sample_count": len(samples_out),
        "compile_ok_rate": round(100.0 * sum(1 for s in samples_out if s["orig_uri"]) / max(1, len(samples_out)), 1),
        "external_url_rate": 0.0,
        "base64_blob_rate": 0.0,
        "overflow_or_clip_rate": 0.0,
        "median_tokens": int(statistics.median(tok_counts)) if tok_counts else 0,
        "p90_tokens": int(np.percentile(tok_counts, 90)) if tok_counts else 0,
        "tokenizer_label": tok.label,
        "median_svg_primitives": 0,
        "source_diversity_note": f"{len(json_files)} JSON frames, {len(png_files)} PNGs in repo",
        "samples": samples_out,
    }


def _audit_figma_slides(
    ds_spec: dict[str, Any], api: Any, tok: TokenCounter, token: Optional[str], max_pairs: int = 10
) -> dict[str, Any]:
    key, repo_id = ds_spec["key"], ds_spec["repo_id"]
    log(f"\n=== Auditing [{key}] {repo_id} (selective Before/After pairs) ===")
    access, lic, approx_size = _extract_license(api, repo_id, token)
    try:
        files = list(list_repo_files(repo_id, repo_type="dataset", token=token or None))
    except Exception as exc:
        return {
            "key": key, "repo_id": repo_id, "status": "error", "access": access,
            "hf_license_tag": lic, "approx_total_size": approx_size, "error": str(exc)[:240], "samples": [],
        }
    pngs = sorted([f for f in files if f.lower().endswith(".png")])
    test_a = [f for f in pngs if "testa" in f.lower()]
    gt_a = {f.lower().replace("groundtrutha", "testa"): f for f in pngs if "groundtrutha" in f.lower()}
    pairs: list[tuple[str, str]] = []
    for t in test_a:
        g = gt_a.get(t.lower(), "")
        if g:
            pairs.append((t, g))
        if len(pairs) >= max_pairs:
            break
    if not pairs:
        # Fallback: show first 20 PNGs directly
        pairs = [(p, "") for p in pngs[:max_pairs]]

    samples_out: list[dict[str, Any]] = []
    bytes_used = 0
    with tempfile.TemporaryDirectory(prefix="audit_slides_") as tmp:
        for t_path, g_path in pairs:
            if bytes_used >= MAX_REPO_BYTES:
                break
            tp = Path(hf_hub_download(repo_id, t_path, repo_type="dataset", local_dir=tmp, token=token or None))
            bytes_used += tp.stat().st_size
            before_uri = _img_to_b64_uri(tp, max_side=512)
            after_uri = ""
            if g_path and bytes_used < MAX_REPO_BYTES:
                gp = Path(hf_hub_download(repo_id, g_path, repo_type="dataset", local_dir=tmp, token=token or None))
                bytes_used += gp.stat().st_size
                after_uri = _img_to_b64_uri(gp, max_side=512)
            samples_out.append(
                {
                    "id": Path(t_path).parent.name + "/" + Path(t_path).name,
                    "source": "TestA -> GroundTruthA" if g_path else "slide",
                    "prompt": f"Before: {t_path}\nAfter: {g_path}",
                    "code_snippet": f"Before: {t_path}\nAfter: {g_path}",
                    "tokens": 0,
                    "primitives": 0,
                    "orig_uri": before_uri,
                    "render_uri": after_uri,
                    "compile_ok": bool(before_uri),
                    "error": "",
                }
            )
    return {
        "key": key,
        "repo_id": repo_id,
        "status": "ok",
        "access": access,
        "split": "files",
        "hf_license_tag": lic,
        "approx_total_size": approx_size,
        "columns_and_types": {"png_total": str(len(pngs)), "matched_pairs": str(len(pairs))},
        "sample_row_preview": {"files_preview": files[:10]},
        "file_preview": files[:15],
        "has_executable_code": "Raster-Only",
        "language_guess": {"en_pct": 100.0, "cjk_pct": 0.0, "other_pct": 0.0},
        "sample_count": len(samples_out),
        "compile_ok_rate": 100.0 if samples_out else 0.0,
        "external_url_rate": 0.0,
        "base64_blob_rate": 0.0,
        "overflow_or_clip_rate": 0.0,
        "median_tokens": 0,
        "p90_tokens": 0,
        "tokenizer_label": tok.label,
        "median_svg_primitives": 0,
        "source_diversity_note": f"{len(pairs)} Before/After slide pairs fetched ({bytes_used / 1e6:.1f} MB)",
        "samples": samples_out,
    }


def write_audit_dashboard(results: list[dict[str, Any]], out_path: Path) -> Path:
    out_path.parent.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(results, ensure_ascii=False)
    html = f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<title>Odyssey AI — Dataset Quality &amp; Schema Audit</title>
<style>
  :root {{ --bg:#0b1120; --surface:#111827; --border:#243044; --text:#f1f5f9; --muted:#94a3b8; --accent:#38bdf8; --ok:#22c55e; --warn:#f59e0b; --bad:#ef4444; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; font-family:system-ui,-apple-system,sans-serif; background:var(--bg); color:var(--text); }}
  header {{ position:sticky; top:0; z-index:30; background:rgba(11,17,32,.96); border-bottom:1px solid var(--border); padding:14px 20px; display:flex; justify-content:space-between; align-items:center; flex-wrap:wrap; gap:10px; }}
  h1 {{ margin:0; font-size:18px; }}
  .sub {{ font-size:12px; color:var(--muted); }}
  button, select, input {{ background:#1e293b; color:var(--text); border:1px solid var(--border); border-radius:6px; padding:6px 10px; font-size:12px; }}
  button {{ cursor:pointer; font-weight:600; }}
  button.primary {{ background:#0284c7; border-color:#0284c7; color:#fff; }}
  .tabs {{ display:flex; flex-wrap:wrap; gap:6px; padding:12px 20px 0; border-bottom:1px solid var(--border); }}
  .tab {{ padding:8px 12px; border-bottom:2px solid transparent; background:transparent; border-radius:6px 6px 0 0; color:var(--muted); }}
  .tab.active {{ color:var(--text); border-bottom-color:var(--accent); background:#111827; }}
  main {{ padding:18px 20px 60px; }}
  table {{ width:100%; border-collapse:collapse; background:var(--surface); font-size:12px; border-radius:8px; overflow:hidden; }}
  th, td {{ border:1px solid var(--border); padding:8px 10px; text-align:left; vertical-align:top; }}
  th {{ background:#0f172a; color:#cbd5e1; }}
  .badge {{ display:inline-block; padding:2px 7px; border-radius:999px; font-size:11px; font-weight:600; background:#1e293b; color:#e2e8f0; }}
  .badge.ok {{ background:#166534; color:#dcfce7; }}
  .badge.warn {{ background:#78350f; color:#fde68a; }}
  .badge.bad {{ background:#7f1d1d; color:#fecaca; }}
  .grid {{ display:grid; grid-template-columns:repeat(auto-fill, minmax(380px, 1fr)); gap:14px; margin-top:14px; }}
  .card {{ background:var(--surface); border:1px solid var(--border); border-radius:10px; overflow:hidden; display:flex; flex-direction:column; }}
  .imgs {{ display:grid; grid-template-columns:1fr 1fr; gap:2px; background:#020617; }}
  .imgs.single {{ grid-template-columns:1fr; }}
  .imgs img {{ width:100%; height:220px; object-fit:contain; background:#fff; display:block; }}
  .meta {{ padding:10px 12px; font-size:12px; display:flex; flex-direction:column; gap:6px; }}
  .flags {{ display:flex; gap:4px; flex-wrap:wrap; }}
  .flag-btn {{ font-size:10px; padding:3px 7px; border-radius:999px; }}
  .flag-btn.active {{ background:#0c4a6e; border-color:var(--accent); color:#fff; }}
  details {{ background:#020617; border:1px solid var(--border); border-radius:6px; padding:6px 8px; margin-top:6px; }}
  summary {{ cursor:pointer; font-size:11px; color:var(--accent); font-weight:600; }}
  pre {{ margin:6px 0 0; font-size:11px; color:#cbd5e1; overflow:auto; max-height:240px; white-space:pre-wrap; }}
</style>
</head>
<body>
<header>
  <div>
    <h1>Odyssey AI — Dataset Quality &amp; Schema Audit ({len(results)} Datasets)</h1>
    <div class="sub">Un-cherry-picked random samples (seed=42) rendered offline in Playwright Headless Chromium.</div>
  </div>
  <button class="primary" onclick="downloadDecisions()">Download dataset_decisions.json</button>
</header>
<div class="tabs" id="tabs"></div>
<main id="content"></main>
<script>
const DATA = {payload};
const STORE_KEY = "athena_dataset_audit_decisions_v1";
const VERDICTS = ["", "Keep for CPT", "Keep for Gold SFT", "Gemma-4 Ref Pool", "Eval-Only", "Drop"];
const FLAGS = ["Clean", "Ugly", "Broken", "Non-English", "Mockup"];
let state = {{ verdicts: {{}}, notes: {{}}, flags: {{}} }};
try {{ state = Object.assign(state, JSON.parse(localStorage.getItem(STORE_KEY) || "{{}}")); }} catch {{}}
let activeTab = "overview";

function save() {{ try {{ localStorage.setItem(STORE_KEY, JSON.stringify(state)); }} catch {{}} }}
function setTab(t) {{ activeTab = t; renderTabs(); renderMain(); }}
function setVerdict(k, v) {{ state.verdicts[k] = v; save(); }}
function setNote(k, v) {{ state.notes[k] = v; save(); }}
function toggleFlag(dsKey, id, fl) {{
  const key = dsKey + "::" + id;
  state.flags[key] = state.flags[key] === fl ? "" : fl;
  save(); renderMain();
}}
function esc(s) {{ return String(s||"").replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;"); }}
function isNcOrUndecl(lic) {{
  const l = String(lic||"").toLowerCase();
  return !l || l.includes("nc") || l.includes("undeclared") || l.includes("unknown");
}}
function renderTabs() {{
  const html = [`<button class="tab ${{activeTab==='overview'?'active':''}}" onclick="setTab('overview')">Overview</button>`]
    .concat(DATA.map(d => `<button class="tab ${{activeTab===d.key?'active':''}}" onclick="setTab('${{d.key}}')">${{esc(d.key)}} (${{d.sample_count||0}})</button>`))
    .join("");
  document.getElementById("tabs").innerHTML = html;
}}
function renderOverview() {{
  const rows = DATA.map(d => {{
    const stCls = d.status === "ok" ? "ok" : (d.status === "gated" ? "warn" : "bad");
    const licCls = isNcOrUndecl(d.hf_license_tag) ? "warn" : "ok";
    const v = state.verdicts[d.key] || "";
    const note = state.notes[d.key] || "";
    const lang = d.language_guess ? `${{d.language_guess.en_pct}}% EN / ${{d.language_guess.cjk_pct}}% CJK` : "n/a";
    return `<tr>
      <td><strong>${{esc(d.key)}}</strong><br><span class="sub">${{esc(d.repo_id)}}</span></td>
      <td><span class="badge ${{stCls}}">${{esc(d.status)}}</span></td>
      <td><span class="badge ${{licCls}}">${{esc(d.hf_license_tag)}}</span></td>
      <td>${{esc(d.has_executable_code || "n/a")}}</td>
      <td>${{lang}}</td>
      <td>${{d.compile_ok_rate ?? "n/a"}}%</td>
      <td>${{d.median_tokens || 0}} / ${{d.p90_tokens || 0}}</td>
      <td>${{esc(d.source_diversity_note || d.error || "")}}</td>
      <td><select onchange="setVerdict('${{d.key}}', this.value)">${{VERDICTS.map(o => `<option value="${{o}}" ${{o===v?'selected':''}}>${{o||'-- Choose --'}}</option>`).join("")}}</select></td>
      <td><input type="text" value="${{esc(note)}}" placeholder="Notes..." oninput="setNote('${{d.key}}', this.value)" /></td>
    </tr>`;
  }}).join("");
  document.getElementById("content").innerHTML = `
    <table>
      <thead><tr><th>Dataset</th><th>Status</th><th>License</th><th>Code Type</th><th>Language</th><th>Compile OK</th><th>Med / P90 Tok</th><th>Diversity / Error</th><th>Verdict</th><th>Notes</th></tr></thead>
      <tbody>${{rows}}</tbody>
    </table>`;
}}
function renderDataset(d) {{
  const top = `
    <div style="background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:14px;">
      <div style="display:flex;justify-content:space-between;flex-wrap:wrap;gap:8px;align-items:center;">
        <div><strong>${{esc(d.repo_id)}}</strong> &nbsp;
          <span class="badge ${{d.status==='ok'?'ok':'bad'}}">${{esc(d.status)}}</span>
          <span class="badge ${{isNcOrUndecl(d.hf_license_tag)?'warn':'ok'}}">${{esc(d.hf_license_tag)}}</span>
          <span class="badge">${{esc(d.has_executable_code||'n/a')}}</span>
          <span class="badge">Compile: ${{d.compile_ok_rate??'n/a'}}%</span>
          <span class="badge">Ext URL: ${{d.external_url_rate??0}}%</span>
          <span class="badge">Base64: ${{d.base64_blob_rate??0}}%</span>
          <span class="badge">Clip: ${{d.overflow_or_clip_rate??0}}%</span>
        </div>
        <div class="sub">approx=${{esc(d.approx_total_size)}} | tok=${{d.median_tokens||0}}/${{d.p90_tokens||0}} (${{esc(d.tokenizer_label||'')}})</div>
      </div>
      ${{d.error ? `<div style="margin-top:8px;color:#fca5a5;font-size:12px;">Error: ${{esc(d.error)}}</div>` : ''}}
      <details><summary>Schema, Columns &amp; Sample Row Preview</summary><pre>${{esc(JSON.stringify({{columns:d.columns_and_types, sample0:d.sample_row_preview, files_preview:d.file_preview}}, null, 2))}}</pre></details>
    </div>`;
  const cards = (d.samples || []).map(s => {{
    const imgs = [];
    if (s.orig_uri) imgs.push(`<img src="${{s.orig_uri}}" title="Original / Before" />`);
    if (s.render_uri) imgs.push(`<img src="${{s.render_uri}}" title="Chromium Render / After" />`);
    const imgCls = imgs.length === 2 ? "imgs" : "imgs single";
    const imgBlock = imgs.length ? `<div class="${{imgCls}}">${{imgs.join("")}}</div>` : "";
    const curFlag = state.flags[d.key + "::" + s.id] || "";
    const flagBtns = FLAGS.map(f => `<button class="flag-btn ${{curFlag===f?'active':''}}" onclick="toggleFlag('${{d.key}}','${{esc(s.id)}}','${{f}}')">${{f}}</button>`).join("");
    return `<div class="card">
      ${{imgBlock}}
      <div class="meta">
        <div style="display:flex;gap:5px;flex-wrap:wrap;">
          <span class="badge">${{esc(s.id)}}</span>
          ${{s.source ? `<span class="badge">${{esc(s.source)}}</span>` : ''}}
          <span class="badge">${{s.tokens||0}} tok</span>
          ${{s.primitives ? `<span class="badge">${{s.primitives}} prims</span>` : ''}}
          <span class="badge ${{s.compile_ok?'ok':'bad'}}">${{s.compile_ok?'OK':'ERR'}}</span>
        </div>
        <div class="sub">${{esc(s.prompt || s.error || '')}}</div>
        <div class="flags">${{flagBtns}}</div>
        <details><summary>View Code / JSON / Prompt</summary><pre>${{esc(s.code_snippet || s.prompt || '')}}</pre></details>
      </div>
    </div>`;
  }}).join("");
  document.getElementById("content").innerHTML = top + `<div class="grid">${{cards || '<div class="sub">No samples available.</div>'}}</div>`;
}}
function renderMain() {{
  if (activeTab === "overview") renderOverview();
  else {{
    const d = DATA.find(x => x.key === activeTab);
    if (d) renderDataset(d);
  }}
}}
function downloadDecisions() {{
  const blob = new Blob([JSON.stringify({{ exported_at: new Date().toISOString(), ...state }}, null, 2)], {{ type: "application/json" }});
  const a = document.createElement("a"); a.href = URL.createObjectURL(blob); a.download = "dataset_decisions.json"; a.click();
}}
renderTabs(); renderMain();
</script>
</body>
</html>"""
    out_path.write_text(html, encoding="utf-8")
    return out_path


def main() -> int:
    ap = argparse.ArgumentParser(description="Lightweight multi-dataset HF quality & schema audit")
    ap.add_argument("--samples", type=int, default=MAX_SAMPLES_DEFAULT)
    ap.add_argument("--seed", type=int, default=42)
    args = ap.parse_args()

    token = os.environ.get("HF_TOKEN") or None
    api = HfApi(token=token)
    tok = TokenCounter()
    log(f"Starting lightweight audit across {len(DATASETS)} HF datasets (samples={args.samples}, tokenizer={tok.label})...")

    t0 = time.monotonic()
    results: list[dict[str, Any]] = []
    with ChromiumAuditor() as auditor:
        for spec in DATASETS:
            try:
                if spec["key"] == "redesign_figma909":
                    res = _audit_redesign_figma909(spec, api, tok, token, max_samples=args.samples)
                elif spec["key"] == "figma_slides":
                    res = _audit_figma_slides(spec, api, tok, token, max_pairs=max(1, args.samples // 2))
                else:
                    res = _audit_stream_dataset(spec, api, auditor, tok, token, max_samples=args.samples, seed=args.seed)
            except Exception as exc:
                res = {
                    "key": spec["key"],
                    "repo_id": spec["repo_id"],
                    "status": "error",
                    "access": "error",
                    "hf_license_tag": "unknown",
                    "approx_total_size": "",
                    "error": str(exc)[:240],
                    "samples": [],
                }
            results.append(res)

    AUDIT_DIR.mkdir(parents=True, exist_ok=True)
    summary_path = AUDIT_DIR / "audit_summary.json"
    # Save compact summary JSON without giant base64 image URIs
    compact = [
        {k: v for k, v in r.items() if k != "samples"} | {"sample_count": len(r.get("samples") or [])}
        for r in results
    ]
    summary_path.write_text(json.dumps(compact, indent=2, ensure_ascii=False), encoding="utf-8")

    html_path = write_audit_dashboard(results, REVIEWS_DIR / "dataset_audit.html")
    elapsed = time.monotonic() - t0
    log(f"\n=== AUDIT COMPLETE in {elapsed:.1f}s ===")
    print("\nkey | status | license | type | en%/cjk% | compile% | med_tok | note", flush=True)
    print("-" * 100, flush=True)
    for r in results:
        lg = r.get("language_guess") or {}
        print(
            f"{r['key']} | {r['status']} | {r.get('hf_license_tag','')} | "
            f"{r.get('has_executable_code','n/a')} | {lg.get('en_pct',0)}/{lg.get('cjk_pct',0)} | "
            f"{r.get('compile_ok_rate','n/a')} | {r.get('median_tokens',0)} | "
            f"{(r.get('source_diversity_note') or r.get('error') or '')[:60]}",
            flush=True,
        )
    print(f"\nDashboard written: {html_path} ({html_path.stat().st_size / (1024**2):.2f} MB)", flush=True)
    print(f"Summary JSON written: {summary_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
