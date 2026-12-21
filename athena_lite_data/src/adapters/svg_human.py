"""Adapters for human SVG sources: InternSVG/SAgoge, nyuuzyou/svgrepo, fereab/wikipedia-svg."""

from __future__ import annotations

import json
import re
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, LicenseTier, ReasonCode
from .base import BaseSourceAdapter, extract_first_html_or_svg


_SVG_PRIMITIVE_RE = re.compile(r"<(?:path|circle|rect|ellipse|polygon|polyline|line)\b", re.IGNORECASE)
_CHEM_HINT_RE = re.compile(r"\b(?:smiles|molecule|benzene|chemistry|compound|iupac|bond)\b", re.IGNORECASE)


def _count_svg_primitives(svg: str) -> int:
    return len(_SVG_PRIMITIVE_RE.findall(svg))


def _has_valid_viewbox_or_dims(svg: str) -> bool:
    if re.search(r'viewBox\s*=\s*["\']\s*[\d.\-]+\s+[\d.\-]+\s+([\d.]+)\s+([\d.]+)\s*["\']', svg, re.IGNORECASE):
        m = re.search(r'viewBox\s*=\s*["\']\s*[\d.\-]+\s+[\d.\-]+\s+([\d.]+)\s+([\d.]+)\s*["\']', svg, re.IGNORECASE)
        if m and float(m.group(1)) > 0 and float(m.group(2)) > 0:
            return True
    has_w = bool(re.search(r'\bwidth\s*=\s*["\'][\d.]+', svg, re.IGNORECASE))
    has_h = bool(re.search(r'\bheight\s*=\s*["\'][\d.]+', svg, re.IGNORECASE))
    return has_w and has_h


def _extract_svg_from_row(row: dict[str, Any]) -> str:
    for key in ("svg_content", "svg", "svg_code", "content", "code", "output", "answer", "response", "text"):
        val = row.get(key)
        if isinstance(val, str) and "<svg" in val.lower():
            parsed = extract_first_html_or_svg(val)
            if parsed and parsed[0] == "svg":
                return parsed[1]
            m = re.search(r"(<svg[\s\S]*?</svg>)", val, re.IGNORECASE)
            if m:
                return m.group(1)
    # Chat / conversations list format (common in SAgoge)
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
            return val.strip()[:400]
    for key in ("conversations", "messages"):
        msgs = row.get(key)
        if isinstance(msgs, list):
            for m in msgs:
                if isinstance(m, dict) and str(m.get("from") or m.get("role") or "").lower() in {"human", "user"}:
                    txt = str(m.get("value") or m.get("content") or "").strip()
                    if txt:
                        return txt[:400]
    return default


class SAgogeAdapter(BaseSourceAdapter):
    """Streaming adapter for InternSVG/SAgoge with strict chemistry < 5% cap & SArena exclusion."""

    source_name = "sagoge"
    required_any_keys = [("output", "svg", "svg_code", "conversations", "messages", "content", "code", "text")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        chosen_split, ds = self._open_stream(self.split)
        max_chem_ratio = float(self.cfg.get("max_chemistry_ratio", 0.05))
        cap_total = max_samples if max_samples is not None else self.target_count
        max_chem = max(1, int(round(cap_total * max_chem_ratio)))
        chem_count = 0
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or f"sagoge_{row_idx}")
            sample_id = self.make_id(item_id)
            sub_source = str(row.get("source") or row.get("category") or row.get("dataset") or "unknown")
            if "sarena" in sub_source.lower():
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.HELD_OUT_TEST_SPLIT, "ingest")
                continue

            svg = _extract_svg_from_row(row)
            prompt = _extract_prompt_from_row(row, f"Create a clean SVG illustration ({sub_source}).")
            is_chem = bool(_CHEM_HINT_RE.search(sub_source) or _CHEM_HINT_RE.search(prompt))
            if is_chem and chem_count >= max_chem:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.CHEMISTRY_CAP_EXCEEDED, "ingest")
                continue
            if not svg:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest", {"reason": "no_svg"})
                continue

            if is_chem:
                chem_count += 1
            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=self.origin_type,
                license_tier=self.license_tier,
                license_note=f"{self.license_note}; sub_source={sub_source}",
                domain=self.domain,
                task_type="create",
                prompt=prompt,
                code_format="svg",
                canonical_code=svg,
                raw_metadata_json=json.dumps({"sub_source": sub_source, "is_chemistry": is_chem}, ensure_ascii=False),
                width=512,
                height=512,
                svg_primitive_count=_count_svg_primitives(svg),
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break


class SVGRepoAdapter(BaseSourceAdapter):
    """Adapter for nyuuzyou/svgrepo rejecting >350 primitives and broken viewBox."""

    source_name = "svgrepo"
    required_any_keys = [("svg_content", "svg", "content", "svg_code", "text", "code")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        # Default to permissive license splits (apache / cc0 / bsd / cc_attribution)
        split_pref = self.split if self.split not in {"train", "default"} else "cc0"
        chosen_split, ds = self._open_stream(split_pref)
        max_prims = int(self.cfg.get("max_primitives", 350))
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or row.get("name") or row.get("slug") or f"svgrepo_{row_idx}")
            sample_id = self.make_id(item_id)
            svg = _extract_svg_from_row(row)
            prompt = _extract_prompt_from_row(row, f"Clean vector icon: {item_id}")
            if not svg:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest", {"reason": "no_svg"})
                continue

            prims = _count_svg_primitives(svg)
            valid_vb = _has_valid_viewbox_or_dims(svg)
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
                raw_metadata_json=json.dumps({"license": row.get("license"), "primitives": prims}, ensure_ascii=False),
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
