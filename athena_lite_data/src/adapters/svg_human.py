"""Adapters for human SVG sources: InternSVG/SAgoge (stage2 illustration+icon), nyuuzyou/svgrepo (multi-color), fereab/wikipedia-svg."""

from __future__ import annotations

import json
import re
from typing import Any, Iterator, Optional

try:
    from datasets import load_dataset
except ImportError:  # pragma: no cover
    load_dataset = None  # type: ignore[assignment]

from ..schema import AuditLogger, Bucket, CanonicalRecord, LicenseTier, ReasonCode
from .base import BaseSourceAdapter, extract_first_html_or_svg

_SVG_PRIMITIVE_RE = re.compile(r"<(?:path|circle|rect|ellipse|polygon|polyline|line)\b", re.IGNORECASE)
_COLOR_RE = re.compile(r"#(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{3})\b|rgba?\([^)]+\)", re.IGNORECASE)
_CHEM_HINT_RE = re.compile(r"\b(?:smiles|molecule|benzene|chemistry|compound|iupac|bond|atom|carbon)\b", re.IGNORECASE)
_WHITE_SET = {"#fff", "#ffffff", "rgb(255,255,255)", "rgb(255, 255, 255)", "none", "transparent"}


def _count_svg_primitives(svg: str) -> int:
    return len(_SVG_PRIMITIVE_RE.findall(svg))


def _count_distinct_colors(svg: str) -> int:
    cols = {c.lower().replace(" ", "") for c in _COLOR_RE.findall(svg)}
    cols -= {w.replace(" ", "") for w in _WHITE_SET}
    return len(cols)


def _has_valid_viewbox_or_dims(svg: str) -> bool:
    m = re.search(r'viewBox\s*=\s*["\']\s*[\d.\-]+\s+[\d.\-]+\s+([\d.]+)\s+([\d.]+)\s*["\']', svg, re.IGNORECASE)
    if m and float(m.group(1)) > 0 and float(m.group(2)) > 0:
        return True
    has_w = bool(re.search(r'\bwidth\s*=\s*["\'][\d.]+', svg, re.IGNORECASE))
    has_h = bool(re.search(r'\bheight\s*=\s*["\'][\d.]+', svg, re.IGNORECASE))
    return has_w and has_h


def _extract_svg_from_row(row: dict[str, Any]) -> str:
    for key in ("svg_content", "svg", "svg_code", "output", "content", "code", "answer", "response", "text"):
        val = row.get(key)
        if isinstance(val, str) and "<svg" in val.lower():
            parsed = extract_first_html_or_svg(val)
            if parsed and parsed[0] == "svg":
                return parsed[1]
            m = re.search(r"(<svg[\s\S]*?</svg>)", val, re.IGNORECASE)
            if m:
                return m.group(1)
    for key in ("conversations", "messages"):
        msgs = row.get(key)
        if isinstance(msgs, list):
            for m in reversed(msgs):
                if isinstance(m, dict):
                    txt = str(m.get("value") or m.get("content") or "")
                    if "<svg" in txt.lower():
                        mm = re.search(r"(<svg[\s\S]*?</svg>)", txt, re.IGNORECASE)
                        if mm:
                            return mm.group(1)
    return ""


def _extract_prompt_from_row(row: dict[str, Any], default: str) -> str:
    for key in ("instruction", "prompt", "caption", "title", "name", "description", "query", "text"):
        val = row.get(key)
        if isinstance(val, str) and val.strip() and "<svg" not in val.lower():
            cleaned = re.sub(r"^.*?Instruction:\s*", "", val, flags=re.IGNORECASE | re.DOTALL).strip()
            cleaned = re.sub(r"Image:\s*<image>\s*", "", cleaned, flags=re.IGNORECASE).strip()
            return (cleaned or val.strip())[:400]
    return default


class SAgogeAdapter(BaseSourceAdapter):
    """Streams ONLY InternSVG/SAgoge illustration & icon shards (skips stage1/chem!), multi-color only."""

    source_name = "sagoge"
    required_any_keys = [("output", "svg", "svg_code", "conversations", "messages", "content", "code", "text")]

    DEFAULT_DATA_FILES = [
        "stage2/illustration/text2svg/text2svg_alpaca.jsonl",
        "stage2/icon/generation/text2svg/text2svg_alpaca.jsonl",
    ]

    def _open_stream(self, split: Optional[str] = None) -> tuple[str, Any]:
        if load_dataset is None:
            raise ImportError("datasets library is not installed.")
        data_files = self.cfg.get("data_files") or self.DEFAULT_DATA_FILES
        ds = load_dataset(
            self.hf_id,
            data_files={"train": data_files},
            split="train",
            streaming=True,
            token=self.token,
        )
        return "stage2_illus_icon", ds

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        chosen_split, ds = self._open_stream(self.split)
        min_colors = int(self.cfg.get("min_colors", 2))
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or f"sagoge_{row_idx}")
            sample_id = self.make_id(item_id)
            svg = _extract_svg_from_row(row)
            prompt = _extract_prompt_from_row(row, "Create a clean multi-color vector illustration.")
            if not svg:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest", {"reason": "no_svg"})
                continue
            if _CHEM_HINT_RE.search(prompt):
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.CHEMISTRY_CAP_EXCEEDED, "ingest")
                continue

            n_colors = _count_distinct_colors(svg)
            if n_colors < min_colors:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.H7_SVG_GARBAGE, "ingest", {"colors": n_colors, "reason": "monochrome_skipped"})
                continue

            prims = _count_svg_primitives(svg)
            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=self.origin_type,
                license_tier=self.license_tier,
                license_note=f"{self.license_note}; sub_source={chosen_split}",
                domain=self.domain,
                task_type="create",
                prompt=prompt,
                code_format="svg",
                canonical_code=svg,
                raw_metadata_json=json.dumps({"sub_source": chosen_split, "colors": n_colors, "primitives": prims}, ensure_ascii=False),
                width=512,
                height=512,
                svg_primitive_count=prims,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break


