"""Adapter for real MIT/Apache-2.0 static HTML+Tailwind v4 OSS component & landing page libraries."""

from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, OriginType, ReasonCode
from .base import BaseSourceAdapter, SchemaProbeReport

DEFAULT_OSS_REPOS = [
    {
        "name": "hyperui",
        "url": "https://github.com/markmead/hyperui.git",
        "license": "MIT",
        "glob": "public/components/**/*.html",
        "is_full_page": False,
    },
    {
        "name": "tailblocks",
        "url": "https://github.com/mertJF/tailblocks.git",
        "license": "MIT",
        "glob": "src/blocks/**/*.js",
        "is_full_page": False,
    },
    {
        "name": "tailwind_landing",
        "url": "https://github.com/themesberg/tailwind-landing-page.git",
        "license": "MIT",
        "glob": "**/*.html",
        "is_full_page": True,
    },
    {
        "name": "flowbite",
        "url": "https://github.com/themesberg/flowbite.git",
        "license": "MIT",
        "glob": "content/**/*.md",
        "is_full_page": False,
    },
    {
        "name": "play_tailwind",
        "url": "https://github.com/TailGrids/play-tailwind.git",
        "license": "MIT",
        "glob": "*.html",
        "is_full_page": True,
    },
]


def _clean_static_html(raw: str) -> str:
    """Strip interactive <script> and external stylesheet/CDN noise while preserving ALL visual markup, SVGs, and Tailwind."""
    s = re.sub(r"<script[\s\S]*?</script>", "", raw, flags=re.IGNORECASE)
    s = re.sub(r"<noscript[\s\S]*?</noscript>", "", s, flags=re.IGNORECASE)
    s = re.sub(r"<iframe[\s\S]*?</iframe>", "", s, flags=re.IGNORECASE)
    s = re.sub(r'\s+on[a-z]+\s*=\s*"[^"]*"', "", s, flags=re.IGNORECASE)
    s = re.sub(r"\s+on[a-z]+\s*=\s*'[^']*'", "", s, flags=re.IGNORECASE)
    # Remove Alpine/HTMX runtime attrs while keeping visual DOM intact
    s = re.sub(r'\s+(?:x-data|x-show|x-on:[a-z.-]+|@click|x-transition[a-z.-]*)\s*=\s*"[^"]*"', "", s, flags=re.IGNORECASE)
    return s.strip()


def _extract_html_from_tailblocks_js(text: str) -> Optional[str]:
    """Extract static JSX markup inside Tailblocks block components."""
    m = re.search(r"return\s*\(\s*(<[\s\S]*)\)\s*;?\s*\}", text)
    if not m:
        return None
    jsx = m.group(1)
    jsx = re.sub(r"\bclassName\s*=", "class=", jsx)
    jsx = re.sub(r"\bstrokeWidth\s*=", "stroke-width=", jsx)
    jsx = re.sub(r"\bstrokeLinecap\s*=", "stroke-linecap=", jsx)
    jsx = re.sub(r"\bstrokeLinejoin\s*=", "stroke-linejoin=", jsx)
    jsx = re.sub(r"\bviewBox\s*=", "viewBox=", jsx)
    jsx = re.sub(r"\{\s*/\*[\s\S]*?\*/\s*\}", "", jsx)
    return _clean_static_html(jsx)


def _extract_html_fences_from_md(text: str) -> list[str]:
    """Extract standalone ```html blocks from Flowbite markdown docs."""
    out = []
    for block in re.findall(r"```html\s*\n([\s\S]*?)```", text, flags=re.IGNORECASE):
        cleaned = _clean_static_html(block)
        if len(cleaned) >= 150 and ("class=" in cleaned or "tw=" in cleaned):
            out.append(cleaned)
    return out


def _detect_is_full_page(html: str, default_flag: bool) -> bool:
    low = html.lower()
    if "<!doctype html" in low or ("<html" in low and "<body" in low):
        return True
    if "<header" in low and "<footer" in low:
        return True
    return default_flag


