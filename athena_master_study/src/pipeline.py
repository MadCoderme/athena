"""End-to-end 2-turn Master Study pipeline with optional HF image pre-fetch,
multi-model bake-off, Playwright Chromium DOM verification, and atomic HF checkpointing.
"""

from __future__ import annotations

import base64
import io
import json
import os
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Optional

from PIL import Image

from .chromium_renderer import ChromiumRenderer
from .hf_ckpt import MasterStudyCheckpointer, atomic_write_json
from .parse_output import parse_master_study_response, parse_multi_design_detection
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
    request_timeout_s: int = 300,
    chat_fn: Callable[..., ChatResult] = chat_completion,
) -> tuple[dict[str, Any], list[tuple[str, Path]]]:
    """Execute Turn 1 -> Chromium Verify -> Turn 2 Critique -> Chromium Verify (+ optional Turn 3)."""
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
    # Save RAW API response BEFORE calling parse_output.py (zero silent drops!)
    _save_raw_response(workdir, model_key, item.ref_id, 1, res1)
    parsed1 = parse_master_study_response(res1.content, reasoning_content=res1.reasoning_content, require_plan=True)

    v1_png = renders_dir / "v1.png"
    v1_ov = renders_dir / "v1_overlay.png"
    t1_render_ok = False
    if parsed1.html:
        ver1 = renderer.render_and_verify(
            parsed1.html, item.target_w, item.target_h, v1_png, v1_ov, finish_reason=res1.finish_reason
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

    # --- Turn 2 (Always run for Master Studies when max_turns >= 2) ---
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

    if max_turns >= 2:
        p2_text = build_turn2_critique_prompt(
            item.target_w,
            item.target_h,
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
        if html_v2:
            ver2 = renderer.render_and_verify(
                html_v2, item.target_w, item.target_h, v2_png, v2_ov, finish_reason=res2.finish_reason
            )
            hyg2 = ver2.to_dict()
            hyg2["issues"] = parsed2.static_issues + ver2.issues
            t2_render_ok = bool(ver2.ok and v2_png.exists() and v2_png.stat().st_size > 1024)
        else:
            hyg2 = {
                "ok": False,
                "passed": False,
                "token_count": 0,
                "issues": parsed2.static_issues or [{"code": "PARSE_FAIL", "message": "Empty HTML from Turn 2."}],
            }
        _log_turn(2, res2, html_v2, t2_render_ok, v2_png)

        # Optional Turn 3 ONLY if hard H1/H4/H5/H6 defect remains
        hard_codes = {"H1_PARSE", "H4_TEXT_CLIP", "H5_TEXT_COLLIDE", "H6_CONTRAST"}
        remaining_hard = [i for i in (hyg2.get("issues") or []) if i.get("code") in hard_codes]
        if max_turns >= 3 and remaining_hard:
            p3_text = build_turn3_repair_prompt(
                item.target_w,
                item.target_h,
                font_families,
                html_v2=html_v2 or parsed1.html,
                hygiene_issues=remaining_hard,
            )
            p3_content: list[dict[str, Any]] = [
                {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{ref_b64}"}},
            ]
            if v2_png.exists() and v2_png.stat().st_size > 1024:
                v2_b64 = encode_image_resized_png_b64(v2_png, max_side=vlm_max_side)
                p3_content.append({"type": "image_url", "image_url": {"url": f"data:image/png;base64,{v2_b64}"}})
            p3_content.append({"type": "text", "text": p3_text})
            res3 = chat_fn(
                base_url=base_url,
                messages=[{"role": "user", "content": p3_content}],
                sampling=model_cfg.get("turn2_sampling") or {},
                timeout_s=request_timeout_s,
            )
            _save_raw_response(workdir, model_key, item.ref_id, 3, res3)
            parsed3 = parse_master_study_response(res3.content, reasoning_content=res3.reasoning_content, require_plan=False)
            t3_render_ok = False
            if parsed3.html:
                ver3 = renderer.render_and_verify(
                    parsed3.html, item.target_w, item.target_h, v2_png, v2_ov, finish_reason=res3.finish_reason
                )
                h3 = ver3.to_dict()
                h3["issues"] = parsed3.static_issues + ver3.issues
                t3_render_ok = bool(ver3.ok and v2_png.exists() and v2_png.stat().st_size > 1024)
                if len(h3["issues"]) <= len(hyg2.get("issues") or []):
                    html_v2 = parsed3.html
                    design_plan_v2_raw = parsed3.design_plan_raw or design_plan_v2_raw
                    design_plan_v2 = parsed3.design_plan or design_plan_v2
                    hyg2 = h3
                    t2_render_ok = t3_render_ok
            _log_turn(3, res3, parsed3.html, t3_render_ok, v2_png)

    # Explicit record status — NEVER silently mask empty/truncated/failed cards as OK
    final_html = html_v2 if max_turns >= 2 else parsed1.html
    final_render_ok = t2_render_ok if max_turns >= 2 else t1_render_ok
    final_hyg = hyg2 if max_turns >= 2 else hyg1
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
        "error_reason": error_reason,
        "target_size": [item.target_w, item.target_h],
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


def run_master_study_pipeline(
    input_dir: Path,
    model_keys: list[str],
    models_cfg: dict[str, Any],
    study_cfg: dict[str, Any],
    workdir: Path,
    limit: int = 0,
    max_turns: int = 2,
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

            with LlamaServerManager(mk, m_cfg, server_cfg) as srv:
                model_recs: list[dict[str, Any]] = []
                shard_buf: list[dict[str, Any]] = []
                bundle_buf: list[tuple[str, Path]] = []
                shard_idx = sum(1 for s in ckpt.cursor.get("shards", []) if s.get("model_key") == mk)
                last_flush = time.monotonic()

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

                for idx, item in enumerate(work_items, start=1):
                    if resume and ckpt.is_completed(mk, item.ref_id):
                        log(f"[{mk}] ({idx}/{len(work_items)}) SKIP already committed {item.ref_id}")
                        continue
                    log(f"[{mk}] ({idx}/{len(work_items)}) Running {max_turns}-turn Master Study on {item.ref_id} ({item.target_w}x{item.target_h})...")
                    rec, b_files = run_single_design(
                        item=item,
                        model_key=mk,
                        model_cfg=m_cfg,
                        base_url=srv.base_url,
                        renderer=renderer,
                        font_families=font_families,
                        workdir=workdir,
                        vlm_max_side=vlm_max_side,
                        max_turns=max_turns,
                        request_timeout_s=int(server_cfg.get("request_timeout_s", 300)),
                    )
                    _append_result_jsonl(workdir / "runs" / mk / "results.jsonl", rec)
                    model_recs.append(rec)
                    shard_buf.append(rec)
                    bundle_buf.extend(b_files)

                    should_flush = (
                        len(shard_buf) >= ckpt_every
                        or (time.monotonic() - last_flush) >= ckpt_interval_s
                    )
                    if should_flush:
                        ckpt.commit_shard(mk, shard_idx, shard_buf, bundle_buf)
                        shard_idx += 1
                        shard_buf = []
                        bundle_buf = []
                        last_flush = time.monotonic()

                if shard_buf:
                    ckpt.commit_shard(mk, shard_idx, shard_buf, bundle_buf)

                records_by_model[mk] = model_recs
                avg_sec = round(sum(r["gen_time_s"] for r in model_recs) / len(model_recs), 2) if model_recs else 0.0
                clean_v2 = sum(1 for r in model_recs if not (r.get("hygiene_v2") or {}).get("issues"))
                summary_stats[mk] = {
                    "count": len(model_recs),
                    "avg_sec_per_design": avg_sec,
                    "clean_v2_count": clean_v2,
                    "repo_id": srv.repo_id,
                    "model_file": srv.model_file,
                    "mmproj_file": srv.mmproj_file,
                    "smoke_prefill_tok_s": srv.smoke_report.get("prefill_tok_s", 0.0),
                    "smoke_decode_tok_s": srv.smoke_report.get("decode_tok_s", 0.0),
                }
                ckpt.manifest.setdefault("runs", {})[mk] = summary_stats[mk]
                sheet = write_single_model_review_html(mk, model_recs, reviews_dir / f"master_study_{mk}.html")
                ckpt.upload_review_html(sheet)
                log(f"[{mk}] Review sheet written: {sheet} | avg={avg_sec}s/design | clean_v2={clean_v2}/{len(model_recs)}")

    if len(model_keys) > 1:
        ts = time.strftime("%Y%m%d_%H%M%S")
        bakeoff = write_bakeoff_html(model_keys, records_by_model, summary_stats, reviews_dir / f"bakeoff_{ts}.html")
        ckpt.upload_review_html(bakeoff)
        log(f"[bakeoff] Multi-model comparison sheet written: {bakeoff}")

    return {"summary": summary_stats, "reviews_dir": str(reviews_dir)}
