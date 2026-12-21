"""Adapter for xcodemind/Figma2Code -> canonical HTML + Tailwind (excludes test split)."""

from __future__ import annotations

import json
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode
from .base import BaseSourceAdapter, escape_html, safe_hex_color


def _extract_fill_color(node: dict[str, Any]) -> tuple[Optional[str], bool]:
    fills = node.get("fills") or node.get("fill") or []
    if isinstance(fills, dict):
        fills = [fills]
    for f in fills:
        if not isinstance(f, dict) or f.get("visible", True) is False:
            continue
        ftype = str(f.get("type") or "").upper()
        if ftype == "IMAGE":
            return "#cbd5e1", True
        if "color" in f:
            c = safe_hex_color(f["color"])
            return c, False
    bg = node.get("backgroundColor")
    if bg:
        return safe_hex_color(bg), False
    return None, False


def _node_to_html(
    node: dict[str, Any],
    parent_x: float,
    parent_y: float,
    is_auto_layout_child: bool,
    svg_map: dict[str, str],
    scale: float,
    depth: int = 0,
    node_count: Optional[list[int]] = None,
) -> str:
    if node_count is None:
        node_count = [0]
    if depth > 10 or node_count[0] > 180 or node.get("visible", True) is False:
        return ""
    node_count[0] += 1

    ntype = str(node.get("type") or "FRAME").upper()
    name = str(node.get("name") or "")
    nid = str(node.get("id") or "")

    bbox = node.get("absoluteBoundingBox") or node.get("bbox") or {}
    if isinstance(bbox, (list, tuple)) and len(bbox) >= 4:
        bx, by, bw, bh = float(bbox[0]), float(bbox[1]), float(bbox[2]), float(bbox[3])
    else:
        bx = float(bbox.get("x", parent_x))
        by = float(bbox.get("y", parent_y))
        bw = float(bbox.get("width", node.get("width", 100)))
        bh = float(bbox.get("height", node.get("height", 40)))

    rx = round((bx - parent_x) * scale, 1)
    ry = round((by - parent_y) * scale, 1)
    rw = max(1.0, round(bw * scale, 1))
    rh = max(1.0, round(bh * scale, 1))

    styles: list[str] = []
    classes: list[str] = []

    if depth == 0:
        classes.append("relative overflow-hidden")
        styles.append(f"width:{rw}px;height:{rh}px;")
    elif is_auto_layout_child:
        styles.append(f"width:{rw}px;min-height:{rh}px;flex-shrink:0;")
    else:
        classes.append("absolute")
        styles.append(f"left:{rx}px;top:{ry}px;width:{rw}px;height:{rh}px;")

    # Auto-layout -> Flex
    layout_mode = str(node.get("layoutMode") or "").upper()
    is_flex = layout_mode in {"HORIZONTAL", "VERTICAL"}
    if is_flex:
        classes.append("flex")
        classes.append("flex-row" if layout_mode == "HORIZONTAL" else "flex-col")
        gap = float(node.get("itemSpacing") or 0) * scale
        if gap > 0.5:
            styles.append(f"gap:{round(gap, 1)}px;")
        pt = float(node.get("paddingTop") or 0) * scale
        pr = float(node.get("paddingRight") or 0) * scale
        pb = float(node.get("paddingBottom") or 0) * scale
        pl = float(node.get("paddingLeft") or 0) * scale
        if any(v > 0.5 for v in (pt, pr, pb, pl)):
            styles.append(f"padding:{round(pt,1)}px {round(pr,1)}px {round(pb,1)}px {round(pl,1)}px;")

    # Corner radius
    cr = node.get("cornerRadius")
    if isinstance(cr, (int, float)) and cr > 0.5:
        styles.append(f"border-radius:{round(float(cr) * scale, 1)}px;")

    # Opacity
    op = node.get("opacity")
    if isinstance(op, (int, float)) and op < 0.99:
        styles.append(f"opacity:{round(max(0.0, float(op)), 2)};")

    # Fill / image
    fill_color, is_img = _extract_fill_color(node)
    if fill_color and ntype != "TEXT":
        styles.append(f"background:{fill_color};")

    # Border / stroke
    strokes = node.get("strokes") or []
    sw = float(node.get("strokeWeight") or 0) * scale
    if strokes and sw >= 0.5 and isinstance(strokes[0], dict) and strokes[0].get("visible", True) is not False:
        sc = safe_hex_color(strokes[0].get("color"), "#000000")
        styles.append(f"border:{round(sw, 1)}px solid {sc};")

    # Text node
    if ntype == "TEXT":
        chars = str(node.get("characters") or node.get("text") or "").strip()
        if not chars:
            return ""
        ts = node.get("style") or {}
        fs = max(8.0, float(ts.get("fontSize") or 16) * scale)
        fw = int(ts.get("fontWeight") or 400)
        ff = str(ts.get("fontFamily") or "Inter")
        align = str(ts.get("textAlignHorizontal") or "LEFT").lower()
        if align not in {"left", "center", "right", "justify"}:
            align = "left"
        tc = fill_color or "#111827"
        styles.append(
            f"color:{tc};font-family:'{escape_html(ff)}',Inter,sans-serif;"
            f"font-size:{round(fs, 1)}px;font-weight:{fw};text-align:{align};line-height:1.25;"
        )
        return f'<div class="{" ".join(classes)}" style="{"".join(styles)}">{escape_html(chars)}</div>'

    # Embedded SVG asset match
    if nid and nid in svg_map:
        return (
            f'<div class="{" ".join(classes)}" style="{"".join(styles)}">'
            f'{svg_map[nid]}</div>'
        )

    if is_img:
        aspect = round(rw / max(rh, 1.0), 3)
        return (
            f'<div class="{" ".join(classes)} overflow-hidden" style="{"".join(styles)}">'
            f'<img src="asset://placeholder_photo" data-aspect="{aspect}" class="w-full h-full object-cover" /></div>'
        )

    children_html: list[str] = []
    for ch in node.get("children") or []:
        if isinstance(ch, dict):
            c_html = _node_to_html(ch, bx, by, is_flex, svg_map, scale, depth + 1, node_count)
            if c_html:
                children_html.append(c_html)

    cls_attr = f' class="{" ".join(classes)}"' if classes else ""
    style_attr = f' style="{"".join(styles)}"' if styles else ""
    inner = "".join(children_html)
    data_name = f' data-name="{escape_html(name[:40])}"' if name and depth <= 1 else ""
    return f"<div{cls_attr}{style_attr}{data_name}>{inner}</div>"