def _clone_repo_if_needed(repo: dict[str, str], repos_root: Path) -> Optional[Path]:
    dest = repos_root / repo["name"]
    if dest.exists() and any(dest.iterdir()):
        return dest
    repos_root.mkdir(parents=True, exist_ok=True)
    try:
        subprocess.run(
            ["git", "clone", "--depth", "1", "--single-branch", repo["url"], str(dest)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=120,
            check=True,
        )
        return dest
    except Exception:
        return None


class TailwindOSSAdapter(BaseSourceAdapter):
    """P0 human-authored static HTML+Tailwind v4 OSS components & full landing pages."""

    source_name = "tailwind_oss"
    required_any_keys = []

    def __init__(
        self,
        cfg: dict[str, Any],
        seed: int = 42,
        token: Optional[str] = None,
        local_dirs: Optional[list[str | Path]] = None,
        repos_root: Optional[Path] = None,
        auto_clone: bool = False,
    ):
        super().__init__(cfg, seed=seed, token=token)
        self.origin_type = OriginType.HUMAN_AUTHORED.value
        self.license_tier = "permissive"
        self.repos_root = Path(repos_root) if repos_root else None
        self.auto_clone = auto_clone or bool(cfg.get("auto_clone", False))
        cfg_dirs = cfg.get("local_dirs") or []
        self.local_dirs = [Path(d) for d in (local_dirs or cfg_dirs)]

    def _gather_entries(self) -> list[dict[str, Any]]:
        entries: list[dict[str, Any]] = []
        # 1. Explicit local directories
        for d in self.local_dirs:
            if not d.exists():
                continue
            for fp in sorted(d.rglob("*.html")):
                raw = fp.read_text(encoding="utf-8", errors="ignore")
                html = _clean_static_html(raw)
                if len(html) >= 120:
                    entries.append(
                        {
                            "repo": d.name,
                            "item_id": f"{d.name}_{fp.stem}",
                            "license": "MIT/Apache-2.0",
                            "html": html,
                            "is_full_page": _detect_is_full_page(raw, False),
                            "prompt": f"Create a clean responsive Tailwind CSS {fp.stem.replace('-', ' ').replace('_', ' ')} UI.",
                        }
                    )

        # 2. Cloned OSS repos (auto-clone on Kaggle when enabled)
        if self.repos_root is not None:
            for repo in self.cfg.get("repos") or DEFAULT_OSS_REPOS:
                rdir = self.repos_root / repo["name"]
                if not rdir.exists() and self.auto_clone:
                    rdir = _clone_repo_if_needed(repo, self.repos_root) or rdir
                if not rdir.exists():
                    continue
                for fp in sorted(rdir.glob(repo.get("glob", "**/*.html"))):
                    if any(skip in str(fp) for skip in ("node_modules", "/.git/", "dark/")):
                        pass
                    raw = fp.read_text(encoding="utf-8", errors="ignore")
                    if fp.suffix == ".js":
                        html = _extract_html_from_tailblocks_js(raw)
                        htmls = [html] if html else []
                    elif fp.suffix == ".md":
                        htmls = _extract_html_fences_from_md(raw)[:2]
                    else:
                        htmls = [_clean_static_html(raw)]
                    for idx, h in enumerate(htmls):
                        if not h or len(h) < 120:
                            continue
                        is_full = _detect_is_full_page(h, bool(repo.get("is_full_page", False)))
                        cat = fp.parent.name.replace("-", " ").replace("_", " ")
                        stem = fp.stem.replace("-", " ").replace("_", " ")
                        entries.append(
                            {
                                "repo": repo["name"],
                                "item_id": f"{repo['name']}_{cat}_{fp.stem}_{idx}".replace(" ", "_"),
                                "license": repo.get("license", "MIT"),
                                "html": h,
                                "is_full_page": is_full,
                                "prompt": f"Build a modern Tailwind CSS {cat} — {stem} ({'full page' if is_full else 'component'}).",
                            }
                        )
        return entries

    def probe_schema(self, max_rows: int = 3) -> SchemaProbeReport:
        entries = self._gather_entries()
        status = "ok" if (entries or self.auto_clone) else "error"
        rep = SchemaProbeReport(
            source_name=self.source_name,
            hf_id="oss:hyperui+tailblocks+tailwind-landing+flowbite+play-tailwind",
            status=status,
            splits=["local_git"],
            columns=["repo", "item_id", "html", "is_full_page", "license", "prompt"],
            license_note="MIT/Apache-2.0 static HTML+Tailwind v4 components & pages",
            error="" if status == "ok" else "No local tailwind_oss repos found. Pass --clone-tailwind-oss on Kaggle or --tailwind-oss-dir <path>.",
        )
        self.probe_report = rep
        return rep

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        entries = self._gather_entries()
        emitted = 0
        for row_idx, ent in enumerate(entries):
            if row_idx < skip_rows:
                continue
            is_full = bool(ent["is_full_page"])
            w, h = (1280, 800) if is_full else (1024, 0)  # height=0 triggers tight auto-height framing!
            rec = CanonicalRecord(
                sample_id=self.make_id(ent["item_id"]),
                source_name=self.source_name,
                source_dataset_id=f"oss:{ent['repo']}",
                source_item_id=ent["item_id"],
                source_split="main",
                origin_type=OriginType.HUMAN_AUTHORED.value,
                license_tier="permissive",
                license_note=ent["license"],
                domain="ui_web",
                task_type="create",
                prompt=ent["prompt"],
                code_format="html_tailwind",
                canonical_code=ent["html"],
                raw_metadata_json=json.dumps({"repo": ent["repo"], "is_full_page": is_full}, ensure_ascii=False),
                width=w,
                height=h,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
