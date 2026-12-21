"""Optional comparison adapter for SamuelBang/AesCode-358K (strictly origin_type='curated_teacher')."""

from __future__ import annotations

import json
import re
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, OriginType, ReasonCode
from .base import BaseSourceAdapter, extract_first_html_or_svg


def _extract_aescode_payload(row: dict[str, Any]) -> tuple[str, str]:
    """Extract (prompt, html_code) from flexible AesCode column schemas."""
    prompt = ""
    code = ""
    for pk in ("prompt", "instruction", "query", "description", "text", "title"):
        v = row.get(pk)
        if isinstance(v, str) and v.strip() and "<html" not in v.lower() and "<div" not in v.lower():
            prompt = v.strip()[:450]
            break
    for ck in ("code", "html", "output", "response", "answer", "content"):
        v = row.get(ck)
        if isinstance(v, str) and v.strip():
            ext = extract_first_html_or_svg(v)
            if ext and ext[0] == "html_tailwind":
                code = ext[1]
                break
            if "<div" in v.lower() or "<html" in v.lower() or "<!doctype" in v.lower():
                code = v.strip()
                break
    if not code:
        for mk in ("messages", "conversations"):
            msgs = row.get(mk)
            if isinstance(msgs, list):
                for m in msgs:
                    if not isinstance(m, dict):
                        continue
                    role = str(m.get("role") or m.get("from") or "").lower()
                    txt = str(m.get("content") or m.get("value") or "")
                    if role in ("user", "human") and not prompt:
                        prompt = txt.strip()[:450]
                    elif role in ("assistant", "gpt", "model"):
                        ext = extract_first_html_or_svg(txt)
                        if ext and ext[0] == "html_tailwind":
                            code = ext[1]
    return prompt, code


def _approx_tokens(text: str) -> int:
    return max(1, int(round(len(text) / 3.6)))


class AesCodeAdapter(BaseSourceAdapter):
    """Optional side-by-side comparison adapter for SamuelBang/AesCode-358K (>=1200 and <3072 tokens)."""

    source_name = "aescode"
    required_any_keys = [("code", "html", "output", "response", "messages", "conversations", "content")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        chosen_split, ds = self._open_stream(self.split)
        min_tok = int(self.cfg.get("min_tokens", 1200))
        max_tok = int(self.cfg.get("max_tokens", 3072))
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("id") or f"aescode_{row_idx}")
            sample_id = self.make_id(item_id)
            prompt, code = _extract_aescode_payload(row)
            if not code:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest")
                continue

            # Strip scripts while keeping styles, SVGs, and Tailwind classes
            code = re.sub(r"<script[\s\S]*?</script>", "", code, flags=re.IGNORECASE).strip()
            tok_est = _approx_tokens(code)
            if tok_est < min_tok or tok_est >= max_tok:
                if audit:
                    audit.log(
                        sample_id,
                        self.source_name,
                        Bucket.QUARANTINED_HYGIENE,
                        ReasonCode.H8_TOKEN_BUDGET,
                        "ingest",
                        {"est_tokens": tok_est, "min_tokens": min_tok, "max_tokens": max_tok},
                    )
                continue

            is_full = "<!doctype html" in code.lower() or "<html" in code.lower() or ("<header" in code.lower() and "<footer" in code.lower())
            w, h = (1280, 800) if is_full else (1024, 0)
            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=OriginType.CURATED_TEACHER.value,
                license_tier=self.license_tier,
                license_note=self.license_note,
                domain=self.domain,
                task_type="create",
                prompt=prompt or "Build a polished modern web UI layout.",
                code_format="html_tailwind",
                canonical_code=code,
                raw_metadata_json=json.dumps({"est_tokens": tok_est, "is_full_page": is_full}, ensure_ascii=False),
                width=w,
                height=h,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
