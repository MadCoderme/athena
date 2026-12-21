"""Adapter for ServiceNow/VectorGym -> canonical SVG + real human edit pairs."""

from __future__ import annotations

import json
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode
from .base import BaseSourceAdapter


class VectorGymAdapter(BaseSourceAdapter):
    source_name = "vectorgym"
    required_any_keys = [("original_svg", "editing_target_svg"), ("svg_id",)]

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

            row_split = str(row.get("split") or chosen_split).lower()
            svg_id = str(row.get("svg_id") or f"vg_{row_idx}")
            edit_idx = row.get("editing_annotation_index")
            item_id = f"{svg_id}_e{edit_idx}" if edit_idx is not None else svg_id
            sample_id = self.make_id(item_id)

            # Strictly keep test split out of training!
            if row_split == "test":
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=row_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=self.license_note,
                    domain=self.domain,
                    bucket=Bucket.QUARANTINED_HYGIENE.value,
                    reason_code=ReasonCode.HELD_OUT_TEST_SPLIT.value,
                    notes="VectorGym test split strictly held out",
                )
                if audit:
                    audit.log(sample_id, self.source_name, rec.bucket, rec.reason_code, "ingest")
                continue

            orig_svg = (row.get("original_svg") or "").strip()
            target_svg = (row.get("editing_target_svg") or "").strip()
            edit_prompt = (row.get("editing_prompt") or "").strip()
            caption = (row.get("text_caption") or "").strip()
            category = str(row.get("sketch_category") or "vector")
            is_chart = bool(row.get("is_chart") or False)

            meta = {
                "svg_id": svg_id,
                "sketch_category": category,
                "is_chart": is_chart,
                "editing_annotation_index": edit_idx,
            }

            if orig_svg and target_svg and edit_prompt:
                # Real human-authored SVG edit pair!
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=row_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=self.license_note,
                    domain="math_diagram" if is_chart else self.domain,
                    task_type="edit",
                    prompt=edit_prompt,
                    code_format="svg",
                    canonical_code=target_svg,
                    input_code=orig_svg,
                    raw_metadata_json=json.dumps(meta, ensure_ascii=False),
                    width=512,
                    height=512,
                )
            elif target_svg or orig_svg:
                svg_code = orig_svg or target_svg
                prompt = caption or edit_prompt or f"Draw a clean vector illustration of {category}."
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=row_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=self.license_note,
                    domain="math_diagram" if is_chart else self.domain,
                    task_type="create",
                    prompt=prompt,
                    code_format="svg",
                    canonical_code=svg_code,
                    raw_metadata_json=json.dumps(meta, ensure_ascii=False),
                    width=512,
                    height=512,
                )
            else:
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=row_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=self.license_note,
                    domain=self.domain,
                    bucket=Bucket.QUARANTINED_COMPILE_ERROR.value,
                    reason_code=ReasonCode.SCHEMA_SKIP.value,
                    notes="Both original_svg and editing_target_svg are empty",
                )
                if audit:
                    audit.log(sample_id, self.source_name, rec.bucket, rec.reason_code, "ingest")

            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
