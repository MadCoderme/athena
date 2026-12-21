"""Adapter for xcodemind/Figma2Code -> canonical HTML + Tailwind (exact live schema, excludes test split)."""

from __future__ import annotations

import json
import math
import re
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode
from .base import BaseSourceAdapter, escape_html, safe_hex_color


def _rgba_with_opacity(color_dict: Any, opacity: float = 1.0) -> str:
    if not isinstance(color_dict, dict):
        return safe_hex_color(color_dict, "#000000")
    r = max(0, min(255, int(round(float(color_dict.get("r", 0)) * 255.0))))
    g = max(0, min(255, int(round(float(color_dict.get("g", 0)) * 255.0))))
    b = max(0, min(255, int(round(float(color_dict.get("b", 0)) * 255.0))))
    a = float(color_dict.get("a", 1.0)) * float(opacity)
    if a >= 0.99:
        return f"#{r:02x}{g:02x}{b:02x}"
    return f"rgba({r},{g},{b},{round(max(0.0, min(1.0, a)), 3)})"


def _gradient_linear_css(fill: dict[str, Any]) -> Optional[str]:
    stops = fill.get("gradientStops") or []
    if not stops:
        return None
    handles = fill.get("gradientHandlePositions") or []
    angle = 180.0
    if len(handles) >= 2 and isinstance(handles[0], dict) and isinstance(handles[1], dict):
        dx = float(handles[1].get("x", 0)) - float(handles[0].get("x", 0))
        dy = float(handles[1].get("y", 1)) - float(handles[0].get("y", 0))
        angle = (math.degrees(math.atan2(dy, dx)) + 90.0) % 360.0
    fill_op = float(fill.get("opacity", 1.0))
    stop_strs = [
        f"{_rgba_with_opacity(s.get('color'), fill_op)} {round(float(s.get('position', 0)) * 100, 1)}%"
        for s in stops
        if isinstance(s, dict)
    ]
    return f"linear-gradient({round(angle, 1)}deg, {', '.join(stop_strs)})" if stop_strs else None


def _extract_fill_info(node: dict[str, Any]) -> dict[str, Any]:
    """Return resolved fill background CSS, imageRef, and solid ink color."""
    info: dict[str, Any] = {"bg_css": None, "ink_css": None, "image_ref": None, "is_image": False}
    fills = node.get("fills") or node.get("fill") or []
    if isinstance(fills, dict):
        fills = [fills]
    for f in fills:
        if not isinstance(f, dict) or f.get("visible", True) is False:
            continue
        ftype = str(f.get("type") or "").upper()
        fop = float(f.get("opacity", 1.0))
        if ftype == "IMAGE":
            ref = f.get("imageRef") or ""
            info["is_image"] = True
            info["image_ref"] = str(ref) if ref else None
            return info
        if ftype == "GRADIENT_LINEAR":
            grad = _gradient_linear_css(f)
            if grad:
                info["bg_css"] = grad
                if f.get("gradientStops"):
                    info["ink_css"] = _rgba_with_opacity(f["gradientStops"][0].get("color"), fop)
                return info
        if ftype == "SOLID" or "color" in f:
            c = _rgba_with_opacity(f.get("color"), fop)
            info["bg_css"] = c
            info["ink_css"] = c
            return info
    bg = node.get("backgroundColor")
    if bg:
        c = _rgba_with_opacity(bg, 1.0)
        info["bg_css"] = c
        info["ink_css"] = c
    return info


def _parse_svg_assets(raw_assets: Any) -> dict[str, str]:
    """Build multi-key lookup map for Figma2Code `svg_assets` (`[{path, svg}, ...]`)."""
    out: dict[str, str] = {}
    if isinstance(raw_assets, dict):
        for k, v in raw_assets.items():
            if isinstance(v, str) and "<svg" in v.lower():
                ks = str(k)
                out[ks] = v
                out[ks.split("/")[-1]] = v
    elif isinstance(raw_assets, list):
        for item in raw_assets:
            if not isinstance(item, dict):
                continue
            content = item.get("svg") or item.get("content") or ""
            if not isinstance(content, str) or "<svg" not in content.lower():
                continue
            p = str(item.get("path") or item.get("id") or item.get("node_id") or item.get("name") or "")
            if not p:
                continue
            out[p] = content
            base = p.split("/")[-1]
            out[base] = content
            stem = base.rsplit(".", 1)[0]
            out[stem] = content
            out[stem.replace("_", ":").replace("-", ";")] = content
    return out


