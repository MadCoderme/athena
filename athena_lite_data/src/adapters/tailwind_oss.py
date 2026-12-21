"""Adapter for real MIT/Apache-2.0 static HTML+Tailwind v4 OSS component & landing page libraries.

Fixes:
- Unique collision-free IDs including full relative path + short SHA-1 hash (`<repo>_<relpath>_<idx>_<hash8>`).
- Flexible multi-glob discovery for hyperui, tailblocks, tailwind-landing-page, flowbite, play-tailwind.
- Round-robin interleaving across repos so Gate A samples represent ALL discovered OSS libraries evenly.
"""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
from collections import defaultdict
from pathlib import Path
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, CanonicalRecord, OriginType
from .base import BaseSourceAdapter, SchemaProbeReport

DEFAULT_OSS_REPOS = [
    {
        "name": "hyperui",
        "url": "https://github.com/markmead/hyperui.git",
        "license": "MIT",
        "globs": ["public/examples/**/*.html", "public/components/**/*.html", "src/components/**/*.html"],
        "is_full_page": False,
    },
    {
        "name": "tailblocks",
        "url": "https://github.com/mertJF/tailblocks.git",
        "license": "MIT",
        "globs": ["src/blocks/**/*.js"],
        "is_full_page": False,
    },
    {
        "name": "flowbite",
        "url": "https://github.com/themesberg/flowbite.git",
        "license": "MIT",
        "globs": ["content/components/**/*.md", "content/blocks/**/*.md", "content/**/*.md"],
        "is_full_page": False,
    },
    {
        "name": "tailwind_landing",
        "url": "https://github.com/themesberg/tailwind-landing-page.git",
        "license": "MIT",
        "globs": ["*.html", "**/*.html"],
        "is_full_page": True,
    },
    {
        "name": "play_tailwind",
        "url": "https://github.com/TailGrids/play-tailwind.git",
        "license": "MIT",
        "globs": ["*.html", "src/**/*.html", "**/*.html"],
        "is_full_page": True,
    },
]


def _clean_static_html(raw: str) -> str:
    """Strip interactive <script> & Alpine/HTMX runtime attrs while keeping ALL visual markup, SVGs, and Tailwind."""
    s = re.sub(r"<script[\s\S]*?</script>", "", raw, flags=re.IGNORECASE)
    s = re.sub(r"<noscript[\s\S]*?</noscript>", "", s, flags=re.IGNORECASE)
    s = re.sub(r"<iframe[\s\S]*?</iframe>", "", s, flags=re.IGNORECASE)
    s = re.sub(r'\s+on[a-z]+\s*=\s*"[^"]*"', "", s, flags=re.IGNORECASE)
    s = re.sub(r"\s+on[a-z]+\s*=\s*'[^']*'", "", s, flags=re.IGNORECASE)
    s = re.sub(
        r'\s+(?:x-data|x-show|x-on:[a-z.-]+|@click|x-transition[a-z.-]*)\s*=\s*"[^"]*"',
        "",
        s,
        flags=re.IGNORECASE,
    )
    return s.strip()


def _extract_html_from_tailblocks_js(text: str) -> Optional[str]:
    m = re.search(r"return\s*\(\s*(<[\s\S]*)\)\s*;?\s*\}", text)
    if not m:
        return None
    jsx = m.group(1)
    jsx = re.sub(r"\bclassName\s*=", "class=", jsx)
    jsx = re.sub(r"\bstrokeWidth\s*=", "stroke-width=", jsx)
    jsx = re.sub(r"\bstrokeLinecap\s*=", "stroke-linecap=", jsx)
    jsx = re.sub(r"\bstrokeLinejoin\s*=", "stroke-linejoin=", jsx)
    jsx = re.sub(r"\{\s*/\*[\s\S]*?\*/\s*\}", "", jsx)
    return _clean_static_html(jsx)


def _extract_html_fences_from_md(text: str) -> list[str]:
    """Extract standalone ```html blocks from Flowbite markdown docs (handling Hugo shortcodes)."""
    cleaned_md = re.sub(r"\{\{<[\s\S]*?>\}\}", "", text)
    out = []
    for block in re.findall(r"```html\s*\n([\s\S]*?)```", cleaned_md, flags=re.IGNORECASE):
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


def _make_unique_item_id(repo_name: str, rel_path: str, idx: int, html: str) -> str:
    slug = re.sub(r"[^a-zA-Z0-9]+", "_", rel_path).strip("_").lower()
    h8 = hashlib.sha1(f"{repo_name}::{rel_path}::{idx}::{html[:200]}".encode("utf-8")).hexdigest()[:8]
    return f"{repo_name}_{slug}_{idx}_{h8}"