class SVGRepoAdapter(BaseSourceAdapter):
    """Adapter for nyuuzyou/svgrepo enforcing multi-color icons/illustrations (<=350 primitives, valid viewBox)."""

    source_name = "svgrepo"
    required_any_keys = [("svg_content", "svg", "content", "svg_code", "text", "code")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        split_pref = self.split if self.split not in {"train", "default"} else "cc0"
        chosen_split, ds = self._open_stream(split_pref)
        max_prims = int(self.cfg.get("max_primitives", 350))
        min_colors = int(self.cfg.get("min_colors", 2))
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or row.get("name") or row.get("slug") or f"svgrepo_{row_idx}")
            sample_id = self.make_id(item_id)
            svg = _extract_svg_from_row(row)
            prompt = _extract_prompt_from_row(row, f"Clean multi-color vector icon: {item_id}")
            if not svg:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest", {"reason": "no_svg"})
                continue

            prims = _count_svg_primitives(svg)
            n_colors = _count_distinct_colors(svg)
            valid_vb = _has_valid_viewbox_or_dims(svg)

            # Skip monochrome single-color glyphs so Gate A/training focus on rich multi-color vectors
            if n_colors < min_colors:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.H7_SVG_GARBAGE, "ingest", {"colors": n_colors, "reason": "monochrome_skipped"})
                continue

            bucket = Bucket.ACCEPTED.value
            reason = ReasonCode.OK.value
            if not valid_vb or prims == 0 or prims > max_prims:
                bucket = Bucket.QUARANTINED_HYGIENE.value
                reason = ReasonCode.H7_SVG_GARBAGE.value
                if audit:
                    audit.log(sample_id, self.source_name, bucket, reason, "ingest", {"primitives": prims, "valid_viewbox": valid_vb})

            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=self.origin_type,
                license_tier=self.license_tier,
                license_note=str(row.get("license") or self.license_note),
                domain=self.domain,
                task_type="create",
                prompt=prompt,
                code_format="svg",
                canonical_code=svg,
                raw_metadata_json=json.dumps({"license": row.get("license"), "primitives": prims, "colors": n_colors, "data_pack": row.get("data_pack")}, ensure_ascii=False),
                width=512,
                height=512,
                bucket=bucket,
                reason_code=reason,
                svg_primitive_count=prims,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break


class WikipediaSVGAdapter(BaseSourceAdapter):
    """Adapter for fereab/wikipedia-svg — strictly flagged research_nc (cc-by-nc-4.0)."""

    source_name = "wikipedia_svg"
    required_any_keys = [("svg_content", "svg", "content", "svg_code", "url")]

    def __init__(self, cfg: dict[str, Any], seed: int = 42, token: Optional[str] = None, include_nc: bool = False):
        super().__init__(cfg, seed=seed, token=token)
        self.license_tier = LicenseTier.RESEARCH_NC.value
        self.include_nc = include_nc

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        if not self.include_nc:
            print(f"[SKIP] {self.source_name} disabled (cc-by-nc-4.0). Pass --include-nc to enable.")
            return
        chosen_split, ds = self._open_stream(self.split)
        emitted = 0
        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or row.get("name") or row.get("title") or f"wiki_{row_idx}")
            sample_id = self.make_id(item_id)
            svg = _extract_svg_from_row(row)
            if not svg:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest")
                continue
            prompt = _extract_prompt_from_row(row, f"Clean vector emblem or flag: {item_id}")
            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=self.origin_type,
                license_tier=LicenseTier.RESEARCH_NC.value,
                license_note="cc-by-nc-4.0 (research only!)",
                domain=self.domain,
                task_type="create",
                prompt=prompt,
                code_format="svg",
                canonical_code=svg,
                raw_metadata_json=json.dumps({"category": row.get("category")}, ensure_ascii=False),
                width=512,
                height=512,
                svg_primitive_count=_count_svg_primitives(svg),
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
