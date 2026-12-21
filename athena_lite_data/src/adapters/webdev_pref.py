"""Adapter for lmarena-ai/webdev-arena-preference-10k (human_preferred winners only)."""

from __future__ import annotations

import json
import re
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, OriginType, ReasonCode
from .base import BaseSourceAdapter, extract_first_html_or_svg


_DYNAMIC_JS_RE = re.compile(
    r"(?:requestAnimationFrame|canvas\.getContext|new\s+THREE\.|document\.addEventListener\(['\"]keydown|setInterval\(|WebSocket|matter-js|phaser)",
    re.IGNORECASE,
)


def _conversation_to_prompt_and_code(conv: Any) -> tuple[str, str]:
    prompt = ""
    response = ""
    if isinstance(conv, list):
        for turn in conv:
            if not isinstance(turn, dict):
                continue
            role = str(turn.get("role") or turn.get("from") or "").lower()
            content = str(turn.get("content") or turn.get("value") or "")
            if role in {"user", "human"} and not prompt:
                prompt = content.strip()
            elif role in {"assistant", "gpt", "model"}:
                response = content
    elif isinstance(conv, str):
        response = conv
    return prompt, response


class WebDevPreferenceAdapter(BaseSourceAdapter):
    source_name = "webdev_pref"
    required_any_keys = [("winner", "pref"), ("conversation_a", "output_a", "response_a")]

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
            item_id = str(row.get("question_id") or row.get("prompt_id") or row.get("conv_id") or f"webdev_{row_idx}")
            sample_id = self.make_id(item_id)

            winner = str(row.get("winner") or row.get("pref") or "").strip().lower()
            if winner not in {"model_a", "model_b", "a", "b"}:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.NO_CLEAR_WINNER, "ingest", {"winner": winner})
                continue

            is_a = winner in {"model_a", "a"}
            if "conversation_a" in row:
                prompt, winning_resp = _conversation_to_prompt_and_code(
                    row.get("conversation_a") if is_a else row.get("conversation_b")
                )
            else:
                prompt = str(row.get("prompt") or "").strip()
                winning_resp = str((row.get("output_a") or row.get("response_a")) if is_a else (row.get("output_b") or row.get("response_b")) or "")

            extracted = extract_first_html_or_svg(winning_resp)
            if not extracted:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest", {"reason": "no_html_or_svg"})
                continue

            code_fmt, code = extracted
            # Reject interactive JS-heavy games/apps that won't render statically in Takumi
            if _DYNAMIC_JS_RE.search(code):
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.DYNAMIC_JS_APP, "ingest")
                continue

            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=OriginType.HUMAN_PREFERRED.value,
                license_tier=self.license_tier,
                license_note=self.license_note,
                domain=self.domain,
                task_type="create",
                prompt=prompt[:500] or "Design a modern, clean web UI page.",
                code_format=code_fmt,
                canonical_code=code,
                raw_metadata_json=json.dumps({"winner": winner, "model_a": row.get("model_a"), "model_b": row.get("model_b")}, ensure_ascii=False),
                width=1280,
                height=720,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
