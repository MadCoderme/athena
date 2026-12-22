"""End-to-end 2-turn Master Study pipeline with optional HF image pre-fetch,
multi-model bake-off, Playwright Chromium DOM verification, and atomic HF checkpointing.
"""

from __future__ import annotations

import base64
import concurrent.futures
import io
import json
import os
import time
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Optional

from PIL import Image

from .chromium_renderer import ChromiumRenderer
from .hf_ckpt import MasterStudyCheckpointer, atomic_write_json
from .parse_output import extract_plan_canvas, parse_master_study_response, parse_multi_design_detection
from .prompts import (
    build_multi_design_detect_prompt,
    build_turn1_prompt,
    build_turn2_critique_prompt,
    build_turn3_repair_prompt,
    load_pinned_font_families,
)
from .review_ui import write_bakeoff_html, write_single_model_review_html
from .server_manager import ChatResult, LlamaServerManager, chat_completion, log

IMAGE_EXTS = {".png", ".jpg", ".jpeg", ".webp"}


@dataclass
class RefImageItem:
    ref_id: str
    path: Path
    orig_w: int
    orig_h: int
    target_w: int
    target_h: int
    meta: dict[str, Any]


def compute_master_study_canvas(
    src_w: int,
    src_h: int,
    min_max_side: int = 720,
    max_max_side: int = 1440,
) -> tuple[int, int]:
    """Preserve aspect ratio while clamping `max(W, H)` into `[min_max_side, max_max_side]`."""
    if src_w <= 0 or src_h <= 0:
        return (1280, 800)
    cur_max = float(max(src_w, src_h))
    if cur_max > max_max_side:
        scale = float(max_max_side) / cur_max
    elif cur_max < min_max_side:
        scale = float(min_max_side) / cur_max
    else:
        scale = 1.0
    tw = max(360, int(round((src_w * scale) / 8.0)) * 8)
    th = max(360, int(round((src_h * scale) / 8.0)) * 8)
    return tw, th


def encode_image_resized_png_b64(path: Path, max_side: int = 1024) -> str:
    """Resize image to `max_side` (preserving aspect ratio) as lossless PNG base64."""
    with Image.open(path) as im:
        rgb = im.convert("RGB")
        w, h = rgb.size
        if max(w, h) > max_side:
            scale = float(max_side) / float(max(w, h))
            rgb = rgb.resize((max(1, int(round(w * scale))), max(1, int(round(h * scale)))), Image.LANCZOS)
        buf = io.BytesIO()
        rgb.save(buf, format="PNG")
        return base64.b64encode(buf.getvalue()).decode("ascii")


def ensure_reference_images_from_hf(
    input_dir: Path,
    study_cfg: dict[str, Any],
    pull_from_hf: bool = False,
    hf_repo_id: str = "",
    hf_raster_prefix: str = "",
) -> Path:
    """Optionally pull staged reference design images from a private HF Dataset repo."""
    repo_id = hf_repo_id or os.environ.get(study_cfg.get("hf_dataset_repo_env", "HF_DATASET_REPO"), "")
    prefix = hf_raster_prefix or str(study_cfg.get("hf_raster_pool_prefix", "staging/raster_pool"))
    has_local = input_dir.exists() and any(
        p.is_file() and p.suffix.lower() in IMAGE_EXTS for p in input_dir.rglob("*")
    )
    if not pull_from_hf and has_local:
        return input_dir
    if not repo_id:
        if has_local:
            return input_dir
        raise FileNotFoundError(
            f"No images found in {input_dir} and HF_DATASET_REPO is not set. "
            "Pass --input-dir with local images OR set HF_DATASET_REPO and pass --pull-from-hf."
        )

    pull_dir = Path(str(study_cfg.get("hf_raster_pull_dir", "work/raster_pool")))
    if input_dir.name == "images":
        pull_dir = input_dir.parent
    token = os.environ.get(study_cfg.get("hf_token_env", "HF_TOKEN"), "") or None

    log(f"[hf_pull] Fetching reference images from hf://datasets/{repo_id}/{prefix} -> {pull_dir} ...")
    try:
        from athena_lite_data.tools.raster_pool_hf_sync import pull_raster_pool  # noqa: PLC0415

        pull_raster_pool(
            outdir=pull_dir,
            repo_id=repo_id,
            remote_prefix=prefix,
            token=token,
        )
    except Exception as exc:
        raise RuntimeError(
            f"Failed pulling raster pool from hf://datasets/{repo_id}/{prefix}: {exc}"
        ) from exc

    images_dir = pull_dir / "images"
    return images_dir if images_dir.exists() else pull_dir


def discover_reference_images(
    input_dir: Path,
    study_cfg: dict[str, Any],
    limit: int = 0,
) -> list[RefImageItem]:
    """Scan `input_dir` for `.png`/`.jpg`/`.jpeg`/`.webp` + optional sibling `<stem>.json` or `manifest_ready.jsonl`."""
    manifest_meta: dict[str, dict[str, Any]] = {}
    for cand in [input_dir / "manifest_ready.jsonl", input_dir.parent / "manifest_ready.jsonl"]:
        if cand.exists():
            for line in cand.read_text(encoding="utf-8", errors="ignore").splitlines():
                s = line.strip()
                if not s:
                    continue
                try:
                    row = json.loads(s)
                    if row.get("id"):
                        manifest_meta[str(row["id"])] = row
                    rel = str(row.get("image_rel_path") or row.get("image_path") or "")
                    if rel:
                        manifest_meta[Path(rel).stem] = row
                except Exception:
                    pass
            break

    min_side = int(study_cfg.get("canvas_max_side_min", 720))
    max_side = int(study_cfg.get("canvas_max_side_max", 1440))
    files = sorted(
        p for p in input_dir.rglob("*") if p.is_file() and p.suffix.lower() in IMAGE_EXTS
    )
    if limit > 0:
        files = files[:limit]

    items: list[RefImageItem] = []
    for p in files:
        with Image.open(p) as im:
            ow, oh = im.size
        tw, th = compute_master_study_canvas(ow, oh, min_max_side=min_side, max_max_side=max_side)
        meta: dict[str, Any] = dict(manifest_meta.get(p.stem, {}))
        sibling_json = p.with_suffix(".json")
        if sibling_json.exists():
            try:
                sib = json.loads(sibling_json.read_text(encoding="utf-8"))
                if isinstance(sib, dict):
                    meta.update(sib)
            except Exception:
                pass
        items.append(
            RefImageItem(
                ref_id=p.stem,
                path=p,
                orig_w=ow,
                orig_h=oh,
                target_w=tw,
                target_h=th,
                meta=meta,
            )
        )
    return items


