"""Adapter for cyberagent/crello mounting REAL bundled layer cutouts (zero grey placeholders!) + Latin filter."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any, Iterator, Optional

import numpy as np

from ..schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode
from .base import BaseSourceAdapter, escape_html, extract_dominant_color, safe_hex_color

_FALLBACK_TYPES = ["SvgElement", "TextElement", "ImageElement", "ColoredBackground", "SvgMaskElement"]
_FALLBACK_TEXT_ALIGN = ["", "left", "center", "right"]
_FALLBACK_FORMATS = [
    "Instagram Story", "Instagram", "Facebook", "Facebook cover", "Twitter", "Facebook AD",
    "Poster", "Instagram AD", "Tumblr", "Image", "Pinterest", "Flayer", "FB event cover",
    "Postcard", "Invitation", "Card", "Business card", "Gift certificate", "Email header",
    "LinkedIn", "YouTube", "Channel art", "Blog header", "Web banner",
]
_FALLBACK_CATEGORIES = [
    "holidaysCelebration", "foodDrinks", "fashionStyle", "businessFinance", "homeStuff",
    "handcraftArt", "beauty", "leisureEntertainment", "natureWildlife", "educationScience",
    "technology", "medical", "socialActivityCharity", "sportExtreme", "realEstateBuilding",
    "travel", "wedding", "petsAnimals", "familyKids", "music", "design", "healthWellness", "other",
]
_FALLBACK_FONTS = [
    "", "Montserrat", "Bebas Neue", "Raleway", "Josefin Sans", "Cantarell", "Playfair Display",
    "Oswald", "Blogger Sans", "Abril Fatface", "Prompt", "Comfortaa", "Rubik", "Open Sans",
    "Roboto", "Libre Baskerville", "Quicksand", "Dosis", "Podkova", "Lato", "Cormorant Infant",
    "Amatic Sc", "Fjalla One", "Playlist Script", "Arapey", "Baloo Tamma", "Graduate",
    "Titillium Web", "Kreon", "Nunito", "Rammetto One", "Anton", "Poiret One", "Alfa Slab One",
    "Play", "Righteous", "Space Mono", "Frank Ruhl Libre", "Yanone Kaffeesatz", "Pacifico",
    "Bangers", "Yellowtail", "Droid Serif", "Merriweather", "Racing Sans One", "Miriam Libre",
    "Crete Round", "Rubik One", "Bungee", "Sansita One", "Economica", "Patua One", "Caveat",
]


def _decode_label(raw: Any, feature: Any, fallback: list[str], default: str = "") -> str:
    if raw is None:
        return default
    if isinstance(raw, str):
        return raw
    if isinstance(raw, (int, np.integer)):
        idx = int(raw)
        if feature is not None and hasattr(feature, "int2str"):
            try:
                return str(feature.int2str(idx))
            except Exception:
                pass
        if 0 <= idx < len(fallback):
            return fallback[idx]
    return default


def _build_class_label_extractors(ds: Any) -> dict[str, Any]:
    feats = getattr(ds, "features", None) or {}
    out: dict[str, Any] = {}
    for col in ("type", "text_align", "format", "category", "font"):
        f = feats.get(col)
        out[col] = getattr(f, "feature", f) if f is not None else None
    return out


def _detect_normalized_coords(lefts: list[Any], tops: list[Any], widths: list[Any], heights: list[Any]) -> bool:
    vals: list[float] = []
    for arr in (lefts, tops, widths, heights):
        for v in arr:
            if v is None:
                continue
            try:
                fv = float(v)
                if np.isfinite(fv):
                    vals.append(abs(fv))
            except Exception:
                continue
    return bool(vals) and max(vals) <= 1.5


def _has_excessive_non_latin(texts: list[Any], max_ratio: float = 0.20) -> bool:
    """Detect Cyrillic/CJK/Arabic templates (e.g. 5d972ca9) that lack glyphs in Latin-only OFL pack."""
    letters = 0
    non_latin = 0
    for t in texts or []:
        if not t:
            continue
        for ch in str(t):
            if ch.isalpha():
                letters += 1
                if ord(ch) > 0x024F:  # beyond Basic Latin + Latin-1 + Latin Extended-A/B
                    non_latin += 1
    return letters > 0 and (non_latin / letters) > max_ratio


def _reconstruct_text_lines(text_val: str, line_ids: Any) -> str:
    if not text_val:
        return ""
    if not isinstance(line_ids, (list, tuple)) or len(line_ids) != len(text_val) or len(set(line_ids)) <= 1:
        return escape_html(text_val).replace("\n", "<br/>")
    lines: list[str] = []
    cur: list[str] = []
    prev_ln = line_ids[0]
    for ch, ln in zip(text_val, line_ids):
        if ln != prev_ln:
            lines.append(escape_html("".join(cur)))
            cur = [ch]
            prev_ln = ln
        else:
            cur.append(ch)
    if cur:
        lines.append(escape_html("".join(cur)))
    return "<br/>".join(lines)


def _pick_first_color(raw: Any, default: str = "") -> str:
    if isinstance(raw, (list, tuple)) and len(raw) > 0:
        first = raw[0]
        if isinstance(first, str) and first.strip():
            return safe_hex_color(first.strip(), default or "#111827")
        if isinstance(first, (int, float)) and len(raw) >= 3:
            return safe_hex_color(raw[:3], default or "#111827")
    if isinstance(raw, str) and raw.strip():
        return safe_hex_color(raw.strip(), default or "#111827")
    return default


def _save_layer_png(img_obj: Any, assets_dir: Optional[Path], item_id: str, idx: int) -> Optional[str]:
    """Save Crello's bundled PIL layer cutout to `<assets_dir>/<item_id>_<idx>.png` and return `asset://crello/...`."""
    if img_obj is None or assets_dir is None:
        return None
    try:
        assets_dir.mkdir(parents=True, exist_ok=True)
        fname = f"{item_id}_{idx}.png"
        out_fp = assets_dir / fname
        if not out_fp.exists():
            im = img_obj.convert("RGBA")
            im.thumbnail((1200, 1200))
            im.save(out_fp, format="PNG", optimize=True)
        return f"asset://crello/{fname}"
    except Exception:
        return None