def _normalize_inline_svg(svg: str, w: float, h: float) -> str:
    s = re.sub(r"<\?xml[\s\S]*?\?>", "", svg, flags=re.IGNORECASE).strip()
    # Fit cleanly inside parent container box
    s = re.sub(
        r"<svg\b([^>]*)>",
        lambda m: (
            "<svg "
            + re.sub(r'\s+(?:width|height)\s*=\s*["\'][^"\']*["\']', "", m.group(1), flags=re.IGNORECASE).strip()
            + f' width="{max(1, int(round(w)))}" height="{max(1, int(round(h)))}" style="width:100%;height:100%;display:block;">'
        ),
        s,
        count=1,
        flags=re.IGNORECASE,
    )
    return s


_SVG_PRIM_RE = re.compile(r"<(?:path|circle|rect|ellipse|polygon|polyline|line)\b", re.IGNORECASE)


def _is_safe_compact_svg(svg: str, max_prims: int = 500, max_bytes: int = 12000) -> bool:
    """Reject base64-wrapped raster SVGs and giant path dumps BEFORE inlining into HTML."""
    if not svg or len(svg) > max_bytes:
        return False
    lower = svg.lower()
    if "<image" in lower or "data:image/" in lower:
        return False
    return len(_SVG_PRIM_RE.findall(svg)) <= max_prims


def _lookup_svg(svg_map: dict[str, str], image_ref: Optional[str], node_id: str) -> Optional[str]:
    if image_ref:
        for key in (image_ref, image_ref.split("/")[-1], image_ref.split("/")[-1].rsplit(".", 1)[0]):
            if key in svg_map and _is_safe_compact_svg(svg_map[key]):
                return svg_map[key]
    if node_id:
        norm = node_id.replace(":", "_").replace(";", "-")
        for key in (node_id, norm, f"{norm}.svg", f"assets/svg_assets/{norm}.svg"):
            if key in svg_map and _is_safe_compact_svg(svg_map[key]):
                return svg_map[key]
    return None