def crop_detected_designs(
    parent_item: RefImageItem,
    detections: list[dict[str, Any]],
    crops_root: Path,
    study_cfg: dict[str, Any],
) -> list[RefImageItem]:
    """Crop each detected design bbox out of `parent_item` into its own standalone `RefImageItem`.

    If only 1 detection is returned (or it covers >= 90% of the frame), returns `[parent_item]` unchanged.
    """
    if len(detections) <= 1:
        if detections:
            y1, x1, y2, x2 = detections[0]["bbox"]
            area_frac = ((y2 - y1) * (x2 - x1)) / 1_000_000.0
            if area_frac >= 0.85 or len(detections) == 1:
                return [parent_item]
        else:
            return [parent_item]

    min_crop_px = int(study_cfg.get("min_crop_px", 128))
    pad_frac = float(study_cfg.get("crop_pad_frac", 0.015))
    min_side = int(study_cfg.get("canvas_max_side_min", 720))
    max_side = int(study_cfg.get("canvas_max_side_max", 1440))

    out_dir = crops_root / parent_item.ref_id
    out_dir.mkdir(parents=True, exist_ok=True)
    expanded: list[RefImageItem] = []

    with Image.open(parent_item.path) as src_im:
        rgb = src_im.convert("RGB")
        W, H = rgb.size
        pad_x = int(round(W * pad_frac))
        pad_y = int(round(H * pad_frac))

        for idx, det in enumerate(detections, start=1):
            y1, x1, y2, x2 = det["bbox"]
            px1 = max(0, int(round((x1 / 1000.0) * W)) - pad_x)
            py1 = max(0, int(round((y1 / 1000.0) * H)) - pad_y)
            px2 = min(W, int(round((x2 / 1000.0) * W)) + pad_x)
            py2 = min(H, int(round((y2 / 1000.0) * H)) + pad_y)
            cw, ch = px2 - px1, py2 - py1
            if cw < min_crop_px or ch < min_crop_px:
                continue
            crop_id = f"{parent_item.ref_id}__d{idx:02d}"
            crop_path = out_dir / f"{crop_id}.png"
            rgb.crop((px1, py1, px2, py2)).save(crop_path, format="PNG")
            tw, th = compute_master_study_canvas(cw, ch, min_max_side=min_side, max_max_side=max_side)

            child_meta = dict(parent_item.meta)
            child_meta["parent_ref_id"] = parent_item.ref_id
            child_meta["parent_ref_path"] = str(parent_item.path)
            child_meta["crop_index"] = idx
            child_meta["crop_total"] = len(detections)
            child_meta["crop_bbox_norm"] = [y1, x1, y2, x2]
            child_meta["crop_bbox_px"] = [py1, px1, py2, px2]
            if det.get("label"):
                child_meta["style_hint"] = det["label"]
            if det.get("domain"):
                child_meta["domain"] = det["domain"]

            expanded.append(
                RefImageItem(
                    ref_id=crop_id,
                    path=crop_path,
                    orig_w=cw,
                    orig_h=ch,
                    target_w=tw,
                    target_h=th,
                    meta=child_meta,
                )
            )

    return expanded if expanded else [parent_item]


def detect_and_expand_multi_designs(
    parent_item: RefImageItem,
    base_url: str,
    workdir: Path,
    study_cfg: dict[str, Any],
    vlm_max_side: int = 1024,
    request_timeout_s: int = 120,
    chat_fn: Callable[..., ChatResult] = chat_completion,
) -> list[RefImageItem]:
    """Detect whether `parent_item` holds multiple distinct designs and split them into crops (cached)."""
    max_designs = int(study_cfg.get("max_designs_per_image", 8))
    dedup_iou = float(study_cfg.get("detect_bbox_dedup_iou", 0.70))
    cache_path = workdir / "cache" / "detect" / f"{parent_item.ref_id}.json"

    if cache_path.exists():
        try:
            detections = json.loads(cache_path.read_text(encoding="utf-8")).get("designs") or []
            if detections:
                return crop_detected_designs(parent_item, detections, workdir / "crops", study_cfg)
        except Exception:
            pass

    ref_b64 = encode_image_resized_png_b64(parent_item.path, max_side=vlm_max_side)
    prompt = build_multi_design_detect_prompt(max_designs=max_designs)
    res = chat_fn(
        base_url=base_url,
        messages=[
            {
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{ref_b64}"}},
                    {"type": "text", "text": prompt},
                ],
            }
        ],
        sampling={"temperature": 0.0, "top_p": 1.0, "max_tokens": 640},
        timeout_s=request_timeout_s,
    )
    detections = parse_multi_design_detection(
        res.content,
        reasoning_content=res.reasoning_content,
        max_designs=max_designs,
        dedup_iou=dedup_iou,
    )
    atomic_write_json(cache_path, {"parent_ref_id": parent_item.ref_id, "designs": detections})
    expanded = crop_detected_designs(parent_item, detections, workdir / "crops", study_cfg)
    if len(expanded) > 1:
        log(f"[multi_split] {parent_item.ref_id} -> split into {len(expanded)} separate designs!")
    return expanded


def _save_raw_response(
    workdir: Path,
    model_key: str,
    ref_id: str,
    turn: int,
    res: ChatResult,
) -> Path:
    raw_path = workdir / "raw_responses" / model_key / f"{ref_id}_t{turn}.json"
    payload = {
        "model_key": model_key,
        "ref_id": ref_id,
        "turn": turn,
        "finish_reason": res.finish_reason,
        "elapsed_s": res.elapsed_s,
        "usage": {
            "prompt_tokens": res.prompt_tokens,
            "completion_tokens": res.completion_tokens,
            "reasoning_tokens": res.reasoning_tokens,
        },
        "timings": {
            "prefill_tok_s": res.prefill_tok_s,
            "decode_tok_s": res.decode_tok_s,
        },
        "content": res.content,
        "reasoning_content": res.reasoning_content,
        "raw_api_json": res.raw_response,
    }
    atomic_write_json(raw_path, payload)
    return raw_path


def _html_section_stats(html: str) -> tuple[int, int, bool]:
    """Return `(style_chars, body_chars, has_close_html)` for live turn diagnostics."""
    if not html:
        return 0, 0, False
    import re as _re  # noqa: PLC0415

    m_style = _re.search(r"<style[^>]*>([\s\S]*?)</style>", html, flags=_re.IGNORECASE)
    if m_style:
        style_chars = len(m_style.group(1))
    else:
        m_open = _re.search(r"<style[^>]*>([\s\S]*)$", html, flags=_re.IGNORECASE)
        style_chars = len(m_open.group(1)) if m_open else 0

    m_body = _re.search(r"<body[^>]*>([\s\S]*?)(?:</body>|$)", html, flags=_re.IGNORECASE)
    body_chars = len(m_body.group(1)) if m_body else 0
    has_close_html = "</html>" in html.lower()
    return style_chars, body_chars, has_close_html