def _transpile_crello_row(
    row: dict[str, Any],
    label_feats: Optional[dict[str, Any]] = None,
    assets_dir: Optional[Path] = None,
    default_w: int = 1080,
    default_h: int = 1080,
) -> tuple[str, int, int, str, dict[str, Any], bool]:
    """Transpile Crello v4 row mounting real bundled PNG cutouts. Last return value = `is_non_latin`."""
    lf = label_feats or {}
    texts = row.get("text") or []
    if _has_excessive_non_latin(texts):
        return "", 0, 0, "", {}, True

    cw = max(64, int(float(row.get("canvas_width") or default_w)))
    ch = max(64, int(float(row.get("canvas_height") or default_h)))
    scale = min(1.0, 1200.0 / max(cw, ch, 1))
    out_w = max(64, int(round(cw * scale)))
    out_h = max(64, int(round(ch * scale)))
    item_id = str(row.get("id") or "crello")

    lefts = row.get("left") or []
    tops = row.get("top") or []
    widths = row.get("width") or []
    heights = row.get("height") or []
    angles = row.get("angle") or []
    opacities = row.get("opacity") or []
    types = row.get("type") or []
    colors = row.get("color") or []
    text_colors = row.get("text_color") or []
    font_sizes = row.get("font_size") or []
    font_bolds = row.get("font_bold") or []
    font_italics = row.get("font_italic") or []
    text_lines = row.get("text_line") or []
    text_aligns = row.get("text_align") or []
    capitalizes = row.get("capitalize") or []
    line_heights = row.get("line_height") or []
    letter_spacings = row.get("letter_spacing") or []
    images = row.get("image") or []
    font_names = row.get("font") or []

    n_elems = int(row.get("length") or 0) or max(len(lefts), len(texts), len(types))
    is_norm = _detect_normalized_coords(lefts, tops, widths, heights)

    def _coord(val: Any, dim_px: float) -> float:
        try:
            fv = float(val)
        except Exception:
            return 0.0
        return round(fv * dim_px, 1) if is_norm else round(fv * scale, 1)

    bg_color = "#ffffff"
    layer_html: list[str] = []
    mounted_count = 0

    for i in range(n_elems):
        x = _coord(lefts[i] if i < len(lefts) else 0, out_w)
        y = _coord(tops[i] if i < len(tops) else 0, out_h)
        w = max(2.0, _coord(widths[i] if i < len(widths) else 0.1, out_w))
        h = max(2.0, _coord(heights[i] if i < len(heights) else 0.1, out_h))
        angle = float(angles[i]) if i < len(angles) and angles[i] is not None else 0.0
        opacity = float(opacities[i]) if i < len(opacities) and opacities[i] is not None else 1.0
        opacity = max(0.0, min(1.0, opacity))
        elem_type = _decode_label(types[i] if i < len(types) else None, lf.get("type"), _FALLBACK_TYPES, "SvgElement")
        img_obj = images[i] if i < len(images) else None

        transform = f"transform:rotate({round(angle, 1)}deg);" if abs(angle) > 0.5 else ""
        op_css = f"opacity:{round(opacity, 2)};" if opacity < 0.99 else ""

        if elem_type == "ColoredBackground":
            c = _pick_first_color(colors[i] if i < len(colors) else None, "")
            if not c and img_obj is not None:
                c = extract_dominant_color(img_obj, "#ffffff")
            if i == 0 and w >= out_w * 0.90 and h >= out_h * 0.90 and c:
                bg_color = c
                continue
            if c:
                layer_html.append(
                    f'  <div style="position:absolute;left:{x}px;top:{y}px;width:{w}px;height:{h}px;'
                    f'background:{c};{op_css}{transform}z-index:{i + 1};"></div>'
                )
            continue

        if elem_type == "TextElement":
            raw_text = str(texts[i]).strip() if i < len(texts) and texts[i] is not None else ""
            if not raw_text:
                continue
            if i < len(capitalizes) and capitalizes[i]:
                raw_text = raw_text.upper()
            text_html = _reconstruct_text_lines(raw_text, text_lines[i] if i < len(text_lines) else None)
            tc = _pick_first_color(text_colors[i] if i < len(text_colors) else None, "")
            if not tc:
                tc = _pick_first_color(colors[i] if i < len(colors) else None, "#111827")

            fs_raw = float(font_sizes[i]) if i < len(font_sizes) and font_sizes[i] is not None else 24.0
            fs = max(10.0, min(220.0, fs_raw * out_h if is_norm else fs_raw * scale))
            line_ids_i = text_lines[i] if i < len(text_lines) else None
            is_single_line = "\n" not in raw_text and (not isinstance(line_ids_i, (list, tuple)) or len(set(line_ids_i)) <= 1)
            if is_single_line and len(raw_text) >= 4:
                max_fit_fs = (w * 1.05) / (len(raw_text) * 0.56)
                if max_fit_fs < fs:
                    fs = max(10.0, max_fit_fs)
            lh_raw = float(line_heights[i]) if i < len(line_heights) and line_heights[i] is not None else 1.15
            lh = max(0.95, min(1.8, lh_raw if 0.5 <= lh_raw <= 2.5 else 1.15))
            ls_raw = float(letter_spacings[i]) if i < len(letter_spacings) and letter_spacings[i] is not None else 0.0
            ls_css = f"letter-spacing:{round(ls_raw * scale, 2)}px;" if abs(ls_raw) > 0.1 else ""

            align = _decode_label(text_aligns[i] if i < len(text_aligns) else None, lf.get("text_align"), _FALLBACK_TEXT_ALIGN, "left")
            if align not in {"left", "center", "right", "justify"}:
                align = "left"
            font_name = _decode_label(font_names[i] if i < len(font_names) else None, lf.get("font"), _FALLBACK_FONTS, "Inter")
            if not font_name or font_name.isdigit():
                font_name = "Inter"

            bold_arr = font_bolds[i] if i < len(font_bolds) else []
            italic_arr = font_italics[i] if i < len(font_italics) else []
            fw = 700 if (isinstance(bold_arr, (list, tuple)) and bold_arr and any(bold_arr)) else 400
            fst = "font-style:italic;" if (isinstance(italic_arr, (list, tuple)) and italic_arr and any(italic_arr)) else ""

            ws_css = "white-space:nowrap;" if is_single_line else "white-space:normal;"
            jc = "center" if align == "center" else ("flex-end" if align == "right" else "flex-start")
            layer_html.append(
                f'  <div style="position:absolute;left:{x}px;top:{y}px;width:{max(w, fs * 1.5)}px;min-height:{h}px;'
                f'display:flex;flex-direction:column;justify-content:center;align-items:{jc};'
                f'color:{tc};font-family:\'{escape_html(font_name)}\',Inter,sans-serif;'
                f'font-size:{round(fs, 1)}px;font-weight:{fw};{fst}line-height:{round(lh, 2)};{ls_css}'
                f'text-align:{align};{ws_css}{transform}{op_css}z-index:{i + 1};">'
                f'{text_html}</div>'
            )
            continue

        # ImageElement / SvgMaskElement / SvgElement: mount REAL bundled PNG layer cutout via Takumi `images`!
        asset_uri = _save_layer_png(img_obj, assets_dir, item_id, i)
        if asset_uri:
            mounted_count += 1
            fit = "cover" if elem_type in {"ImageElement", "SvgMaskElement"} else "contain"
            layer_html.append(
                f'  <img src="{asset_uri}" style="position:absolute;left:{x}px;top:{y}px;width:{w}px;height:{h}px;'
                f'object-fit:{fit};{transform}{op_css}z-index:{i + 1};" />'
            )
        elif elem_type == "SvgElement":
            c = _pick_first_color(colors[i] if i < len(colors) else None, "#94a3b8")
            layer_html.append(
                f'  <div style="position:absolute;left:{x}px;top:{y}px;width:{w}px;height:{h}px;'
                f'background:{c};{transform}{op_css}z-index:{i + 1};"></div>'
            )

    html = (
        f'<div tw="relative overflow-hidden" '
        f'style="position:relative;overflow:hidden;width:{out_w}px;height:{out_h}px;'
        f'background:{bg_color};font-family:Inter,sans-serif;">\n'
        + "\n".join(layer_html)
        + "\n</div>"
    )

    fmt = _decode_label(row.get("format"), lf.get("format"), _FALLBACK_FORMATS, "poster")
    category = _decode_label(row.get("category"), lf.get("category"), _FALLBACK_CATEGORIES, "design")
    title = str(row.get("title") or "").strip()
    keywords = row.get("keywords") or []
    kw_str = ", ".join(str(k) for k in keywords[:8]) if isinstance(keywords, list) else str(keywords)
    prompt = f"Create a {fmt} design for {category}"
    if title:
        prompt += f": {title}"
    if kw_str:
        prompt += f" ({kw_str})"

    meta = {
        "format": fmt,
        "category": category,
        "title": title,
        "canvas_width": cw,
        "canvas_height": ch,
        "mounted_assets": mounted_count,
        "element_count": n_elems,
    }
    return html, out_w, out_h, prompt, meta, False


class CrelloAdapter(BaseSourceAdapter):
    source_name = "crello"
    required_any_keys = [("canvas_width", "elements"), ("id", "format", "category")]

    def __init__(self, cfg: dict[str, Any], seed: int = 42, token: Optional[str] = None, assets_dir: Optional[Path] = None):
        super().__init__(cfg, seed=seed, token=token)
        self.assets_dir = Path(assets_dir) if assets_dir else None

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        chosen_split, ds = self._open_stream(self.split)
        label_feats = _build_class_label_extractors(ds)
        emitted = 0
        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or f"{chosen_split}_{row_idx}")
            sample_id = self.make_id(item_id)
            try:
                html, w, h, prompt, meta, is_non_latin = _transpile_crello_row(
                    row, label_feats=label_feats, assets_dir=self.assets_dir
                )
                if is_non_latin:
                    if audit:
                        audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.NON_ENGLISH, "ingest", {"reason": "non_latin_script"})
                    continue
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