def _get_node_bbox(node: dict[str, Any], parent_x: float, parent_y: float) -> tuple[float, float, float, float]:
    bbox = node.get("absoluteBoundingBox") or node.get("bbox") or {}
    if isinstance(bbox, (list, tuple)) and len(bbox) >= 4:
        return float(bbox[0]), float(bbox[1]), float(bbox[2]), float(bbox[3])
    bx = float(bbox.get("x", parent_x))
    by = float(bbox.get("y", parent_y))
    bw = float(bbox.get("width", node.get("width", 100)))
    bh = float(bbox.get("height", node.get("height", 40)))
    # Clamp unclipped masked cutouts via absoluteRenderBounds when strictly smaller
    rb = node.get("absoluteRenderBounds")
    if isinstance(rb, dict) and {"x", "y", "width", "height"}.issubset(rb.keys()):
        rw, rh = float(rb["width"]), float(rb["height"])
        if 0 < rw < bw * 0.98 or 0 < rh < bh * 0.98:
            if float(rb["x"]) >= bx - 2 and float(rb["y"]) >= by - 2:
                return float(rb["x"]), float(rb["y"]), rw, rh
    return bx, by, bw, bh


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
    if depth > 14 or node_count[0] > 400:
        return ""
    # Skip hidden nodes, zero-opacity layers, and invisible alpha masks!
    if node.get("visible", True) is False or node.get("isMask") is True:
        return ""
    op = node.get("opacity")
    if isinstance(op, (int, float)) and float(op) <= 0.01:
        return ""
    node_count[0] += 1

    ntype = str(node.get("type") or "FRAME").upper()
    nid = str(node.get("id") or "")
    bx, by, bw, bh = _get_node_bbox(node, parent_x, parent_y)
    if bw <= 0 or bh <= 0:
        return ""

    rx = round((bx - parent_x) * scale, 1)
    ry = round((by - parent_y) * scale, 1)
    rw = max(1.0, round(bw * scale, 1))
    rh = max(1.0, round(bh * scale, 1))

    styles: list[str] = []
    classes: list[str] = []
    is_abs_override = str(node.get("layoutPositioning") or "").upper() == "ABSOLUTE"
    clips = bool(node.get("clipsContent", False))
    hug_v = str(node.get("layoutSizingVertical") or "").upper() == "HUG"
    hug_h = str(node.get("layoutSizingHorizontal") or "").upper() == "HUG"
    is_single_line_hug_text = (
        ntype == "TEXT"
        and hug_h
        and "\n" not in str(node.get("characters") or node.get("text") or "").strip()
    )

    if depth == 0:
        classes.append("relative overflow-hidden")
        styles.append(f"position:relative;overflow:hidden;width:{rw}px;height:{rh}px;")
    elif is_auto_layout_child and not is_abs_override:
        w_prop = "width:auto;" if is_single_line_hug_text else f"width:{rw}px;"
        h_prop = f"min-height:{rh}px;" if (ntype == "TEXT" or hug_v) else f"height:{rh}px;"
        styles.append(f"position:relative;{w_prop}{h_prop}flex-shrink:0;")
    else:
        classes.append("absolute")
        w_prop = "width:auto;" if is_single_line_hug_text else f"width:{rw}px;"
        h_prop = f"min-height:{rh}px;" if (ntype == "TEXT" or hug_v) else f"height:{rh}px;"
        styles.append(f"position:absolute;left:{rx}px;top:{ry}px;{w_prop}{h_prop}")

    if clips and depth > 0:
        classes.append("overflow-hidden")
        styles.append("overflow:hidden;")

    # Auto-layout -> Flex
    layout_mode = str(node.get("layoutMode") or "").upper()
    is_flex = layout_mode in {"HORIZONTAL", "VERTICAL"}
    if is_flex:
        classes.append("flex")
        if layout_mode == "HORIZONTAL":
            classes.append("flex-row")
            styles.append("display:flex;flex-direction:row;")
        else:
            classes.append("flex-col")
            styles.append("display:flex;flex-direction:column;")

        if str(node.get("layoutWrap") or "").upper() == "WRAP":
            styles.append("flex-wrap:wrap;")

        prim_align = str(node.get("primaryAxisAlignItems") or "").upper()
        jc_map = {"MIN": "flex-start", "CENTER": "center", "MAX": "flex-end", "SPACE_BETWEEN": "space-between"}
        if prim_align in jc_map:
            styles.append(f"justify-content:{jc_map[prim_align]};")

        counter_align = str(node.get("counterAxisAlignItems") or "").upper()
        ai_map = {"MIN": "flex-start", "CENTER": "center", "MAX": "flex-end", "BASELINE": "baseline"}
        if counter_align in ai_map:
            styles.append(f"align-items:{ai_map[counter_align]};")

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
    elif isinstance(node.get("rectangleCornerRadii"), list) and len(node["rectangleCornerRadii"]) == 4:
        rads = [round(float(v) * scale, 1) for v in node["rectangleCornerRadii"]]
        if any(v > 0.5 for v in rads):
            styles.append(f"border-radius:{rads[0]}px {rads[1]}px {rads[2]}px {rads[3]}px;")

    if isinstance(op, (int, float)) and float(op) < 0.99:
        styles.append(f"opacity:{round(float(op), 2)};")

    fill_info = _extract_fill_info(node)
    if fill_info["bg_css"] and ntype != "TEXT":
        styles.append(f"background:{fill_info['bg_css']};")

    # Border / stroke
    strokes = node.get("strokes") or []
    sw = float(node.get("strokeWeight") or 0) * scale
    if strokes and sw >= 0.5 and isinstance(strokes[0], dict) and strokes[0].get("visible", True) is not False:
        sc = _rgba_with_opacity(strokes[0].get("color"), float(strokes[0].get("opacity", 1.0)))
        styles.append(f"border:{round(sw, 1)}px solid {sc};")

    # TEXT node
    if ntype == "TEXT":
        chars = str(node.get("characters") or node.get("text") or "").strip()
        if not chars:
            return ""
        ts = node.get("style") or {}
        if str(ts.get("textCase") or "").upper() == "UPPER":
            chars = chars.upper()
        fs = max(8.0, float(ts.get("fontSize") or 16) * scale)
        fw = int(ts.get("fontWeight") or 400)
        ff = str(ts.get("fontFamily") or "Inter")
        align = str(ts.get("textAlignHorizontal") or "LEFT").lower()
        if align not in {"left", "center", "right", "justify"}:
            align = "left"
        lh_px = ts.get("lineHeightPx")
        lh_css = f"line-height:{round(max(fs, float(lh_px) * scale), 1)}px;" if lh_px else "line-height:1.25;"
        ls = ts.get("letterSpacing")
        ls_css = f"letter-spacing:{round(float(ls) * scale, 2)}px;" if ls and abs(float(ls)) > 0.1 else ""
        tc = fill_info["ink_css"] or "#111827"
        ws_css = "white-space:pre-wrap;" if "\n" in chars else ("white-space:nowrap;" if is_single_line_hug_text else "")
        styles.append(
            f"color:{tc};font-family:'{escape_html(ff)}',Inter,sans-serif;"
            f"font-size:{round(fs, 1)}px;font-weight:{fw};text-align:{align};{lh_css}{ls_css}{ws_css}"
        )
        return f'<div tw="{" ".join(classes)}" style="{"".join(styles)}">{escape_html(chars)}</div>'

    # Embedded SVG asset match (via fills[k].imageRef OR node.id!) — strictly compact non-raster SVGs only!
    matched_svg = _lookup_svg(svg_map, fill_info["image_ref"], nid)
    if matched_svg:
        clean_styles = [s for s in styles if not s.startswith("background:")]
        return (
            f'<div tw="{" ".join(classes)}" style="{"".join(clean_styles)}">'
            f'{_normalize_inline_svg(matched_svg, rw, rh)}</div>'
        )

    # Raster image or stripped oversized SVG slot (no base64 blobs leaked!)
    if fill_info["is_image"]:
        return (
            f'<div tw="{" ".join(classes)} overflow-hidden" style="{"".join(styles)}overflow:hidden;'
            f'background:linear-gradient(135deg,#cbd5e1,#94a3b8);"></div>'
        )

    children_html: list[str] = []
    for ch in node.get("children") or []:
        if isinstance(ch, dict):
            c_html = _node_to_html(ch, bx, by, is_flex, svg_map, scale, depth + 1, node_count)
            if c_html:
                children_html.append(c_html)

    # Flatten redundant invisible single-child wrapper containers to cut token bloat!
    has_visual = bool(fill_info["bg_css"] or strokes or cr or (isinstance(op, (int, float)) and float(op) < 0.99))
    if depth > 0 and not has_visual and not is_flex and len(children_html) == 1:
        return children_html[0]

    tw_attr = f' tw="{" ".join(classes)}"' if classes else ""
    style_attr = f' style="{"".join(styles)}"' if styles else ""
    return f"<div{tw_attr}{style_attr}>{''.join(children_html)}</div>"