def _parse_svg_assets(raw_assets: Any) -> dict[str, str]:
    out: dict[str, str] = {}
    if isinstance(raw_assets, dict):
        for k, v in raw_assets.items():
            if isinstance(v, str) and "<svg" in v.lower():
                out[str(k)] = v
    elif isinstance(raw_assets, list):
        for item in raw_assets:
            if isinstance(item, dict):
                key = str(item.get("id") or item.get("node_id") or item.get("name") or "")
                content = item.get("content") or item.get("svg") or ""
                if key and isinstance(content, str) and "<svg" in content.lower():
                    out[key] = content
    return out


class Figma2CodeAdapter(BaseSourceAdapter):
    source_name = "figma2code"
    required_any_keys = [("processed_metadata", "raw_metadata")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        # Strictly exclude 'test' split!
        target_split = "rest" if self.split == "train" else self.split
        if "test" in target_split.lower():
            target_split = "rest"
        chosen_split, ds = self._open_stream(target_split)
        if "test" in chosen_split.lower():
            raise RuntimeError(f"Refusing to ingest held-out Figma2Code split: {chosen_split}")

        emitted = 0
        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = f"{row.get('filekey', 'figma')}_{row.get('node_id', row_idx)}"
            sample_id = self.make_id(item_id)
            try:
                raw_meta = row.get("processed_metadata") or row.get("raw_metadata")
                if isinstance(raw_meta, str):
                    tree = json.loads(raw_meta)
                elif isinstance(raw_meta, dict):
                    tree = raw_meta
                else:
                    raise ValueError("Metadata is neither JSON string nor dict")
                root_node = tree.get("document") or tree.get("node") or tree
                bbox = root_node.get("absoluteBoundingBox") or root_node.get("bbox") or {}
                if isinstance(bbox, (list, tuple)) and len(bbox) >= 4:
                    bx, by, bw, bh = float(bbox[0]), float(bbox[1]), float(bbox[2]), float(bbox[3])
                else:
                    bx = float(bbox.get("x", 0))
                    by = float(bbox.get("y", 0))
                    bw = float(bbox.get("width", 1200))
                    bh = float(bbox.get("height", 800))
                max_dim = 1440.0
                scale = min(1.0, max_dim / max(bw, bh, 1.0))
                out_w = max(64, int(round(bw * scale)))
                out_h = max(64, int(round(bh * scale)))
                svg_map = _parse_svg_assets(row.get("svg_assets"))
                html = _node_to_html(root_node, bx, by, False, svg_map, scale, depth=0)
                annotation = str(row.get("annotation") or "").strip()
                prompt = annotation or f"Recreate this modern Figma UI layout ({out_w}x{out_h})."
                meta = {
                    "filekey": row.get("filekey"),
                    "node_id": row.get("node_id"),
                    "page_url": row.get("page_url"),
                    "orig_size": [bw, bh],
                }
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
                    width=out_w,
                    height=out_h,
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
                    notes=f"figma2code transpile error: {exc}",
                )
                if audit:
                    audit.log(sample_id, self.source_name, rec.bucket, rec.reason_code, "ingest", {"error": str(exc)})
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
