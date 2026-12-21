"""Optional 5-10% clean code replay adapter (swallow-code-v2; never counted as design taste)."""

from __future__ import annotations

import json
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, OriginType, CanonicalRecord
from .base import BaseSourceAdapter


class CodeReplayAdapter(BaseSourceAdapter):
    source_name = "code_replay"
    required_any_keys = [("content", "text", "code")]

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
            item_id = str(row.get("id") or f"{row.get('repo_name', 'repo')}_{row_idx}")
            sample_id = self.make_id(item_id)
            code = str(row.get("content") or row.get("text") or row.get("code") or "").strip()
            if not code or len(code) < 80:
                continue
            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=OriginType.SYNTHETIC_REPLAY.value,
                license_tier=self.license_tier,
                license_note=str(row.get("license") or self.license_note),
                domain="code_replay",
                task_type="replay",
                prompt="Clean code replay snippet (anti-forgetting only).",
                code_format="code_text",
                canonical_code=code[:12000],
                raw_metadata_json=json.dumps({"repo_name": row.get("repo_name"), "path": row.get("path")}, ensure_ascii=False),
                width=0,
                height=0,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
