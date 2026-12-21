"""Offline 8x8 <vis_plan> spatial target precomputation: Takumi Occupancy Masks + PCA-128 SigLIP-2."""

from __future__ import annotations

import base64
import io
import json
from pathlib import Path
from typing import Any, Optional

import joblib
import numpy as np
from PIL import Image, ImageDraw
from sklearn.decomposition import IncrementalPCA

from .progress import ProgressTracker, log
from .schema import Bucket, CanonicalRecord


def compute_8x8_occupancy_mask(
    paint_tree: dict[str, Any],
    letterbox: dict[str, Any],
    grid_size: int = 8,
    target_size: int = 512,
) -> np.ndarray:
    """Project resolved Takumi paint-tree boxes onto the exact 512x512 letterboxed 8x8 grid.

    Returns float16 array of shape `[grid_size, grid_size, 4]`:
      channel 0: text
      channel 1: image / hero
      channel 2: vector / svg / shape
      channel 3: background
    Indexed strictly as `[row, col, ch]` where `row = y // cell`, `col = x // cell`.
    """
    mask = np.zeros((grid_size, grid_size, 4), dtype=np.float32)
    scale = float(letterbox.get("scale", 1.0))
    pad_x = float(letterbox.get("pad_x", 0.0))
    pad_y = float(letterbox.get("pad_y", 0.0))
    cell_px = float(target_size) / float(grid_size)
    cell_area = cell_px * cell_px

    def _add_rect(x: float, y: float, w: float, h: float, ch: int) -> None:
        if w <= 0 or h <= 0:
            return
        lx1 = max(0.0, min(float(target_size), x * scale + pad_x))
        ly1 = max(0.0, min(float(target_size), y * scale + pad_y))
        lx2 = max(0.0, min(float(target_size), (x + w) * scale + pad_x))
        ly2 = max(0.0, min(float(target_size), (y + h) * scale + pad_y))
        if lx2 <= lx1 or ly2 <= ly1:
            return
        c_start = max(0, min(grid_size - 1, int(lx1 // cell_px)))
        c_end = max(0, min(grid_size - 1, int((lx2 - 1e-4) // cell_px)))
        r_start = max(0, min(grid_size - 1, int(ly1 // cell_px)))
        r_end = max(0, min(grid_size - 1, int((ly2 - 1e-4) // cell_px)))
        for r in range(r_start, r_end + 1):
            cy1, cy2 = r * cell_px, (r + 1) * cell_px
            oy = max(0.0, min(ly2, cy2) - max(ly1, cy1))
            for c in range(c_start, c_end + 1):
                cx1, cx2 = c * cell_px, (c + 1) * cell_px
                ox = max(0.0, min(lx2, cx2) - max(lx1, cx1))
                frac = (ox * oy) / cell_area
                mask[r, c, ch] += frac

    nodes = paint_tree.get("nodes") or []
    canvas_area = max(1.0, float(paint_tree.get("width", 512)) * float(paint_tree.get("height", 512)))
    for i, node in enumerate(nodes):
        x, y, w, h = float(node.get("x", 0)), float(node.get("y", 0)), float(node.get("w", 0)), float(node.get("h", 0))
        if node.get("type") == "text":
            _add_rect(x, y, w, h, 0)
        elif node.get("has_image"):
            _add_rect(x, y, w, h, 1)
        elif i == 0 or (w * h >= 0.85 * canvas_area and node.get("bg_color")):
            _add_rect(x, y, w, h, 3)
        elif node.get("bg_color") or node.get("tag") in {"svg", "path", "circle", "rect", "polygon"}:
            _add_rect(x, y, w, h, 2)

    for run in paint_tree.get("text_runs") or []:
        _add_rect(float(run.get("x", 0)), float(run.get("y", 0)), float(run.get("w", 0)), float(run.get("h", 0)), 0)

    np.clip(mask, 0.0, 1.0, out=mask)
    return mask.astype(np.float16)


def render_mask_overlay_png(png_512_path: Path, mask_8x8x4: np.ndarray, out_path: Optional[Path] = None) -> str:
    """Render an 8x8 colored occupancy mask overlay onto the 512x512 render and return JPEG data URI."""
    base = Image.open(png_512_path).convert("RGBA").resize((512, 512))
    ov = Image.new("RGBA", (512, 512), (0, 0, 0, 0))
    draw = ImageDraw.Draw(ov)
    colors = [
        (245, 158, 11),   # 0: text (amber)
        (34, 197, 94),    # 1: image/hero (green)
        (56, 189, 248),   # 2: vector/shape (cyan)
        (148, 163, 184),  # 3: bg (slate)
    ]
    cell = 512 // mask_8x8x4.shape[0]
    m = mask_8x8x4.astype(np.float32)
    for r in range(m.shape[0]):
        for c in range(m.shape[1]):
            # Dominant foreground channel first, fallback to bg
            fg = m[r, c, :3]
            if float(fg.max()) > 0.05:
                ch = int(np.argmax(fg))
                alpha = int(min(170, 50 + float(fg[ch]) * 120))
            elif float(m[r, c, 3]) > 0.05:
                ch = 3
                alpha = 45
            else:
                continue
            col = (*colors[ch], alpha)
            x1, y1 = c * cell, r * cell
            draw.rectangle([x1 + 1, y1 + 1, x1 + cell - 2, y1 + cell - 2], fill=col, outline=(*colors[ch], 200), width=1)
    merged = Image.alpha_composite(base, ov).convert("RGB")
    if out_path:
        out_path.parent.mkdir(parents=True, exist_ok=True)
        merged.save(out_path, format="PNG")
    buf = io.BytesIO()
    merged.resize((320, 320)).save(buf, format="JPEG", quality=82)
    return "data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode("ascii")


def _extract_raw_patch_features_pil(png_512_path: Path, grid_size: int = 8) -> np.ndarray:
    """Fast deterministic fallback patch descriptor when PyTorch/SigLIP-2 tower is unavailable."""
    arr = np.asarray(Image.open(png_512_path).convert("RGB").resize((grid_size * 8, grid_size * 8)), dtype=np.float32) / 255.0
    # [grid, 8, grid, 8, 3] -> [grid, grid, 192]
    patches = arr.reshape(grid_size, 8, grid_size, 8, 3).transpose(0, 2, 1, 3, 4).reshape(grid_size, grid_size, -1)
    return patches


def _try_load_vision_tower(model_id: str, fallback_id: str):
    """Attempt to load frozen SigLIP-2 vision tower via torch + transformers (optional on CPU)."""
    try:
        import torch
        from transformers import AutoImageProcessor, AutoModel
        device = "cuda" if torch.cuda.is_available() else "cpu"
        dtype = torch.float16 if device == "cuda" else torch.float32
        for mid in (model_id, fallback_id):
            try:
                proc = AutoImageProcessor.from_pretrained(mid)
                model = AutoModel.from_pretrained(mid, torch_dtype=dtype).to(device).eval()
                return torch, proc, model, device, dtype, mid
            except Exception:
                continue
    except Exception:
        pass
    return None


def compute_vis_targets(
    records: list[CanonicalRecord],
    workdir: str | Path,
    cfg: dict[str, Any],
    use_vision_tower: bool = True,
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    """Compute shard-aligned 8x8x4 occupancy masks + 8x8x128 PCA patch targets."""
    wd = Path(workdir)
    out_dir = wd / "vis_targets"
    out_dir.mkdir(parents=True, exist_ok=True)
    grid_size = int(cfg.get("vis_grid_size", 8))
    target_size = int(cfg.get("vis_target_size", 512))
    pca_dims = int(cfg.get("vis_pca_dims", 128))

    visual_recs = [
        r for r in records
        if r.bucket == Bucket.ACCEPTED.value and r.code_format in {"html_tailwind", "svg"} and r.preview_512_path
    ]
    if not visual_recs:
        log("[vis_targets] no accepted visual records found — skipping.")
        return {"count": 0, "encoder": "none"}, []

    if use_vision_tower:
        log(
            f"[vis_targets] loading vision tower '{cfg.get('vision_model_id', 'Qwen/Qwen3-VL-2B-Instruct')}' "
            f"(fallback='{cfg.get('vision_fallback_model_id', 'google/siglip2-base-patch16-512')}')..."
        )
    tower = (
        _try_load_vision_tower(
            cfg.get("vision_model_id", "Qwen/Qwen3-VL-2B-Instruct"),
            cfg.get("vision_fallback_model_id", "google/siglip2-base-patch16-512"),
        )
        if use_vision_tower
        else None
    )
    encoder_name = tower[5] if tower else "rgb_patch_fallback_cpu"
    device_name = tower[3] if tower else "cpu"
    log(f"[vis_targets] using encoder={encoder_name} device={device_name} samples={len(visual_recs)}")

    masks: list[np.ndarray] = []
    feats_raw: list[np.ndarray] = []
    ids: list[str] = []
    is_train_flags: list[bool] = []

    with ProgressTracker("[vis_targets] extract", total=len(visual_recs), unit="img", log_every=50) as pbar:
        for r in visual_recs:
            pt = json.loads(r.paint_tree_json or "{}")
            lb = json.loads(r.letterbox_json or "{}")
            mask = compute_8x8_occupancy_mask(pt, lb, grid_size=grid_size, target_size=target_size)
            png_512 = wd / r.preview_512_path
            if tower is not None:
                torch, proc, model, device, dtype, _ = tower
                im = Image.open(png_512).convert("RGB")
                inputs = proc(images=im, return_tensors="pt")
                inputs = {k: v.to(device=device, dtype=dtype if v.is_floating_point() else v.dtype) for k, v in inputs.items()}
                with torch.no_grad():
                    out = model.vision_model(**inputs) if hasattr(model, "vision_model") else model.get_image_features(**inputs)
                    hs = out.last_hidden_state if hasattr(out, "last_hidden_state") else out
                    # Reshape [1, N, D] -> [D, g, g] -> adaptive avg pool to [grid, grid, D]
                    if hs.ndim == 3:
                        b, n_tok, d = hs.shape
                        side = int(round(n_tok ** 0.5))
                        if side * side == n_tok:
                            fm = hs.transpose(1, 2).reshape(b, d, side, side).float()
                            pooled = torch.nn.functional.adaptive_avg_pool2d(fm, (grid_size, grid_size))
                            feat = pooled[0].permute(1, 2, 0).cpu().numpy()
                        else:
                            feat = np.repeat(hs[0].mean(dim=0).float().cpu().numpy()[None, None, :], grid_size, axis=0)
                            feat = np.repeat(feat, grid_size, axis=1)
                    else:
                        vec = hs[0].float().cpu().numpy()
                        feat = np.broadcast_to(vec[None, None, :], (grid_size, grid_size, vec.shape[0])).copy()
            else:
                feat = _extract_raw_patch_features_pil(png_512, grid_size=grid_size)

            masks.append(mask)
            feats_raw.append(feat.astype(np.float32))
            ids.append(r.sample_id)
            is_train_flags.append(r.split_assigned != "eval_60_blind")
            pbar.update(1, {"src": r.source_name, "enc": device_name})
        pbar.close(f"extracted {len(masks)} masks + feature grids")

    # Fit IncrementalPCA strictly on non-eval training split!
    train_patches = np.concatenate([f.reshape(-1, f.shape[-1]) for f, tr in zip(feats_raw, is_train_flags) if tr], axis=0)
    effective_dims = min(pca_dims, train_patches.shape[0], train_patches.shape[1])
    ipca = IncrementalPCA(n_components=effective_dims)
    batch_sz = max(effective_dims * 2, 256)
    n_batches = max(1, (train_patches.shape[0] + batch_sz - 1) // batch_sz)
    with ProgressTracker("[vis_targets] ipca", total=n_batches, unit="batch", log_every=10) as pbar:
        for start in range(0, train_patches.shape[0], batch_sz):
            chunk = train_patches[start : start + batch_sz]
            if chunk.shape[0] >= effective_dims:
                ipca.partial_fit(chunk)
            pbar.update(1, {"dims": effective_dims, "patches": train_patches.shape[0]})
        pbar.close(f"fit IncrementalPCA n_components={effective_dims} on {train_patches.shape[0]} train patches")
    joblib.dump(ipca, out_dir / "pca_model.joblib")

    # Project all samples to float16 [8, 8, 128] (zero-pad if tiny test set has < 128 dims)
    pca_targets = np.zeros((len(feats_raw), grid_size, grid_size, pca_dims), dtype=np.float16)
    for i, f in enumerate(feats_raw):
        proj = ipca.transform(f.reshape(-1, f.shape[-1])).reshape(grid_size, grid_size, effective_dims)
        pca_targets[i, :, :, :effective_dims] = proj.astype(np.float16)

    masks_arr = np.stack(masks, axis=0).astype(np.float16)
    shard_fp = out_dir / "vis_targets_shard_0000.npz"
    np.savez_compressed(
        shard_fp,
        sample_ids=np.array(ids, dtype=object),
        occupancy_masks=masks_arr,
        siglip_pca=pca_targets,
    )
    log(f"[vis_targets] saved {shard_fp.name} ({shard_fp.stat().st_size / (1024*1024):.2f} MB)")

    # Build Gate D visual inspection cards (up to gate_d_samples)
    max_cards = min(len(visual_recs), int(cfg.get("gate_d_samples", 100)))
    vis_cards: list[dict[str, Any]] = []
    with ProgressTracker("[vis_targets] gate_D_overlays", total=max_cards, unit="card", log_every=25) as pbar:
        for i, r in enumerate(visual_recs[:max_cards]):
            png_512 = wd / r.preview_512_path
            ov_uri = render_mask_overlay_png(png_512, masks_arr[i], out_dir / f"{r.sample_id}_mask_ov.png")
            with Image.open(png_512).convert("RGB") as im:
                im.thumbnail((320, 320))
                buf = io.BytesIO()
                im.save(buf, format="JPEG", quality=82)
                raw_uri = "data:image/jpeg;base64," + base64.b64encode(buf.getvalue()).decode("ascii")
            vis_cards.append(
                {
                    "sample_id": r.sample_id,
                    "source_name": r.source_name,
                    "origin_type": r.origin_type,
                    "license_tier": r.license_tier,
                    "token_count": r.token_count,
                    "width": r.width,
                    "height": r.height,
                    "bucket": r.bucket,
                    "reason_code": "VIS_TARGET_OK",
                    "prompt": r.prompt[:180],
                    "meta_line": f"encoder={encoder_name} | mask={list(masks_arr[i].shape)} | pca={list(pca_targets[i].shape)}",
                    "img_uri": raw_uri,
                    "overlay_uri": ov_uri,
                }
            )
            pbar.update(1)
        pbar.close(f"rendered {len(vis_cards)} Gate D overlay cards")

    summary = {
        "count": len(visual_recs),
        "encoder": encoder_name,
        "pca_dims": effective_dims,
        "mask_shape": list(masks_arr.shape),
        "pca_shape": list(pca_targets.shape),
        "shard_path": str((out_dir / "vis_targets_shard_0000.npz").relative_to(wd)),
        "pca_model_path": str((out_dir / "pca_model.joblib").relative_to(wd)),
    }
    return summary, vis_cards
