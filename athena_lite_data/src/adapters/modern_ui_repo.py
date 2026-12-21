"""Adapter for MIT/Apache-2.0 local directories of modern static HTML+Tailwind UIs & posters."""

from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, CanonicalRecord
from .base import BaseSourceAdapter

PKG_DEFAULT_SAMPLES = Path(__file__).resolve().parents[2] / "assets" / "modern_ui_samples"


def _infer_dims_and_meta(html: str, stem: str) -> tuple[int, int, str, str]:
    w, h = 1280, 720
    mw = re.search(r'data-width\s*=\s*["\'](\d+)["\']', html, re.IGNORECASE)
    mh = re.search(r'data-height\s*=\s*["\'](\d+)["\']', html, re.IGNORECASE)
    if mw:
        w = max(200, min(2000, int(mw.group(1))))
    if mh:
        h = max(200, min(2000, int(mh.group(1))))
    mp = re.search(r'<!--\s*prompt:\s*(.*?)\s*-->', html, re.IGNORECASE)
    prompt = mp.group(1).strip() if mp else f"Design a crisp modern HTML+Tailwind layout: {stem.replace('_', ' ')}"
    ms = re.search(r'<!--\s*style:\s*(.*?)\s*-->', html, re.IGNORECASE)
    style = ms.group(1).strip() if ms else ""
    return w, h, prompt, style


class ModernUIRepoAdapter(BaseSourceAdapter):
    """Ingests curated MIT/Apache-2.0 static HTML+Tailwind landing pages, hero sections, dashboards, pricing cards, bento grids, and posters."""

    source_name = "modern_ui_repo"
    required_any_keys = []

    def __init__(self, cfg: dict[str, Any], seed: int = 42, token: Optional[str] = None, local_dirs: Optional[list[str | Path]] = None):
        super().__init__(cfg, seed=seed, token=token)
        cfg_dirs = cfg.get("local_dirs") or []
        dirs = [Path(d) for d in (local_dirs or cfg_dirs)]
        if not dirs:
            dirs = [PKG_DEFAULT_SAMPLES]
        self.local_dirs = dirs

    def probe_schema(self, max_rows: int = 3):
        from .base import SchemaProbeReport
        found = 0
        for d in self.local_dirs:
            if d.exists():
                found += len(list(d.rglob("*.html")))
        rep = SchemaProbeReport(
            source_name=self.source_name,
            hf_id=f"local:{[str(d) for d in self.local_dirs]}",
            status="ok" if found > 0 else "error",
            splits=["local"],
            columns=["html_file", "prompt", "style", "data-width", "data-height"],
            license_note=self.license_note,
            error="" if found > 0 else "No .html files found in configured local_dirs",
        )
        self.probe_report = rep
        return rep

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        files: list[Path] = []
        for d in self.local_dirs:
            if d.exists():
                files.extend(sorted(d.rglob("*.html")))
        emitted = 0
        for row_idx, fp in enumerate(files):
            if row_idx < skip_rows:
                continue
            raw_html = fp.read_text(encoding="utf-8", errors="ignore").strip()
            if not raw_html:
                continue
            item_id = fp.stem
            w, h, prompt, style = _infer_dims_and_meta(raw_html, fp.stem)
            # Strip HTML comment metadata headers from canonical payload
            code = re.sub(r"<!--\s*(?:prompt|style|license):[\s\S]*?-->", "", raw_html, flags=re.IGNORECASE).strip()
            rec = CanonicalRecord(
                sample_id=self.make_id(item_id),
                source_name=self.source_name,
                source_dataset_id=str(fp.parent),
                source_item_id=item_id,
                source_split="local",
                origin_type=self.origin_type,
                license_tier=self.license_tier,
                license_note=self.license_note,
                domain=self.domain,
                task_type="create",
                prompt=prompt,
                code_format="html_tailwind",
                canonical_code=code,
                raw_metadata_json=json.dumps({"file": fp.name, "style_hint": style}, ensure_ascii=False),
                width=w,
                height=h,
                style_tags=[style] if style else [],
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