def _clone_repo_if_needed(repo: dict[str, Any], repos_root: Path) -> Optional[Path]:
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


def _round_robin_entries(by_repo: dict[str, list[dict[str, Any]]]) -> list[dict[str, Any]]:
    """Interleave entries evenly across all discovered repos so smoke samples cover every source."""
    names = sorted(by_repo.keys())
    out: list[dict[str, Any]] = []
    idx = 0
    while names:
        progressed = False
        for name in names:
            if idx < len(by_repo[name]):
                out.append(by_repo[name][idx])
                progressed = True
        if not progressed:
            break
        idx += 1
    return out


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
        by_repo: dict[str, list[dict[str, Any]]] = defaultdict(list)

        # 1. Explicit local directories
        for d in self.local_dirs:
            if not d.exists():
                continue
            for fp in sorted(d.rglob("*.html")):
                rel = str(fp.relative_to(d))
                raw = fp.read_text(encoding="utf-8", errors="ignore")
                html = _clean_static_html(raw)
                if len(html) < 120:
                    continue
                item_id = _make_unique_item_id(d.name, rel, 0, html)
                by_repo[d.name].append(
                    {
                        "repo": d.name,
                        "rel_path": rel,
                        "item_id": item_id,
                        "license": "MIT/Apache-2.0",
                        "html": html,
                        "is_full_page": _detect_is_full_page(raw, False),
                        "prompt": f"Create a clean responsive Tailwind CSS {rel.replace('/', ' · ').replace('-', ' ')} UI.",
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
                globs = repo.get("globs") or [repo.get("glob", "**/*.html")]
                seen_files: set[Path] = set()
                matched_files: list[Path] = []
                for g in globs:
                    for fp in sorted(rdir.glob(g)):
                        if fp in seen_files or not fp.is_file():
                            continue
                        if any(skip in fp.parts for skip in ("node_modules", ".git", "dist", "build")):
                            continue
                        seen_files.add(fp)
                        matched_files.append(fp)

                for fp in matched_files:
                    rel = str(fp.relative_to(rdir))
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
                        item_id = _make_unique_item_id(repo["name"], rel, idx, h)
                        label_rel = rel.replace(".html", "").replace(".js", "").replace(".md", "").replace("/", " · ")
                        by_repo[repo["name"]].append(
                            {
                                "repo": repo["name"],
                                "rel_path": rel,
                                "item_id": item_id,
                                "license": repo.get("license", "MIT"),
                                "html": h,
                                "is_full_page": is_full,
                                "prompt": f"Build a modern Tailwind CSS {repo['name']}: {label_rel} ({'full page' if is_full else 'component'}).",
                            }
                        )

        return _round_robin_entries(by_repo)

    def probe_schema(self, max_rows: int = 3) -> SchemaProbeReport:
        entries = self._gather_entries()
        repo_counts: dict[str, int] = defaultdict(int)
        for e in entries:
            repo_counts[e["repo"]] += 1
        status = "ok" if (entries or self.auto_clone) else "error"
        rep = SchemaProbeReport(
            source_name=self.source_name,
            hf_id="oss:hyperui+tailblocks+flowbite+tailwind-landing+play-tailwind",
            status=status,
            splits=sorted(repo_counts.keys()) or ["local_git"],
            columns=["repo", "rel_path", "item_id", "html", "is_full_page", "license", "prompt"],
            license_note=f"MIT/Apache-2.0 static HTML+Tailwind v4 | per_repo={dict(repo_counts)}",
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
            w, h = (1280, 800) if is_full else (1024, 0)
            rec = CanonicalRecord(
                sample_id=self.make_id(ent["item_id"]),
                source_name=self.source_name,
                source_dataset_id=f"oss:{ent['repo']}",
                source_item_id=ent["item_id"],
                source_split=ent["repo"],
                origin_type=OriginType.HUMAN_AUTHORED.value,
                license_tier="permissive",
                license_note=ent["license"],
                domain="ui_web",
                task_type="create",
                prompt=ent["prompt"],
                code_format="html_tailwind",
                canonical_code=ent["html"],
                raw_metadata_json=json.dumps(
                    {"repo": ent["repo"], "rel_path": ent["rel_path"], "is_full_page": is_full},
                    ensure_ascii=False,
                ),
                width=w,
                height=h,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