def _log_turn(
    turn: int,
    res: ChatResult,
    html: str,
    render_ok: bool,
    png_path: Optional[Path] = None,
) -> None:
    style_chars, body_chars, has_close_html = _html_section_stats(html)
    png_bytes = png_path.stat().st_size if (png_path is not None and png_path.exists()) else 0
    log(
        f"[turn {turn}] finish_reason={res.finish_reason or 'unknown'} "
        f"prompt_tok={res.prompt_tokens} completion_tok={res.completion_tokens} "
        f"reasoning_tok={res.reasoning_tokens} style_chars={style_chars} "
        f"body_chars={body_chars} has_close_html={has_close_html} "
        f"html_chars={len(html)} png_bytes={png_bytes} "
        f"render_ok={render_ok} elapsed={res.elapsed_s:.2f}s"
    )
    if render_ok and png_path is not None and png_path.exists():
        log(f"[turn {turn}] saved PNG: {png_path.resolve()} ({png_bytes} bytes)")


def _append_result_jsonl(path: Path, record: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(record, ensure_ascii=False) + "\n")
        fh.flush()


def _select_cleaner_version(
    html_v1: str,
    t1_render_ok: bool,
    hyg1: dict[str, Any],
    html_v2: str,
    t2_render_ok: bool,
    hyg2: dict[str, Any],
) -> tuple[str, str, bool, dict[str, Any]]:
    """Keep `v2` ONLY if `v2` is complete & renders AND `defect_count(v2) <= defect_count(v1)`."""
    issues1 = hyg1.get("issues") or []
    issues2 = hyg2.get("issues") or []
    v1_complete = bool(html_v1 and t1_render_ok and not any(i.get("code") == "H1_INCOMPLETE" for i in issues1))
    v2_complete = bool(html_v2 and t2_render_ok and not any(i.get("code") == "H1_INCOMPLETE" for i in issues2))
    if v2_complete and (not v1_complete or len(issues2) <= len(issues1)):
        return "v2", html_v2, t2_render_ok, hyg2
    return "v1", html_v1, t1_render_ok, hyg1


def _needs_turn2(t1_render_ok: bool, hyg1: dict[str, Any], html_v1: str, turn2_mode: str) -> bool:
    if turn2_mode == "never":
        return False
    if turn2_mode == "always":
        return True
    # auto mode: only run Turn 2 if v1 failed, is incomplete, or has > 0 hygiene defects
    if not html_v1 or not t1_render_ok:
        return True
    return len(hyg1.get("issues") or []) > 0


