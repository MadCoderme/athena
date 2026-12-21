"""Adapter for cyberagent/crello -> canonical layered HTML + Tailwind."""

from __future__ import annotations

import json
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode
from .base import (
    BaseSourceAdapter,
    escape_html,
    extract_dominant_color,
    safe_hex_color,
)


def _normalize_coord(val: Any, dim: float) -> float:
    try:
        v = float(val)
    except Exception:
        return 0.0
    # Crello v3/v4 stores normalized coords in [0, 1] (occasionally slightly outside)
    if -1.5 <= v <= 1.5 and dim > 10:
        return round(v * dim, 2)
    return round(v, 2)


def _resolve_color_field(raw: Any, default: str = "#111827") -> str:
    if isinstance(raw, list) and len(raw) >= 3:
        return safe_hex_color(raw[:3], default)
    return safe_hex_color(raw, default)


def _transpile_crello_row(row: dict[str, Any], default_w: int = 1080, default_h: int = 1080) -> tuple[str, int, int, str, dict[str, Any]]:
    cw = int(float(row.get("canvas_width") or default_w))
    ch = int(float(row.get("canvas_height") or default_h))
    # Clamp extreme canvas dimensions while preserving aspect ratio
    max_dim = 1600
    scale = min(1.0, max_dim / max(cw, ch, 1))
    out_w = max(64, int(round(cw * scale)))
    out_h = max(64, int(round(ch * scale)))

    # Crello v3/v4 columnar sequences
    n_elems = int(row.get("length") or 0)
    lefts = row.get("left") or []
    tops = row.get("top") or []
    widths = row.get("width") or []
    heights = row.get("height") or []
    angles = row.get("angle") or []
    opacities = row.get("opacity") or []
    types = row.get("type") or []
    texts = row.get("text") or []
    colors = row.get("color") or []
    font_sizes = row.get("font_size") or []
    text_aligns = row.get("text_align") or []
    images = row.get("image") or []
    font_names = row.get("font") or []

    # Alternate nested elements list format if present
    elements_list = row.get("elements")
    if isinstance(elements_list, list) and not lefts:
        n_elems = len(elements_list)
        lefts = [e.get("left", 0) for e in elements_list]
        tops = [e.get("top", 0) for e in elements_list]
        widths = [e.get("width", 0.2) for e in elements_list]
        heights = [e.get("height", 0.2) for e in elements_list]
        angles = [e.get("angle", 0) for e in elements_list]
        opacities = [e.get("opacity", 1.0) for e in elements_list]
        types = [e.get("type", "shape") for e in elements_list]
        texts = [e.get("text", "") for e in elements_list]
        colors = [e.get("color", "#111827") for e in elements_list]
        font_sizes = [e.get("font_size", 24) for e in elements_list]
        text_aligns = [e.get("text_align", "left") for e in elements_list]
        images = [e.get("image") for e in elements_list]
        font_names = [e.get("font", "Inter") for e in elements_list]

    if n_elems == 0:
        n_elems = max(len(lefts), len(texts), len(types))

    bg_color = "#ffffff"
    layer_html: list[str] = []

    for i in range(n_elems):
        x = _normalize_coord(lefts[i] if i < len(lefts) else 0, out_w)
        y = _normalize_coord(tops[i] if i < len(tops) else 0, out_h)
        w = max(4.0, _normalize_coord(widths[i] if i < len(widths) else 0.2, out_w))
        h = max(4.0, _normalize_coord(heights[i] if i < len(heights) else 0.1, out_h))
        angle = float(angles[i]) if i < len(angles) and angles[i] is not None else 0.0
        opacity = float(opacities[i]) if i < len(opacities) and opacities[i] is not None else 1.0
        opacity = max(0.0, min(1.0, opacity))
        raw_type = str(types[i]).lower() if i < len(types) and types[i] is not None else ""
        text_val = str(texts[i]).strip() if i < len(texts) and texts[i] is not None else ""
        color_hex = _resolve_color_field(colors[i] if i < len(colors) else None, "#111827")
        img_obj = images[i] if i < len(images) else None

        is_bg = i == 0 and w >= out_w * 0.90 and h >= out_h * 0.90 and not text_val
        if is_bg:
            if img_obj is not None:
                bg_color = extract_dominant_color(img_obj, color_hex if color_hex != "#111827" else "#f1f5f9")
            else:
                bg_color = color_hex
            continue

        transform = f"transform:rotate({round(angle, 1)}deg);" if abs(angle) > 0.5 else ""
        op_css = f"opacity:{round(opacity, 2)};" if opacity < 0.99 else ""
        base_style = f"left:{x}px;top:{y}px;width:{w}px;height:{h}px;{transform}{op_css}"

        is_text = bool(text_val) or ("text" in raw_type) or (raw_type == "2")
        if is_text and text_val:
            fs_raw = float(font_sizes[i]) if i < len(font_sizes) and font_sizes[i] is not None else 24.0
            fs = max(10.0, min(220.0, fs_raw * scale if fs_raw > 1.0 else fs_raw * out_h))
            align = str(text_aligns[i]).lower() if i < len(text_aligns) and text_aligns[i] else "left"
            if align not in {"left", "center", "right", "justify"}:
                align = "left"
            font_hint = str(font_names[i]) if i < len(font_names) and font_names[i] else "Inter"
            # Strip numeric class labels if Crello encodes font as int id
            if font_hint.isdigit():
                font_hint = "Inter"
            layer_html.append(
                f'  <div class="absolute flex items-center" '
                f'style="{base_style}color:{color_hex};font-family:\'{escape_html(font_hint)}\',Inter,sans-serif;'
                f'font-size:{round(fs, 1)}px;line-height:1.15;text-align:{align};z-index:{i + 1};">'
                f'{escape_html(text_val)}</div>'
            )
        elif img_obj is not None or "image" in raw_type or raw_type in {"1", "3"}:
            dom_color = extract_dominant_color(img_obj, color_hex if color_hex != "#111827" else "#cbd5e1") if img_obj is not None else (color_hex if color_hex != "#111827" else "#cbd5e1")
            aspect = round(w / max(h, 1.0), 3)
            layer_html.append(
                f'  <div class="absolute overflow-hidden" style="{base_style}background:{dom_color};z-index:{i + 1};">'
                f'<img src="asset://placeholder_photo" data-aspect="{aspect}" data-dominant="{dom_color}" '
                f'class="w-full h-full object-cover" style="opacity:0.45;" /></div>'
            )
        else:
            layer_html.append(
                f'  <div class="absolute" style="{base_style}background:{color_hex};z-index:{i + 1};"></div>'
            )

    html = (
        f'<div class="relative overflow-hidden w-[{out_w}px] h-[{out_h}px]" '
        f'style="width:{out_w}px;height:{out_h}px;background:{bg_color};font-family:Inter,sans-serif;">\n'
        + "\n".join(layer_html)
        + "\n</div>"
    )

    fmt = str(row.get("format") or "poster")
    category = str(row.get("category") or row.get("group") or "design")
    keywords = row.get("keywords") or []
    if isinstance(keywords, list):
        kw_str = ", ".join(str(k) for k in keywords[:8])
    else:
        kw_str = str(keywords)
    prompt = f"Create a {fmt} design for {category}" + (f" featuring: {kw_str}" if kw_str else "")
    meta = {
        "group": row.get("group"),
        "format": fmt,
        "category": category,
        "canvas_width": cw,
        "canvas_height": ch,
        "element_count": n_elems,
    }
    return html, out_w, out_h, prompt, meta


class CrelloAdapter(BaseSourceAdapter):
    source_name = "crello"
    required_any_keys = [("canvas_width", "elements"), ("id", "format", "category")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        chosen_split, ds = self._open_stream(self.split)
        emitted = 0
        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or f"{chosen_split}_{row_idx}")
            sample_id = self.make_id(item_id)
            try:
                html, w, h, prompt, meta = _transpile_crello_row(row)
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=chosen_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=self.license_note,
                    domain=self.domain,
                    task_type="create",
                    prompt=prompt,
                    code_format="html_tailwind",
                    canonical_code=html,
                    raw_metadata_json=json.dumps(meta, ensure_ascii=False),
                    width=w,
                    height=h,
                )
            except Exception as exc:
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=chosen_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=self.license_note,
                    domain=self.domain,
                    bucket=Bucket.QUARANTINED_COMPILE_ERROR.value,
                    reason_code=ReasonCode.SCHEMA_SKIP.value,
                    notes=f"crello transpile error: {exc}",
                )
                if audit:
                    audit.log(sample_id, self.source_name, rec.bucket, rec.reason_code, "ingest", {"error": str(exc)})
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