def _extract_prompt(row: dict[str, Any], out_w: int, out_h: int) -> str:
    raw_ann = row.get("annotation")
    if isinstance(raw_ann, dict):
        ann = raw_ann
    elif isinstance(raw_ann, str) and raw_ann.strip().startswith("{"):
        try:
            ann = json.loads(raw_ann)
        except Exception:
            ann = {}
    else:
        return str(raw_ann or "").strip() or f"Recreate this modern Figma UI layout ({out_w}x{out_h})."

    desc = str(ann.get("description") or "").strip()
    parts = [str(ann.get(k)) for k in ("platform", "theme", "content") if ann.get(k)]
    prefix = f"[{' · '.join(parts)}] " if parts else ""
    return (prefix + desc).strip() or f"Recreate this modern Figma UI layout ({out_w}x{out_h})."


class Figma2CodeAdapter(BaseSourceAdapter):
    source_name = "figma2code"
    required_any_keys = [("processed_metadata", "raw_metadata")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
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
                tree = json.loads(raw_meta) if isinstance(raw_meta, str) else raw_meta
                if not isinstance(tree, dict):
                    raise ValueError("Metadata is neither JSON string nor dict")
                root_node = tree.get("document") or tree.get("node") or tree
                bx, by, bw, bh = _get_node_bbox(root_node, 0.0, 0.0)
                max_dim = 1440.0
                scale = min(1.0, max_dim / max(bw, bh, 1.0))
                out_w = max(64, int(round(bw * scale)))
                out_h = max(64, int(round(bh * scale)))
                svg_map = _parse_svg_assets(row.get("svg_assets"))
                html = _node_to_html(root_node, bx, by, False, svg_map, scale, depth=0)
                prompt = _extract_prompt(row, out_w, out_h)
                meta = {
                    "filekey": row.get("filekey"),
                    "node_id": row.get("node_id"),
                    "page_url": row.get("page_url"),
                    "orig_size": [bw, bh],
                    "svg_assets_count": len(row.get("svg_assets") or []),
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