def run_single_design(
    item: RefImageItem,
    model_key: str,
    model_cfg: dict[str, Any],
    base_url: str,
    renderer: ChromiumRenderer,
    font_families: list[str],
    workdir: Path,
    vlm_max_side: int = 1024,
    max_turns: int = 2,
    turn2_mode: str = "auto",
    request_timeout_s: int = 300,
    chat_fn: Callable[..., ChatResult] = chat_completion,
) -> tuple[dict[str, Any], list[tuple[str, Path]]]:
    """Execute Turn 1 -> Chromium Verify -> conditional Turn 2 -> auto-select cleaner version."""
    t0 = time.monotonic()
    renders_dir = workdir / "renders" / model_key / item.ref_id
    renders_dir.mkdir(parents=True, exist_ok=True)
    ref_b64 = encode_image_resized_png_b64(item.path, max_side=vlm_max_side)

    # --- Turn 1 ---
    p1_text = build_turn1_prompt(item.target_w, item.target_h, font_families, meta=item.meta)
    p1_msgs = [
        {
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{ref_b64}"}},
                {"type": "text", "text": p1_text},
            ],
        }
    ]
    res1 = chat_fn(
        base_url=base_url,
        messages=p1_msgs,
        sampling=model_cfg.get("turn1_sampling") or {},
        timeout_s=request_timeout_s,
    )
    _save_raw_response(workdir, model_key, item.ref_id, 1, res1)
    parsed1 = parse_master_study_response(res1.content, reasoning_content=res1.reasoning_content, require_plan=True)

    # Dynamic inner artwork canvas from <design_plan> (Mode B mockup unwrapping!)
    canvas_w, canvas_h = extract_plan_canvas(parsed1.design_plan, item.target_w, item.target_h)
    v1_png = renders_dir / "v1.png"
    v1_ov = renders_dir / "v1_overlay.png"
    t1_render_ok = False
    if parsed1.html:
        ver1 = renderer.render_and_verify(
            parsed1.html, canvas_w, canvas_h, v1_png, v1_ov, finish_reason=res1.finish_reason
        )
        hyg1 = ver1.to_dict()
        hyg1["issues"] = parsed1.static_issues + ver1.issues
        t1_render_ok = bool(ver1.ok and v1_png.exists() and v1_png.stat().st_size > 1024)
    else:
        hyg1 = {
            "ok": False,
            "passed": False,
            "token_count": 0,
            "issues": parsed1.static_issues or [{"code": "PARSE_FAIL", "message": "Empty HTML from Turn 1."}],
        }
    _log_turn(1, res1, parsed1.html, t1_render_ok, v1_png)

    # --- Conditional Turn 2 ---
    critique_v1 = ""
    design_plan_v2_raw = ""
    design_plan_v2: dict[str, Any] = {}
    html_v2 = ""
    v2_png = renders_dir / "v2.png"
    v2_ov = renders_dir / "v2_overlay.png"
    hyg2: dict[str, Any] = {}
    res2: Optional[ChatResult] = None
    t2_render_ok = False
    parsed2_truncated = False

    run_t2 = max_turns >= 2 and _needs_turn2(t1_render_ok, hyg1, parsed1.html, turn2_mode)
    if run_t2:
        p2_text = build_turn2_critique_prompt(
            canvas_w,
            canvas_h,
            font_families,
            html_v1=parsed1.html or res1.content[:8000],
            hygiene_issues=hyg1.get("issues") or [],
        )
        p2_content: list[dict[str, Any]] = [
            {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{ref_b64}"}},
        ]
        if v1_png.exists() and v1_png.stat().st_size > 1024:
            v1_b64 = encode_image_resized_png_b64(v1_png, max_side=vlm_max_side)
            p2_content.append({"type": "image_url", "image_url": {"url": f"data:image/png;base64,{v1_b64}"}})
        p2_content.append({"type": "text", "text": p2_text})

        res2 = chat_fn(
            base_url=base_url,
            messages=[{"role": "user", "content": p2_content}],
            sampling=model_cfg.get("turn2_sampling") or {},
            timeout_s=request_timeout_s,
        )
        _save_raw_response(workdir, model_key, item.ref_id, 2, res2)
        parsed2 = parse_master_study_response(res2.content, reasoning_content=res2.reasoning_content, require_plan=False)
        parsed2_truncated = parsed2.truncated
        critique_v1 = parsed2.critique
        design_plan_v2_raw = parsed2.design_plan_raw
        design_plan_v2 = parsed2.design_plan
        html_v2 = parsed2.html
        c2_w, c2_h = extract_plan_canvas(parsed2.design_plan, canvas_w, canvas_h)
        if html_v2:
            ver2 = renderer.render_and_verify(
                html_v2, c2_w, c2_h, v2_png, v2_ov, finish_reason=res2.finish_reason
            )
            hyg2 = ver2.to_dict()
            hyg2["issues"] = parsed2.static_issues + ver2.issues
            t2_render_ok = bool(ver2.ok and v2_png.exists() and v2_png.stat().st_size > 1024)
            canvas_w, canvas_h = c2_w, c2_h
        else:
            hyg2 = {
                "ok": False,
                "passed": False,
                "token_count": 0,
                "issues": parsed2.static_issues or [{"code": "PARSE_FAIL", "message": "Empty HTML from Turn 2."}],
            }
        _log_turn(2, res2, html_v2, t2_render_ok, v2_png)

    # Auto-select cleaner output (never let a regressed v2 beat a clean v1!)
    if run_t2:
        selected_version, final_html, final_render_ok, final_hyg = _select_cleaner_version(
            parsed1.html, t1_render_ok, hyg1, html_v2, t2_render_ok, hyg2
        )
    else:
        selected_version, final_html, final_render_ok, final_hyg = "v1", parsed1.html, t1_render_ok, hyg1

    final_issues = final_hyg.get("issues") or []
    incomplete_issues = [i for i in final_issues if i.get("code") == "H1_INCOMPLETE"]
    status = "OK"
    error_reason = ""
    if not final_html:
        status = "PARSE_FAIL"
        error_reason = "; ".join(i.get("message", "") for i in final_issues)[:260] or "No HTML extracted"
    elif not final_render_ok:
        status = "RENDER_FAIL"
        error_reason = "; ".join(i.get("message", "") for i in final_issues)[:260] or "Playwright render failed"
    elif incomplete_issues:
        status = "INCOMPLETE"
        error_reason = "; ".join(i.get("message", "") for i in incomplete_issues)[:260]

    elapsed = round(time.monotonic() - t0, 2)
    record: dict[str, Any] = {
        "ref_id": item.ref_id,
        "ref_path": str(item.path),
        "model_key": model_key,
        "status": status,
        "selected_version": selected_version,
        "error_reason": error_reason,
        "mode": str(parsed1.design_plan.get("mode") or ""),
        "target_size": [canvas_w, canvas_h],
        "orig_size": [item.orig_w, item.orig_h],
        "meta": item.meta,
        "design_plan_v1_raw": parsed1.design_plan_raw,
        "design_plan_v1": parsed1.design_plan,
        "design_plan_v2_raw": design_plan_v2_raw,
        "design_plan_v2": design_plan_v2,
        "html_v1": parsed1.html,
        "html_v2": html_v2,
        "html_v1_truncated": parsed1.truncated,
        "html_v2_truncated": parsed2_truncated,
        "critique_v1": critique_v1,
        "thinking_v1": parsed1.thinking[:4000],
        "finish_reason_v1": res1.finish_reason,
        "finish_reason_v2": res2.finish_reason if res2 else "",
        "usage_v1": {
            "prompt_tokens": res1.prompt_tokens,
            "completion_tokens": res1.completion_tokens,
            "reasoning_tokens": res1.reasoning_tokens,
        },
        "usage_v2": {
            "prompt_tokens": res2.prompt_tokens if res2 else 0,
            "completion_tokens": res2.completion_tokens if res2 else 0,
            "reasoning_tokens": res2.reasoning_tokens if res2 else 0,
        },
        "hygiene_v1": hyg1,
        "hygiene_v2": hyg2,
        "token_count_v1": int(hyg1.get("token_count", 0)),
        "token_count_v2": int(hyg2.get("token_count", 0)),
        "v1_png": str(v1_png.resolve()) if v1_png.exists() and v1_png.stat().st_size > 1024 else "",
        "v1_overlay": str(v1_ov.resolve()) if v1_ov.exists() else "",
        "v2_png": str(v2_png.resolve()) if v2_png.exists() and v2_png.stat().st_size > 1024 else "",
        "v2_overlay": str(v2_ov.resolve()) if v2_ov.exists() else "",
        "gen_time_s": elapsed,
        "parent_ref_id": str(item.meta.get("parent_ref_id") or item.ref_id),
        "crop_bbox_norm": item.meta.get("crop_bbox_norm"),
        "origin_type": "vlm_master_study",
        "license_tier": "private_reference",
    }
    bundle_files: list[tuple[str, Path]] = [(f"{item.ref_id}/ref{item.path.suffix}", item.path)]
    for fp, name in [(v1_png, "v1.png"), (v1_ov, "v1_overlay.png"), (v2_png, "v2.png"), (v2_ov, "v2_overlay.png")]:
        if fp.exists():
            bundle_files.append((f"{item.ref_id}/{name}", fp))
    return record, bundle_files


def print_hygiene_breakdown(label: str, records: list[dict[str, Any]], hygiene_key: str = "hygiene_v1") -> dict[str, int]:
    """Print exact H1..H8 / PARSE_FAIL / RENDER_FAIL counts across a batch of records."""
    counts: Counter[str] = Counter()
    clean = 0
    for r in records:
        issues = (r.get(hygiene_key) or {}).get("issues") or []
        if not issues:
            clean += 1
        else:
            for iss in issues:
                counts[str(iss.get("code") or "UNKNOWN")] += 1
    parts = ", ".join(f"{k}:{v}" for k, v in counts.most_common()) or "none"
    log(f"[hygiene_diag:{label}] clean={clean}/{len(records)} | codes=[{parts}]")
    return dict(counts)


def format_benchmark_table(summary_stats: dict[str, dict[str, Any]]) -> str:
    """Render clean plain-text comparison table for Kaggle stdout."""
    header = "model | agg_tok_s | amortized_sec/design | T1_complete% | T1_clean% | T2_complete% | T2_clean%"
    sep = "-" * len(header)
    lines = [header, sep]
    for mk, st in summary_stats.items():
        lines.append(
            f"{mk} | {st.get('aggregate_tok_s', 0.0):.1f} | "
            f"{st.get('avg_sec_per_design', 0.0):.2f}s | "
            f"{st.get('t1_complete_pct', '0.0%')} | "
            f"{st.get('t1_clean_pct', '0.0%')} | "
            f"{st.get('t2_complete_pct', 'n/a')} | "
            f"{st.get('t2_clean_pct', 'n/a')}"
        )
    return "\n".join(lines)


def run_batch_for_model(
    work_items: list[RefImageItem],
    model_key: str,
    model_cfg: dict[str, Any],
    base_url: str,
    renderer: ChromiumRenderer,
    font_families: list[str],
    workdir: Path,
    vlm_max_side: int = 1024,
    max_turns: int = 2,
    turn2_mode: str = "auto",
    turn1_parallel: int = 4,
    turn2_parallel: int = 2,
    request_timeout_s: int = 300,
    chat_fn: Callable[..., ChatResult] = chat_completion,
    restart_server_fn: Optional[Callable[[int], str]] = None,
    base_urls: Optional[list[str]] = None,
) -> tuple[list[dict[str, Any]], list[tuple[str, Path]], float]:
    """Run Turn 1 concurrently across `work_items`, then conditional Turn 2 batch.

    Playwright rendering always executes on the main thread (safe for `sync_playwright`).
    Returns `(records, bundle_files, amortized_sec_per_design)`.
    """
    if not work_items:
        return [], [], 0.0

    batch_t0 = time.monotonic()
    t1_sampling = model_cfg.get("turn1_sampling") or {}
    t2_sampling = model_cfg.get("turn2_sampling") or {}

    # Prepare Turn-1 payloads
    t1_jobs: list[tuple[RefImageItem, str, list[dict[str, Any]]]] = []
    for item in work_items:
        ref_b64 = encode_image_resized_png_b64(item.path, max_side=vlm_max_side)
        p1_text = build_turn1_prompt(item.target_w, item.target_h, font_families, meta=item.meta)
        msgs = [
            {
                "role": "user",
                "content": [
                    {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{ref_b64}"}},
                    {"type": "text", "text": p1_text},
                ],
            }
        ]
        t1_jobs.append((item, ref_b64, msgs))

    # Phase 1: Concurrent Turn-1 LLM calls (round-robin across all replicas, e.g. :8080 + :8081)
    urls = list(base_urls) if base_urls else [base_url]
    log(
        f"[{model_key}] Phase 1: running Turn 1 on {len(t1_jobs)} design(s) "
        f"with parallel={turn1_parallel} across {len(urls)} replica(s): {urls}"
    )
    t1_results: dict[str, ChatResult] = {}
    workers_t1 = max(1, min(turn1_parallel, len(t1_jobs)))
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers_t1) as pool:
        future_map = {
            pool.submit(
                chat_fn,
                base_url=urls[idx % len(urls)],
                messages=msgs,
                sampling=t1_sampling,
                timeout_s=request_timeout_s,
            ): item.ref_id
            for idx, (item, _, msgs) in enumerate(t1_jobs)
        }
        for fut in concurrent.futures.as_completed(future_map):
            rid = future_map[fut]
            t1_results[rid] = fut.result()

    # Main-thread parse + Playwright Chromium render/verify for Turn 1
    states: dict[str, dict[str, Any]] = {}
    t2_queue: list[tuple[RefImageItem, str, dict[str, Any]]] = []
    for item, ref_b64, _ in t1_jobs:
        res1 = t1_results[item.ref_id]
        _save_raw_response(workdir, model_key, item.ref_id, 1, res1)
        parsed1 = parse_master_study_response(res1.content, reasoning_content=res1.reasoning_content, require_plan=True)
        canvas_w, canvas_h = extract_plan_canvas(parsed1.design_plan, item.target_w, item.target_h)
        renders_dir = workdir / "renders" / model_key / item.ref_id
        renders_dir.mkdir(parents=True, exist_ok=True)
        v1_png = renders_dir / "v1.png"
        v1_ov = renders_dir / "v1_overlay.png"
        t1_render_ok = False
        if parsed1.html:
            ver1 = renderer.render_and_verify(
                parsed1.html, canvas_w, canvas_h, v1_png, v1_ov, finish_reason=res1.finish_reason
            )
            hyg1 = ver1.to_dict()
            hyg1["issues"] = parsed1.static_issues + ver1.issues
            t1_render_ok = bool(ver1.ok and v1_png.exists() and v1_png.stat().st_size > 1024)
        else:
            hyg1 = {
                "ok": False,
                "passed": False,
                "token_count": 0,
                "issues": parsed1.static_issues or [{"code": "PARSE_FAIL", "message": "Empty HTML from Turn 1."}],
            }
        _log_turn(1, res1, parsed1.html, t1_render_ok, v1_png)

        # Auto-retry Turn 1 ONCE at presence_penalty=1.4 on H1_INCOMPLETE / H1_TAILWIND_LEAK
        t1_codes = {i.get("code") for i in (hyg1.get("issues") or [])}
        if t1_codes & {"H1_INCOMPLETE", "H1_TAILWIND_LEAK"}:
            retry_sampling = dict(t1_sampling)
            retry_sampling["presence_penalty"] = 1.4
            log(f"[{model_key}] Turn-1 retry once for {item.ref_id} (codes={sorted(t1_codes)}, presence_penalty=1.4)")
            res1_r = chat_fn(
                base_url=urls[0],
                messages=next(m for it, _, m in t1_jobs if it.ref_id == item.ref_id),
                sampling=retry_sampling,
                timeout_s=request_timeout_s,
            )
            _save_raw_response(workdir, model_key, item.ref_id, 1, res1_r)
            parsed1_r = parse_master_study_response(res1_r.content, reasoning_content=res1_r.reasoning_content, require_plan=True)
            cw_r, ch_r = extract_plan_canvas(parsed1_r.design_plan, item.target_w, item.target_h)
            t1_ok_r = False
            if parsed1_r.html:
                ver1_r = renderer.render_and_verify(
                    parsed1_r.html, cw_r, ch_r, v1_png, v1_ov, finish_reason=res1_r.finish_reason
                )
                hyg1_r = ver1_r.to_dict()
                hyg1_r["issues"] = parsed1_r.static_issues + ver1_r.issues
                t1_ok_r = bool(ver1_r.ok and v1_png.exists() and v1_png.stat().st_size > 1024)
            else:
                hyg1_r = {
                    "ok": False,
                    "passed": False,
                    "token_count": 0,
                    "issues": parsed1_r.static_issues or [{"code": "PARSE_FAIL", "message": "Empty HTML on retry."}],
                }
            _log_turn(1, res1_r, parsed1_r.html, t1_ok_r, v1_png)
            if (t1_ok_r and not t1_render_ok) or len(hyg1_r["issues"]) <= len(hyg1["issues"]):
                res1, parsed1, canvas_w, canvas_h, t1_render_ok, hyg1 = (
                    res1_r, parsed1_r, cw_r, ch_r, t1_ok_r, hyg1_r
                )

        st = {
            "item": item,
            "ref_b64": ref_b64,
            "res1": res1,
            "parsed1": parsed1,
            "canvas_w": canvas_w,
            "canvas_h": canvas_h,
            "v1_png": v1_png,
            "v1_ov": v1_ov,
            "t1_render_ok": t1_render_ok,
            "hyg1": hyg1,
            "res2": None,
            "parsed2": None,
            "v2_png": renders_dir / "v2.png",
            "v2_ov": renders_dir / "v2_overlay.png",
            "t2_render_ok": False,
            "hyg2": {},
        }
        states[item.ref_id] = st
        if max_turns >= 2 and _needs_turn2(t1_render_ok, hyg1, parsed1.html, turn2_mode):
            t2_queue.append((item, ref_b64, st))

    # Phase 2: Conditional concurrent Turn 2
    if t2_queue:
        active_url = base_url
        if restart_server_fn is not None and turn1_parallel > turn2_parallel:
            log(f"[{model_key}] Phase 2: switching llama-server to parallel={turn2_parallel} for {len(t2_queue)} Turn-2 repair(s)...")
            active_url = restart_server_fn(turn2_parallel)
        else:
            log(f"[{model_key}] Phase 2: running Turn 2 on {len(t2_queue)}/{len(work_items)} design(s) (mode={turn2_mode})...")

        t2_results: dict[str, ChatResult] = {}
        workers_t2 = max(1, min(turn2_parallel, len(t2_queue)))
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers_t2) as pool:
            future_map = {}
            for item, ref_b64, st in t2_queue:
                p2_text = build_turn2_critique_prompt(
                    st["canvas_w"],
                    st["canvas_h"],
                    font_families,
                    html_v1=st["parsed1"].html or st["res1"].content[:8000],
                    hygiene_issues=st["hyg1"].get("issues") or [],
                )
                p2_content: list[dict[str, Any]] = [
                    {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{ref_b64}"}},
                ]
                v1_p: Path = st["v1_png"]
                if v1_p.exists() and v1_p.stat().st_size > 1024:
                    v1_b64 = encode_image_resized_png_b64(v1_p, max_side=vlm_max_side)
                    p2_content.append({"type": "image_url", "image_url": {"url": f"data:image/png;base64,{v1_b64}"}})
                p2_content.append({"type": "text", "text": p2_text})
                fut = pool.submit(
                    chat_fn,
                    base_url=active_url,
                    messages=[{"role": "user", "content": p2_content}],
                    sampling=t2_sampling,
                    timeout_s=request_timeout_s,
                )
                future_map[fut] = item.ref_id
            for fut in concurrent.futures.as_completed(future_map):
                t2_results[future_map[fut]] = fut.result()

        for item, _, st in t2_queue:
            res2 = t2_results[item.ref_id]
            _save_raw_response(workdir, model_key, item.ref_id, 2, res2)
            parsed2 = parse_master_study_response(res2.content, reasoning_content=res2.reasoning_content, require_plan=False)
            c2_w, c2_h = extract_plan_canvas(parsed2.design_plan, st["canvas_w"], st["canvas_h"])
            v2_png: Path = st["v2_png"]
            v2_ov: Path = st["v2_ov"]
            t2_ok = False
            if parsed2.html:
                ver2 = renderer.render_and_verify(
                    parsed2.html, c2_w, c2_h, v2_png, v2_ov, finish_reason=res2.finish_reason
                )
                hyg2 = ver2.to_dict()
                hyg2["issues"] = parsed2.static_issues + ver2.issues
                t2_ok = bool(ver2.ok and v2_png.exists() and v2_png.stat().st_size > 1024)
            else:
                hyg2 = {
                    "ok": False,
                    "passed": False,
                    "token_count": 0,
                    "issues": parsed2.static_issues or [{"code": "PARSE_FAIL", "message": "Empty HTML from Turn 2."}],
                }
            _log_turn(2, res2, parsed2.html, t2_ok, v2_png)
            st["res2"] = res2
            st["parsed2"] = parsed2
            st["hyg2"] = hyg2
            st["t2_render_ok"] = t2_ok
            if t2_ok:
                st["canvas_w"], st["canvas_h"] = c2_w, c2_h
    else:
        log(f"[{model_key}] Phase 2: SKIPPED Turn 2 (all {len(work_items)} v1 designs clean or mode={turn2_mode}).")

    total_elapsed = time.monotonic() - batch_t0
    amortized = round(total_elapsed / max(1, len(work_items)), 2)

    records: list[dict[str, Any]] = []
    bundle_files: list[tuple[str, Path]] = []
    for item in work_items:
        st = states[item.ref_id]
        res1: ChatResult = st["res1"]
        parsed1 = st["parsed1"]
        res2 = st["res2"]
        parsed2 = st["parsed2"]
        hyg1 = st["hyg1"]
        hyg2 = st["hyg2"]
        v1_png = st["v1_png"]
        v1_ov = st["v1_ov"]
        v2_png = st["v2_png"]
        v2_ov = st["v2_ov"]

        if res2 is not None:
            selected_ver, final_html, final_render_ok, final_hyg = _select_cleaner_version(
                parsed1.html, st["t1_render_ok"], hyg1, parsed2.html, st["t2_render_ok"], hyg2
            )
        else:
            selected_ver, final_html, final_render_ok, final_hyg = "v1", parsed1.html, st["t1_render_ok"], hyg1

        final_issues = final_hyg.get("issues") or []
        incomplete_issues = [i for i in final_issues if i.get("code") == "H1_INCOMPLETE"]
        status = "OK"
        error_reason = ""
        if not final_html:
            status = "PARSE_FAIL"
            error_reason = "; ".join(i.get("message", "") for i in final_issues)[:260] or "No HTML extracted"
        elif not final_render_ok:
            status = "RENDER_FAIL"
            error_reason = "; ".join(i.get("message", "") for i in final_issues)[:260] or "Playwright render failed"
        elif incomplete_issues:
            status = "INCOMPLETE"
            error_reason = "; ".join(i.get("message", "") for i in incomplete_issues)[:260]

        rec: dict[str, Any] = {
            "ref_id": item.ref_id,
            "ref_path": str(item.path),
            "model_key": model_key,
            "status": status,
            "selected_version": selected_ver,
            "error_reason": error_reason,
            "mode": str(parsed1.design_plan.get("mode") or ""),
            "target_size": [st["canvas_w"], st["canvas_h"]],
            "orig_size": [item.orig_w, item.orig_h],
            "meta": item.meta,
            "design_plan_v1_raw": parsed1.design_plan_raw,
            "design_plan_v1": parsed1.design_plan,
            "design_plan_v2_raw": parsed2.design_plan_raw if parsed2 else "",
            "design_plan_v2": parsed2.design_plan if parsed2 else {},
            "html_v1": parsed1.html,
            "html_v2": parsed2.html if parsed2 else "",
            "html_v1_truncated": parsed1.truncated,
            "html_v2_truncated": parsed2.truncated if parsed2 else False,
            "leaked_cdn": bool(parsed1.leaked_cdn or (parsed2.leaked_cdn if parsed2 else False)),
            "critique_v1": parsed2.critique if parsed2 else "",
            "thinking_v1": parsed1.thinking[:4000],
            "finish_reason_v1": res1.finish_reason,
            "finish_reason_v2": res2.finish_reason if res2 else "",
            "usage_v1": {
                "prompt_tokens": res1.prompt_tokens,
                "completion_tokens": res1.completion_tokens,
                "reasoning_tokens": res1.reasoning_tokens,
            },
            "usage_v2": {
                "prompt_tokens": res2.prompt_tokens if res2 else 0,
                "completion_tokens": res2.completion_tokens if res2 else 0,
                "reasoning_tokens": res2.reasoning_tokens if res2 else 0,
            },
            "hygiene_v1": hyg1,
            "hygiene_v2": hyg2,
            "token_count_v1": int(hyg1.get("token_count", 0)),
            "token_count_v2": int(hyg2.get("token_count", 0)),
            "v1_png": str(v1_png.resolve()) if v1_png.exists() and v1_png.stat().st_size > 1024 else "",
            "v1_overlay": str(v1_ov.resolve()) if v1_ov.exists() else "",
            "v2_png": str(v2_png.resolve()) if v2_png.exists() and v2_png.stat().st_size > 1024 else "",
            "v2_overlay": str(v2_ov.resolve()) if v2_ov.exists() else "",
            "gen_time_s": amortized,
            "parent_ref_id": str(item.meta.get("parent_ref_id") or item.ref_id),
            "crop_bbox_norm": item.meta.get("crop_bbox_norm"),
            "origin_type": "vlm_master_study",
            "license_tier": "private_reference",
        }
        records.append(rec)
        bundle_files.append((f"{item.ref_id}/ref{item.path.suffix}", item.path))
        for fp, name in [(v1_png, "v1.png"), (v1_ov, "v1_overlay.png"), (v2_png, "v2.png"), (v2_ov, "v2_overlay.png")]:
            if fp.exists():
                bundle_files.append((f"{item.ref_id}/{name}", fp))

    log(f"[{model_key}] Batch complete: {len(records)} design(s) in {total_elapsed:.1f}s ({amortized:.2f}s/design amortized)")
    return records, bundle_files, amortized


def run_master_study_pipeline(
    input_dir: Path,
    model_keys: list[str],
    models_cfg: dict[str, Any],
    study_cfg: dict[str, Any],
    workdir: Path,
    limit: int = 0,
    max_turns: int = 2,
    turn2_mode: str = "auto",
    parallel_override: Optional[int] = None,
    resume: bool = False,
    no_upload: bool = False,
    pull_from_hf: bool = False,
    hf_repo_id: str = "",
    hf_raster_prefix: str = "",
    split_multi: Optional[bool] = None,
) -> dict[str, Any]:
    """Run one or more models sequentially across `2x T4`, checkpointing & generating HTML reviews."""
    resolved_input_dir = ensure_reference_images_from_hf(
        input_dir=input_dir,
        study_cfg=study_cfg,
        pull_from_hf=pull_from_hf,
        hf_repo_id=hf_repo_id,
        hf_raster_prefix=hf_raster_prefix,
    )
    items = discover_reference_images(resolved_input_dir, study_cfg, limit=limit)
    if not items:
        raise FileNotFoundError(f"No reference images found in {resolved_input_dir}")
    log(f"[pipeline] Discovered {len(items)} reference image(s) in {resolved_input_dir}")

    font_families = load_pinned_font_families()
    ckpt = MasterStudyCheckpointer(
        workdir=workdir,
        repo_id=hf_repo_id,
        remote_prefix=str(study_cfg.get("hf_remote_prefix", "master_studies")),
        no_upload=no_upload,
    )
    if resume:
        ckpt.resume_from_remote()

    ckpt_every = int(study_cfg.get("checkpoint_every_designs", 10))
    ckpt_interval_s = int(study_cfg.get("checkpoint_interval_seconds", 900))
    vlm_max_side = int(study_cfg.get("vlm_image_max_side", 1024))
    server_cfg = models_cfg.get("server") or {}
    reviews_dir = workdir / "reviews"
    reviews_dir.mkdir(parents=True, exist_ok=True)

    records_by_model: dict[str, list[dict[str, Any]]] = {}
    summary_stats: dict[str, dict[str, Any]] = {}

    with ChromiumRenderer(
        hygiene_cfg=study_cfg.get("hygiene") or {},
        tokenizer_id=str(study_cfg.get("tokenizer_id", "Qwen/Qwen3-VL-2B-Instruct")),
    ) as renderer:
        for mk in model_keys:
            if mk not in (models_cfg.get("models") or {}):
                raise KeyError(f"Unknown model preset '{mk}'. Available: {list((models_cfg.get('models') or {}).keys())}")
            m_cfg = models_cfg["models"][mk]
            log(f"\n=== Starting model preset: {mk} ({m_cfg.get('display_name', '')}) ===")

            with LlamaServerManager(mk, m_cfg, server_cfg, parallel_override=parallel_override) as srv:
                t1_par = srv.total_parallel_slots
                t2_par = int(min(t1_par, server_cfg.get("turn2_parallel", 2)))
                model_recs: list[dict[str, Any]] = []
                shard_idx = sum(1 for s in ckpt.cursor.get("shards", []) if s.get("model_key") == mk)

                do_split = bool(study_cfg.get("split_multi_designs", True)) if split_multi is None else bool(split_multi)
                work_items: list[RefImageItem] = []
                if do_split:
                    for parent in items:
                        work_items.extend(
                            detect_and_expand_multi_designs(
                                parent_item=parent,
                                base_url=srv.base_url,
                                workdir=workdir,
                                study_cfg=study_cfg,
                                vlm_max_side=vlm_max_side,
                            )
                        )
                    log(f"[{mk}] Expanded {len(items)} source image(s) -> {len(work_items)} standalone design(s)")
                else:
                    work_items = list(items)

                pending_items = [it for it in work_items if not (resume and ckpt.is_completed(mk, it.ref_id))]
                if len(pending_items) < len(work_items):
                    log(f"[{mk}] Skipping {len(work_items) - len(pending_items)} already committed design(s)")

                def _restart_for_t2(new_par: int) -> str:
                    srv.stop()
                    srv.server_cfg["parallel"] = int(new_par)
                    srv.server_cfg["parallel_per_gpu"] = int(new_par)
                    srv.start()
                    return srv.base_url

                chunks = [pending_items[i : i + ckpt_every] for i in range(0, len(pending_items), ckpt_every)]
                amortized_list: list[float] = []
                for chunk in chunks:
                    recs, b_files, avg_batch_s = run_batch_for_model(
                        work_items=chunk,
                        model_key=mk,
                        model_cfg=m_cfg,
                        base_url=srv.base_url,
                        base_urls=srv.base_urls,
                        renderer=renderer,
                        font_families=font_families,
                        workdir=workdir,
                        vlm_max_side=vlm_max_side,
                        max_turns=max_turns,
                        turn2_mode=turn2_mode,
                        turn1_parallel=t1_par,
                        turn2_parallel=t2_par,
                        request_timeout_s=int(server_cfg.get("request_timeout_s", 300)),
                        restart_server_fn=_restart_for_t2 if (srv.replica_mode != "dual_t4" and t1_par > t2_par) else None,
                    )
                    for rec in recs:
                        _append_result_jsonl(workdir / "runs" / mk / "results.jsonl", rec)
                    model_recs.extend(recs)
                    amortized_list.append(avg_batch_s)
                    ckpt.commit_shard(mk, shard_idx, recs, b_files)
                    shard_idx += 1

                # Print exact H1..H8 Turn-1 hygiene breakdown
                print_hygiene_breakdown(f"{mk}:v1", model_recs, hygiene_key="hygiene_v1")
                records_by_model[mk] = model_recs
                avg_sec = round(sum(r["gen_time_s"] for r in model_recs) / len(model_recs), 2) if model_recs else 0.0
                total_wall = sum(r["gen_time_s"] for r in model_recs)
                total_comp_toks = sum(
                    int((r.get("usage_v1") or {}).get("completion_tokens", 0))
                    + int((r.get("usage_v2") or {}).get("completion_tokens", 0))
                    for r in model_recs
                )
                agg_tok_s = round(total_comp_toks / total_wall, 2) if total_wall > 0 else 0.0
                est_12h = int((12 * 3600) / avg_sec) if avg_sec > 0 else 0
                clean_v1 = sum(1 for r in model_recs if not (r.get("hygiene_v1") or {}).get("issues"))
                complete_v1 = sum(
                    1
                    for r in model_recs
                    if r.get("html_v1")
                    and r.get("v1_png")
                    and not any(i.get("code") == "H1_INCOMPLETE" for i in ((r.get("hygiene_v1") or {}).get("issues") or []))
                )
                t2_recs = [r for r in model_recs if r.get("finish_reason_v2")]
                complete_v2 = sum(
                    1
                    for r in t2_recs
                    if r.get("html_v2")
                    and r.get("v2_png")
                    and not any(i.get("code") == "H1_INCOMPLETE" for i in ((r.get("hygiene_v2") or {}).get("issues") or []))
                )
                clean_v2_only = sum(1 for r in t2_recs if not (r.get("hygiene_v2") or {}).get("issues"))
                clean_ok = sum(1 for r in model_recs if r.get("status") == "OK")
                n_tot = max(1, len(model_recs))
                t1_complete_pct = f"{(100.0 * complete_v1 / n_tot):.1f}%"
                t1_clean_pct = f"{(100.0 * clean_v1 / n_tot):.1f}%"
                t2_complete_pct = f"{(100.0 * complete_v2 / len(t2_recs)):.1f}%" if t2_recs else "n/a"
                t2_clean_pct = f"{(100.0 * clean_v2_only / len(t2_recs)):.1f}%" if t2_recs else "n/a"
                avg_html_tok = int(
                    round(
                        sum(int(r.get("token_count_v2") or r.get("token_count_v1") or 0) for r in model_recs)
                        / n_tot
                    )
                )
                summary_stats[mk] = {
                    "count": len(model_recs),
                    "replica_mode": srv.replica_mode,
                    "replicas": len(srv.base_urls),
                    "aggregate_tok_s": agg_tok_s,
                    "avg_sec_per_design": avg_sec,
                    "est_designs_per_12h": est_12h,
                    "t1_complete_pct": t1_complete_pct,
                    "t1_clean_pct": t1_clean_pct,
                    "t2_complete_pct": t2_complete_pct,
                    "t2_clean_pct": t2_clean_pct,
                    "clean_v1_count": clean_v1,
                    "clean_v2_count": clean_ok,
                    "clean_hygiene_rate": t1_clean_pct,
                    "avg_html_tokens": avg_html_tok,
                    "repo_id": srv.repo_id,
                    "model_file": srv.model_file,
                    "mmproj_file": srv.mmproj_file,
                    "smoke_prefill_tok_s": srv.smoke_report.get("prefill_tok_s", 0.0),
                    "smoke_decode_tok_s": srv.smoke_report.get("decode_tok_s", 0.0),
                }
                ckpt.manifest.setdefault("runs", {})[mk] = summary_stats[mk]
                sheet = write_single_model_review_html(mk, model_recs, reviews_dir / f"master_study_{mk}.html")
                ckpt.upload_review_html(sheet)
                log(f"[{mk}] Review sheet written: {sheet} | avg={avg_sec}s/design | agg={agg_tok_s} tok/s | est_12h={est_12h}")

    if summary_stats:
        log("\n" + format_benchmark_table(summary_stats))

    if len(model_keys) > 1:
        ts = time.strftime("%Y%m%d_%H%M%S")
        bakeoff = write_bakeoff_html(model_keys, records_by_model, summary_stats, reviews_dir / f"bakeoff_{ts}.html")
        ckpt.upload_review_html(bakeoff)
        log(f"[bakeoff] Multi-model comparison sheet written: {bakeoff}")

    return {"summary": summary_stats, "reviews_dir": str(reviews_dir)}
