"""Takumi persistent worker pool, style-preserving Negative Hygiene Filter (H1-H8), and defect overlays."""

from __future__ import annotations

import json
import subprocess
import threading
import time
from pathlib import Path
from typing import Any, Optional

import numpy as np
from PIL import Image, ImageDraw

from collections import Counter

from .canonicalize import CanonicalizeResult, TokenCounter, canonicalize_html, canonicalize_svg
from .progress import ProgressTracker
from .schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode

WORKER_MJS = Path(__file__).resolve().parents[1] / "render_worker" / "worker.mjs"


# ---------------------------------------------------------------------------
# Persistent Node.js Takumi Worker Process
# ---------------------------------------------------------------------------

class TakumiWorkerClient:
    """Manages one persistent `worker.mjs` process with automatic recycling & hang recovery."""

    def __init__(self, recycle_every: int = 2000, timeout_ms: int = 5000):
        self.recycle_every = recycle_every
        self.timeout_ms = timeout_ms
        self._proc: Optional[subprocess.Popen[str]] = None
        self._lock = threading.Lock()
        self._jobs_done = 0
        self._seq = 0
        self._start()

    def _start(self) -> None:
        self.close()
        self._proc = subprocess.Popen(
            ["node", "--expose-gc", str(WORKER_MJS)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self._jobs_done = 0

    def _request(self, payload: dict[str, Any]) -> dict[str, Any]:
        with self._lock:
            if self._proc is None or self._proc.poll() is not None or self._jobs_done >= self.recycle_every:
                self._start()
            assert self._proc is not None and self._proc.stdin is not None and self._proc.stdout is not None
            self._seq += 1
            payload.setdefault("id", f"j{self._seq}")
            payload.setdefault("timeout_ms", self.timeout_ms)
            try:
                self._proc.stdin.write(json.dumps(payload) + "\n")
                self._proc.stdin.flush()
                line = self._proc.stdout.readline()
                if not line:
                    err = self._proc.stderr.read() if self._proc.stderr else ""
                    raise RuntimeError(f"Takumi worker exited unexpectedly: {err[:300]}")
                resp = json.loads(line)
                self._jobs_done += 1
                return resp
            except Exception as exc:
                self._start()
                return {"id": payload.get("id"), "ok": False, "error": str(exc)}

    def svgo(self, svg: str) -> str:
        resp = self._request({"op": "svgo", "svg": svg})
        if resp.get("ok") and resp.get("svg"):
            return str(resp["svg"])
        return svg

    def render(
        self,
        html: str,
        width: int,
        height: int,
        output_png_path: Optional[str | Path] = None,
        save_512_png_path: Optional[str | Path] = None,
        want_paint_tree: bool = True,
        want_svg: bool = False,
        asset_root: Optional[str | Path] = None,
        auto_height: bool = False,
        min_height: int = 360,
        max_height: int = 1200,
        css: Optional[list[str]] = None,
        color_scheme: str = "light",
    ) -> dict[str, Any]:
        return self._request(
            {
                "html": html,
                "width": int(width),
                "height": int(height),
                "auto_height": bool(auto_height),
                "min_height": int(min_height),
                "max_height": int(max_height),
                "output_png_path": str(output_png_path) if output_png_path else None,
                "save_512_png_path": str(save_512_png_path) if save_512_png_path else None,
                "want_paint_tree": want_paint_tree,
                "want_svg": want_svg,
                "asset_root": str(asset_root) if asset_root else None,
                "css": css or [],
                "color_scheme": color_scheme,
            }
        )

    def close(self) -> None:
        if self._proc is not None:
            try:
                if self._proc.poll() is None:
                    self._proc.stdin.write('{"id":"bye","op":"shutdown"}\n')  # type: ignore[union-attr]
                    self._proc.stdin.flush()  # type: ignore[union-attr]
                    self._proc.wait(timeout=2)
            except Exception:
                try:
                    self._proc.kill()
                except Exception:
                    pass
            self._proc = None

    def __enter__(self) -> "TakumiWorkerClient":
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()


# ---------------------------------------------------------------------------
# Color / Geometry / WCAG Helpers
# ---------------------------------------------------------------------------

def _srgb_channel_to_linear(c: float) -> float:
    x = max(0.0, min(1.0, c / 255.0))
    return x / 12.92 if x <= 0.03928 else ((x + 0.055) / 1.055) ** 2.4


def relative_luminance(rgb: tuple[float, float, float]) -> float:
    r, g, b = rgb
    return (
        0.2126 * _srgb_channel_to_linear(r)
        + 0.7152 * _srgb_channel_to_linear(g)
        + 0.0722 * _srgb_channel_to_linear(b)
    )


def wcag_contrast_ratio(rgb1: tuple[float, float, float], rgb2: tuple[float, float, float]) -> float:
    l1 = relative_luminance(rgb1)
    l2 = relative_luminance(rgb2)
    hi, lo = max(l1, l2), min(l1, l2)
    return (hi + 0.05) / (lo + 0.05)


def box_iou(a: dict[str, float], b: dict[str, float]) -> float:
    ax1, ay1, ax2, ay2 = a["x"], a["y"], a["x"] + a["w"], a["y"] + a["h"]
    bx1, by1, bx2, by2 = b["x"], b["y"], b["x"] + b["w"], b["y"] + b["h"]
    ix1, iy1 = max(ax1, bx1), max(ay1, by1)
    ix2, iy2 = min(ax2, bx2), min(ay2, by2)
    iw, ih = max(0.0, ix2 - ix1), max(0.0, iy2 - iy1)
    inter = iw * ih
    if inter <= 0.0:
        return 0.0
    area_a = max(0.0, a["w"]) * max(0.0, a["h"])
    area_b = max(0.0, b["w"]) * max(0.0, b["h"])
    union = area_a + area_b - inter
    return inter / union if union > 0.0 else 0.0


def _sample_bg_median_rgb(img_arr: Optional[np.ndarray], box: dict[str, float]) -> Optional[tuple[float, float, float]]:
    if img_arr is None or img_arr.size == 0:
        return None
    H, W = img_arr.shape[:2]
    x1 = max(0, min(W - 1, int(box["x"])))
    y1 = max(0, min(H - 1, int(box["y"])))
    x2 = max(x1 + 1, min(W, int(box["x"] + box["w"])))
    y2 = max(y1 + 1, min(H, int(box["y"] + box["h"])))
    # Sample thin 2px border ring around the text run box so text strokes don't bias background
    ox1 = max(0, x1 - 4)
    oy1 = max(0, y1 - 4)
    ox2 = min(W, x2 + 4)
    oy2 = min(H, y2 + 4)
    ring_pixels = []
    if oy1 < y1:
        ring_pixels.append(img_arr[oy1:y1, ox1:ox2, :3].reshape(-1, 3))
    if y2 < oy2:
        ring_pixels.append(img_arr[y2:oy2, ox1:ox2, :3].reshape(-1, 3))
    if ox1 < x1:
        ring_pixels.append(img_arr[y1:y2, ox1:x1, :3].reshape(-1, 3))
    if x2 < ox2:
        ring_pixels.append(img_arr[y1:y2, x2:ox2, :3].reshape(-1, 3))
    if not ring_pixels:
        patch = img_arr[y1:y2, x1:x2, :3].reshape(-1, 3)
    else:
        patch = np.concatenate(ring_pixels, axis=0)
    if patch.shape[0] == 0:
        return None
    med = np.median(patch, axis=0)
    return (float(med[0]), float(med[1]), float(med[2]))


# ---------------------------------------------------------------------------
# Negative Hygiene Filter (Style-Preserving! ZERO Scalar Beauty Scores!)
# ---------------------------------------------------------------------------

def evaluate_hygiene(
    record_domain: str,
    code_format: str,
    canon: CanonicalizeResult,
    render_ok: bool,
    render_error: str,
    img_arr: Optional[np.ndarray],
    paint_tree: Optional[dict[str, Any]],
    cfg_hygiene: dict[str, Any],
) -> tuple[str, str, dict[str, Any]]:
    """Evaluate checks H1..H8. Returns `(bucket, reason_code, details_dict)`."""
    details: dict[str, Any] = {"defects": []}

    # H1_COMPILE
    if not render_ok or not paint_tree:
        details["error"] = render_error or "compile failed"
        return Bucket.QUARANTINED_COMPILE_ERROR.value, ReasonCode.H1_COMPILE.value, details
    max_uncovered = float(cfg_hygiene.get("H1_max_uncovered_char_ratio", 0.10))
    if float(paint_tree.get("uncovered_ratio", 0.0)) > max_uncovered:
        details["uncovered_ratio"] = paint_tree.get("uncovered_ratio")
        return Bucket.QUARANTINED_COMPILE_ERROR.value, ReasonCode.H1_COMPILE.value, details

    # H3_BASE64_EXT (check before visual heuristics so wrapped bitmaps never pass)
    if canon.has_base64_raster or canon.has_external_url:
        details["has_base64_raster"] = canon.has_base64_raster
        details["external_urls"] = canon.external_urls
        return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H3_BASE64_EXT.value, details

    # H7_SVG_GARBAGE (for vector-only assets — evaluate before H2_BLANK so noisy micro-dots get accurate reason code)
    if code_format == "svg":
        is_diagram = record_domain in {"math_diagram", "technical_scientific"}
        max_prims = int(
            cfg_hygiene.get("H7_max_diagram_primitives", 600)
            if is_diagram
            else cfg_hygiene.get("H7_max_svg_primitives", 400)
        )
        min_med_bbox = float(cfg_hygiene.get("H7_autotrace_median_bbox_px", 6.0))
        if canon.svg_empty:
            details["svg_empty"] = True
            return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H7_SVG_GARBAGE.value, details
        if canon.svg_primitive_count > max_prims and canon.svg_median_bbox_px < min_med_bbox:
            details["svg_primitive_count"] = canon.svg_primitive_count
            details["svg_median_bbox_px"] = canon.svg_median_bbox_px
            return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H7_SVG_GARBAGE.value, details

    # H2_BLANK (only flag single-color dominance when no text runs are present, so minimalist text layouts aren't misclassified)
    text_runs = paint_tree.get("text_runs") or []
    has_visible_text = any(str(r.get("text", "")).strip() for r in text_runs)
    if img_arr is not None and img_arr.size > 0:
        rgb = img_arr[:, :, :3].astype(np.float32)
        pixel_std = float(np.std(rgb))
        min_std = float(cfg_hygiene.get("H2_min_pixel_stddev", 2.0))
        q = (rgb // 16).astype(np.int32)
        packed = (q[:, :, 0] << 8) + (q[:, :, 1] << 4) + q[:, :, 2]
        _, counts = np.unique(packed, return_counts=True)
        dom_frac = float(counts.max() / packed.size)
        max_dom = float(cfg_hygiene.get("H2_max_single_color_fraction", 0.98))
        details["pixel_stddev"] = round(pixel_std, 3)
        details["single_color_fraction"] = round(dom_frac, 4)
        if pixel_std < min_std or (dom_frac > max_dom and not has_visible_text):
            return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H2_BLANK.value, details

    # H4_TEXT_CLIP
    clip_tol = float(cfg_hygiene.get("H4_clip_tolerance_px", 4.0))
    bg_disp_min_fs = float(cfg_hygiene.get("H4_bg_display_min_font_px", 96.0))
    bg_disp_max_op = float(cfg_hygiene.get("H4_bg_display_max_opacity", 0.25))
    clipped_boxes: list[dict[str, Any]] = []
    for run in text_runs:
        if not str(run.get("text", "")).strip():
            continue
        fs = float(run.get("font_size", 16.0))
        op = float(run.get("opacity", 1.0))
        if run.get("is_bg_display") or (fs >= bg_disp_min_fs and op <= bg_disp_max_op):
            continue  # Style-preserving exception: decorative background watermark/display type
        cb = run.get("clip_box")
        if not cb:
            continue
        rx, ry, rw, rh = float(run["x"]), float(run["y"]), float(run["w"]), float(run["h"])
        cx, cy, cw, ch = float(cb["x"]), float(cb["y"]), float(cb["w"]), float(cb["h"])
        over_l = cx - rx
        over_t = cy - ry
        over_r = (rx + rw) - (cx + cw)
        over_b = (ry + rh) - (cy + ch)
        max_over = max(over_l, over_t, over_r, over_b)
        if max_over > clip_tol:
            clipped_boxes.append(
                {
                    "check": "H4_TEXT_CLIP",
                    "text": str(run.get("text", ""))[:40],
                    "x": rx, "y": ry, "w": rw, "h": rh,
                    "overflow_px": round(max_over, 2),
                }
            )
    if clipped_boxes:
        details["defects"].extend(clipped_boxes)
        return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H4_TEXT_CLIP.value, details

    # H5_TEXT_COLLIDE (ONLY distinct visible body/label text runs fontSize < 48px!)
    body_max_fs = float(cfg_hygiene.get("H5_body_max_font_px", 48.0))
    max_iou = float(cfg_hygiene.get("H5_max_text_iou", 0.12))
    min_vis_op = float(cfg_hygiene.get("H6_min_visible_opacity", 0.30))
    body_runs = [
        r for r in text_runs
        if str(r.get("text", "")).strip()
        and float(r.get("font_size", 16.0)) < body_max_fs
        and float(r.get("opacity", 1.0)) >= min_vis_op
        and not r.get("is_bg_display")
        and float(r.get("w", 0.0)) > 1.0
        and float(r.get("h", 0.0)) > 1.0
    ]
    colliding_boxes: list[dict[str, Any]] = []
    for i in range(len(body_runs)):
        a = body_runs[i]
        for j in range(i + 1, len(body_runs)):
            b = body_runs[j]
            # Never compare runs belonging to the exact same paragraph text node (normal inline wrap/spacing)
            if a.get("node_id") == b.get("node_id"):
                continue
            iou = box_iou(a, b)
            if iou > max_iou:
                colliding_boxes.append(
                    {
                        "check": "H5_TEXT_COLLIDE",
                        "text_a": str(a.get("text", ""))[:30],
                        "text_b": str(b.get("text", ""))[:30],
                        "x": a["x"], "y": a["y"], "w": a["w"], "h": a["h"],
                        "x2": b["x"], "y2": b["y"], "w2": b["w"], "h2": b["h"],
                        "iou": round(iou, 3),
                    }
                )
    if colliding_boxes:
        details["defects"].extend(colliding_boxes)
        return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H5_TEXT_COLLIDE.value, details

    # H6_CONTRAST (body copy < 24px vs sampled median bg pixels / resolved bg fill)
    c_body_max_fs = float(cfg_hygiene.get("H6_body_max_font_px", 24.0))
    min_wcag = float(cfg_hygiene.get("H6_min_wcag_contrast", 3.0))
    low_contrast_boxes: list[dict[str, Any]] = []
    for run in text_runs:
        if not str(run.get("text", "")).strip():
            continue
        fs = float(run.get("font_size", 16.0))
        op = float(run.get("opacity", 1.0))
        if fs >= c_body_max_fs or op < min_vis_op or run.get("has_stroke") or run.get("is_bg_display"):
            continue
        fg = run.get("color") or {"r": 0, "g": 0, "b": 0, "a": 1}
        fg_rgb = (float(fg.get("r", 0)), float(fg.get("g", 0)), float(fg.get("b", 0)))
        bg_rgb = None
        if run.get("bg_color") and float(run["bg_color"].get("a", 0)) >= 0.7:
            bc = run["bg_color"]
            bg_rgb = (float(bc.get("r", 255)), float(bc.get("g", 255)), float(bc.get("b", 255)))
        elif img_arr is not None:
            bg_rgb = _sample_bg_median_rgb(img_arr, run)
        if bg_rgb is None:
            continue
        ratio = wcag_contrast_ratio(fg_rgb, bg_rgb)
        if ratio < min_wcag:
            low_contrast_boxes.append(
                {
                    "check": "H6_CONTRAST",
                    "text": str(run.get("text", ""))[:40],
                    "x": run["x"], "y": run["y"], "w": run["w"], "h": run["h"],
                    "contrast": round(ratio, 2),
                }
            )
    if low_contrast_boxes:
        details["defects"].extend(low_contrast_boxes)
        return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H6_CONTRAST.value, details

    # H8_TOKEN_BUDGET
    min_tok = int(cfg_hygiene.get("H8_min_tokens", 25))
    max_tok = int(cfg_hygiene.get("H8_max_tokens", 3072))
    long_max_tok = int(cfg_hygiene.get("H8_long_ctx_max_tokens", 4096))
    details["token_count"] = canon.token_count
    if canon.token_count < min_tok or canon.token_count > long_max_tok:
        return Bucket.QUARANTINED_HYGIENE.value, ReasonCode.H8_TOKEN_BUDGET.value, details
    if max_tok < canon.token_count <= long_max_tok:
        return Bucket.ACCEPTED.value, ReasonCode.H8_LONG_CTX_RESERVE.value, details

    return Bucket.ACCEPTED.value, ReasonCode.OK.value, details


# ---------------------------------------------------------------------------
# Visual Overlay Renderer (Gate A paint-tree boxes & Gate B red defect boxes)
# ---------------------------------------------------------------------------

def render_overlay(
    png_path: str | Path,
    paint_tree: Optional[dict[str, Any]],
    hygiene_details: Optional[dict[str, Any]],
    out_path: str | Path,
    mode: str = "paint_tree",
) -> None:
    out_fp = Path(out_path)
    out_fp.parent.mkdir(parents=True, exist_ok=True)
    base = Image.open(png_path).convert("RGBA")
    overlay = Image.new("RGBA", base.size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)

    if mode == "paint_tree" and paint_tree:
        for node in paint_tree.get("nodes") or []:
            x, y, w, h = node.get("x", 0), node.get("y", 0), node.get("w", 0), node.get("h", 0)
            if w <= 1 or h <= 1:
                continue
            color = (56, 189, 248, 170)  # box = cyan
            if node.get("has_image"):
                color = (34, 197, 94, 190)  # image = green
            elif node.get("type") == "text":
                color = (245, 158, 11, 210)  # text = amber
            draw.rectangle([x, y, x + w, y + h], outline=color, width=2)
        for run in paint_tree.get("text_runs") or []:
            x, y, w, h = run.get("x", 0), run.get("y", 0), run.get("w", 0), run.get("h", 0)
            draw.rectangle([x, y, x + w, y + h], outline=(239, 68, 68, 160), width=1)
    elif mode == "hygiene" and hygiene_details:
        for d in hygiene_details.get("defects") or []:
            x, y, w, h = d.get("x", 0), d.get("y", 0), d.get("w", 0), d.get("h", 0)
            draw.rectangle([x, y, x + w, y + h], fill=(239, 68, 68, 55), outline=(220, 38, 38, 255), width=3)
            if "x2" in d:
                x2, y2, w2, h2 = d["x2"], d["y2"], d["w2"], d["h2"]
                draw.rectangle([x2, y2, x2 + w2, y2 + h2], fill=(249, 115, 22, 55), outline=(234, 88, 12, 255), width=3)

    merged = Image.alpha_composite(base, overlay).convert("RGB")
    merged.save(out_fp, format="PNG")


def compile_and_verify_records(
    records: list[CanonicalRecord],
    workdir: str | Path,
    cfg: dict[str, Any],
    worker: TakumiWorkerClient,
    token_counter: TokenCounter,
    audit: Optional[AuditLogger] = None,
    compile_odyssey_gfx: bool = False,
    make_paint_overlay: bool = False,
    progress_desc: Optional[str] = None,
    log_every: int = 25,
) -> list[CanonicalRecord]:
    """Canonicalize, compile via Takumi, run Negative Hygiene (H1..H8), and write thumbs/overlays."""
    wd = Path(workdir)
    previews_dir = wd / "previews"
    quarantine_dir = wd / "quarantine"
    cfg_hyg = cfg.get("hygiene", {})
    out: list[CanonicalRecord] = []

    bucket_counts: Counter[str] = Counter()
    reason_counts: Counter[str] = Counter()
    render_ms_total = 0.0
    render_n = 0
    desc = progress_desc or "[compile+hygiene]"

    with ProgressTracker(desc, total=len(records), unit="item", log_every=log_every) as pbar:
        for rec in records:
            if rec.code_format == "code_text":
                rec.token_count = token_counter.count(rec.canonical_code)
                bucket_counts[rec.bucket] += 1
                reason_counts[rec.reason_code] += 1
                out.append(rec)
                avg_ms = round(render_ms_total / render_n, 1) if render_n else 0.0
                pbar.update(
                    1,
                    {
                        "ok": bucket_counts[Bucket.ACCEPTED.value],
                        "quar": bucket_counts[Bucket.QUARANTINED_HYGIENE.value],
                        "err": bucket_counts[Bucket.QUARANTINED_COMPILE_ERROR.value],
                        "ms": avg_ms,
                    },
                )
                continue

            # Already quarantined at adapter ingest stage
            if rec.bucket != Bucket.ACCEPTED.value:
                bucket_counts[rec.bucket] += 1
                reason_counts[rec.reason_code] += 1
                out.append(rec)
                avg_ms = round(render_ms_total / render_n, 1) if render_n else 0.0
                pbar.update(
                    1,
                    {
                        "ok": bucket_counts[Bucket.ACCEPTED.value],
                        "quar": bucket_counts[Bucket.QUARANTINED_HYGIENE.value],
                        "err": bucket_counts[Bucket.QUARANTINED_COMPILE_ERROR.value],
                        "ms": avg_ms,
                    },
                )
                continue

            if rec.code_format == "svg":
                canon = canonicalize_svg(
                    rec.canonical_code,
                    svgo_fn=worker.svgo,
                    token_counter=token_counter,
                    compile_odyssey_gfx=compile_odyssey_gfx,
                    min_ssim=float(cfg.get("odyssey_gfx_min_ssim", 0.96)),
                )
            else:
                canon = canonicalize_html(
                    rec.canonical_code,
                    width=rec.width,
                    height=rec.height,
                    token_counter=token_counter,
                )

            rec.canonical_code = canon.code
            rec.token_count = canon.token_count
            rec.code_sha256 = canon.code_sha256
            rec.svg_primitive_count = canon.svg_primitive_count
            rec.svg_refit_used = canon.svg_refit_used
            rec.svg_refit_ssim = canon.svg_refit_ssim

            # Pre-compile fast-fail guard (never invoke Takumi on base64 blobs, empty SVGs, or massive outliers!)
            min_tok = int(cfg_hyg.get("H8_min_tokens", 25))
            long_max_tok = int(cfg_hyg.get("H8_long_ctx_max_tokens", 4096))
            pre_fail: Optional[tuple[str, str, dict[str, Any]]] = None
            if canon.has_base64_raster or canon.has_external_url:
                pre_fail = (
                    Bucket.QUARANTINED_HYGIENE.value,
                    ReasonCode.H3_BASE64_EXT.value,
                    {"pre_compile": True, "has_base64_raster": canon.has_base64_raster, "external_urls": canon.external_urls},
                )
            elif canon.token_count > long_max_tok or canon.token_count < min_tok:
                pre_fail = (
                    Bucket.QUARANTINED_HYGIENE.value,
                    ReasonCode.H8_TOKEN_BUDGET.value,
                    {"pre_compile": True, "token_count": canon.token_count},
                )
            elif rec.code_format == "svg" and canon.svg_empty:
                pre_fail = (
                    Bucket.QUARANTINED_HYGIENE.value,
                    ReasonCode.H7_SVG_GARBAGE.value,
                    {"pre_compile": True, "svg_empty": True},
                )
            if pre_fail is not None:
                rec.bucket, rec.reason_code, pre_details = pre_fail
                rec.hygiene_details_json = json.dumps(pre_details)
                if audit:
                    audit.log(rec.sample_id, rec.source_name, rec.bucket, rec.reason_code, "pre_compile", {"token_count": rec.token_count})
                bucket_counts[rec.bucket] += 1
                reason_counts[rec.reason_code] += 1
                out.append(rec)
                avg_ms = round(render_ms_total / render_n, 1) if render_n else 0.0
                pbar.update(
                    1,
                    {
                        "ok": bucket_counts[Bucket.ACCEPTED.value],
                        "quar": bucket_counts[Bucket.QUARANTINED_HYGIENE.value],
                        "err": bucket_counts[Bucket.QUARANTINED_COMPILE_ERROR.value],
                        "ms": avg_ms,
                    },
                )
                continue

            native_png = previews_dir / rec.source_name / f"{rec.sample_id}.png"
            png_512 = previews_dir / rec.source_name / f"{rec.sample_id}_512.png"

            # Smart viewport framing: full pages -> 1280x800, standalone components -> 1024xauto clamped [360, 1200]
            use_auto_h = False
            render_w = rec.width or 512
            render_h = rec.height
            color_scheme = "light"
            if rec.code_format == "html_tailwind":
                meta = {}
                try:
                    meta = json.loads(rec.raw_metadata_json or "{}")
                except Exception:
                    meta = {}
                color_scheme = str(meta.get("color_scheme") or "light")
                if meta.get("is_full_page") is True:
                    render_w, render_h = 1280, 800
                elif meta.get("is_full_page") is False or (rec.height == 0):
                    render_w, render_h = min(960, rec.width or 960), 0
                    use_auto_h = True
                elif render_h <= 0:
                    render_w, render_h = 960, 0
                    use_auto_h = True

            t0 = time.monotonic()
            resp = worker.render(
                html=rec.canonical_code,
                width=render_w,
                height=render_h,
                output_png_path=native_png,
                save_512_png_path=png_512,
                want_paint_tree=True,
                asset_root=wd / "assets",
                auto_height=use_auto_h,
                min_height=220,
                max_height=1200,
                color_scheme=color_scheme,
            )
            if resp.get("ok") and resp.get("height"):
                rec.width = int(resp.get("width") or render_w)
                rec.height = int(resp["height"])
            render_ms_total += (time.monotonic() - t0) * 1000.0
            render_n += 1

            render_ok = bool(resp.get("ok"))
            render_err = str(resp.get("error") or "")
            pt = resp.get("paint_tree_summary") if render_ok else None
            img_arr = None
            if render_ok and native_png.exists():
                rec.preview_native_path = str(native_png.relative_to(wd))
                rec.preview_512_path = str(png_512.relative_to(wd)) if png_512.exists() else ""
                img_arr = np.asarray(Image.open(native_png).convert("RGB"))
            rec.letterbox_json = json.dumps(resp.get("letterbox") or {})
            rec.font_substitutions_json = json.dumps(resp.get("font_substitutions") or [])
            rec.paint_tree_json = json.dumps(pt) if pt else ""

            bucket, reason, details = evaluate_hygiene(
                record_domain=rec.domain,
                code_format=rec.code_format,
                canon=canon,
                render_ok=render_ok,
                render_error=render_err,
                img_arr=img_arr,
                paint_tree=pt,
                cfg_hygiene=cfg_hyg,
            )
            rec.bucket = bucket
            rec.reason_code = reason
            rec.hygiene_details_json = json.dumps(details)
            if reason == ReasonCode.H8_LONG_CTX_RESERVE.value:
                rec.split_assigned = "long_ctx_reserve"

            if render_ok and native_png.exists():
                # Optional ground-truth vs Takumi SSIM parity check (web_section_extractor & vlm_raster_to_code)
                ov_handled = False
                try:
                    raw_meta = json.loads(rec.raw_metadata_json or "{}")
                    chrom_rel = raw_meta.get("chromium_gt_path") or ""
                    src_raster_rel = raw_meta.get("source_raster_path") or ""
                    gt_rel = chrom_rel or src_raster_rel
                    if gt_rel and (wd / gt_rel).exists():
                        from .adapters.web_section_extractor import compute_ssim_parity
                        ssim_score = compute_ssim_parity(wd / gt_rel, native_png)
                        details["source_ssim"] = ssim_score
                        if chrom_rel:
                            details["chromium_ssim"] = ssim_score
                        min_ssim = float(raw_meta.get("min_ssim", -1.0))
                        if (
                            min_ssim > 0
                            and bucket == Bucket.ACCEPTED.value
                            and (ssim_score < 0 or ssim_score < min_ssim)
                        ):
                            bucket = Bucket.QUARANTINED_HYGIENE.value
                            reason = ReasonCode.LOW_SSIM_FIDELITY.value
                            details["min_ssim"] = min_ssim
                            rec.bucket = bucket
                            rec.reason_code = reason
                        rec.hygiene_details_json = json.dumps(details)
                        if bucket == Bucket.ACCEPTED.value or reason == ReasonCode.LOW_SSIM_FIDELITY.value:
                            # Gate A/B/C side-by-side: left = Ground Truth / Source Raster, right = Takumi re-render
                            rec.overlay_path = str(native_png.relative_to(wd))
                            rec.preview_native_path = gt_rel
                            ov_handled = True
                except Exception:
                    ov_handled = False

                if not ov_handled:
                    if bucket != Bucket.ACCEPTED.value:
                        ov_path = quarantine_dir / reason / f"{rec.sample_id}_defect.png"
                        render_overlay(native_png, pt, details, ov_path, mode="hygiene")
                        rec.overlay_path = str(ov_path.relative_to(wd))
                    elif make_paint_overlay:
                        ov_path = previews_dir / rec.source_name / f"{rec.sample_id}_overlay.png"
                        render_overlay(native_png, pt, details, ov_path, mode="paint_tree")
                        rec.overlay_path = str(ov_path.relative_to(wd))

            if audit:
                audit.log(rec.sample_id, rec.source_name, rec.bucket, rec.reason_code, "compile", {"token_count": rec.token_count})
            bucket_counts[rec.bucket] += 1
            reason_counts[rec.reason_code] += 1
            out.append(rec)
            avg_ms = round(render_ms_total / render_n, 1) if render_n else 0.0
            pbar.update(
                1,
                {
                    "ok": bucket_counts[Bucket.ACCEPTED.value],
                    "quar": bucket_counts[Bucket.QUARANTINED_HYGIENE.value],
                    "err": bucket_counts[Bucket.QUARANTINED_COMPILE_ERROR.value],
                    "ms": avg_ms,
                },
            )

        top_reasons = ", ".join(f"{k}:{v}" for k, v in reason_counts.most_common(5))
        avg_ms = round(render_ms_total / render_n, 1) if render_n else 0.0
        pbar.close(
            f"accepted={bucket_counts[Bucket.ACCEPTED.value]} "
            f"hygiene_quar={bucket_counts[Bucket.QUARANTINED_HYGIENE.value]} "
            f"compile_err={bucket_counts[Bucket.QUARANTINED_COMPILE_ERROR.value]} "
            f"avg={avg_ms}ms/img | reasons=[{top_reasons}]"
        )

    return out
