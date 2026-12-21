"""Adapter for xcodemind/webcode2m_purified (non-aesthetic technical filters only!)."""

from __future__ import annotations

import json
import re
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode
from .base import BaseSourceAdapter


def _strip_scripts_and_cdns(html: str) -> str:
    html = re.sub(r"<script[\s\S]*?</script>", "", html, flags=re.IGNORECASE)
    html = re.sub(r"<noscript[\s\S]*?</noscript>", "", html, flags=re.IGNORECASE)
    html = re.sub(r"<iframe[\s\S]*?</iframe>", "", html, flags=re.IGNORECASE)
    html = re.sub(r"<link[^>]*rel=[\"'](?:stylesheet|preload|preconnect|icon)[\"'][^>]*>", "", html, flags=re.IGNORECASE)
    html = re.sub(r"@import\s+[^;]+;", "", html, flags=re.IGNORECASE)
    return html.strip()


class WebCode2MAdapter(BaseSourceAdapter):
    """Streams real English webpages within CSS/HTML token caps. NEVER filters on `score`!"""

    source_name = "webcode2m"
    required_any_keys = [("text", "html"), ("tokens", "lang", "scale")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        chosen_split, ds = self._open_stream(self.split)
        want_lang = str(self.cfg.get("lang", "en")).lower()
        max_css = int(self.cfg.get("max_css_tokens", 1500))
        max_html = int(self.cfg.get("max_html_tokens", 2000))
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("hash") or f"webcode_{row_idx}")
            sample_id = self.make_id(item_id)

            lang = str(row.get("lang") or "en").lower()
            if lang and not lang.startswith(want_lang):
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.NON_ENGLISH, "ingest", {"lang": lang})
                continue

            tokens = row.get("tokens")
            css_tok, html_tok = 0, 0
            if isinstance(tokens, (list, tuple)) and len(tokens) >= 2:
                css_tok, html_tok = int(tokens[0] or 0), int(tokens[1] or 0)
                if css_tok > max_css or html_tok > max_html:
                    if audit:
                        audit.log(
                            sample_id,
                            self.source_name,
                            Bucket.QUARANTINED_HYGIENE,
                            ReasonCode.RAW_SIZE_CAP,
                            "ingest",
                            {"css_tokens": css_tok, "html_tokens": html_tok},
                        )
                    continue

            raw_html = str(row.get("text") or row.get("html") or "")
            cleaned = _strip_scripts_and_cdns(raw_html)
            if not cleaned:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest")
                continue

            scale = row.get("scale") or [1280, 720]
            w = max(320, min(1440, int(scale[0]) if isinstance(scale, (list, tuple)) and len(scale) >= 2 else 1280))
            h = max(240, min(1600, int(scale[1]) if isinstance(scale, (list, tuple)) and len(scale) >= 2 else 720))

            # Intentionally ignore row["score"] — zero aesthetic scalar filtering!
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
                prompt="Build a clean real-world responsive web layout matching this structure and design.",
                code_format="html_tailwind",
                canonical_code=cleaned,
                raw_metadata_json=json.dumps({"lang": lang, "css_tokens": css_tok, "html_tokens": html_tok, "scale": [w, h]}, ensure_ascii=False),
                width=w,
                height=h,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
