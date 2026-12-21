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

# High-craft visual categories for HyperUI (skip tiny <details> accordions!)
_HYPERUI_GOOD_CATS = (
    "banners", "heroes", "hero", "pricing", "feature", "bento", "stats", "stat",
    "cta", "header", "footer", "cards", "card", "grid", "dashboard", "testimonial",
    "announcement", "blog-card", "product-card", "faq", "newsletter",
)
_HYPERUI_SKIP_CATS = ("accordion", "breadcrumb", "checkbox", "radio", "select", "toggle", "pagination", "progress", "divider", "badge", "step", "tab", "input", "textarea", "dropdown", "alert")


def _normalize_hyperui_html(raw: str) -> tuple[str, bool]:
    """Extract <body> with its dark-mode classes, flatten dark:* variants, expand size-N -> w-N h-N."""
    is_dark = bool(re.search(r'<html[^>]*\bclass\s*=\s*["\'][^"\']*\bdark\b', raw, re.IGNORECASE))
    # Preserve <style> blocks from <head>
    styles = re.findall(r"<style[\s\S]*?</style>", raw, flags=re.IGNORECASE)
    # Extract <body> class and inner HTML
    m_body = re.search(r"<body([^>]*)>([\s\S]*?)</body>", raw, flags=re.IGNORECASE)
    if m_body:
        b_attrs, b_inner = m_body.group(1), m_body.group(2)
        m_cls = re.search(r'\bclass\s*=\s*(?:"([^"]*)"|\'([^\']*)\')', b_attrs, re.IGNORECASE)
        body_cls = (m_cls.group(1) or m_cls.group(2) or "") if m_cls else ""
        if "dark:" in body_cls and "dark" in body_cls:
            is_dark = True
        # Remove max-w-*/mx-auto from outer body wrapper so background fills edge-to-edge cleanly!
        outer_bg = " ".join(t for t in body_cls.split() if not t.startswith(("max-w-", "mx-auto")))
        raw_frag = f'<div class="{outer_bg} w-full"><div class="mx-auto max-w-3xl w-full">{b_inner}</div></div>'
    else:
        raw_frag = raw

    frag = _clean_static_html(raw_frag)
    # Convert <details> -> <div data-open="1"> and <summary> -> <div> so Takumi displays content visibly
    frag = re.sub(r"<details\b", "<div", frag, flags=re.IGNORECASE)
    frag = re.sub(r"</details>", "</div>", frag, flags=re.IGNORECASE)
    frag = re.sub(r"<summary\b", "<div", frag, flags=re.IGNORECASE)
    frag = re.sub(r"</summary>", "</div>", frag, flags=re.IGNORECASE)
    # Expand Tailwind v4 `size-N` -> `w-N h-N` inside class attributes
    frag = re.sub(
        r'\bclass\s*=\s*"([^"]*)"',
        lambda m: f'class="{_rewrite_tw_classes(m.group(1), is_dark)}"',
        frag,
    )
    if is_dark and "bg-gray-900" not in frag[:180] and "bg-slate-900" not in frag[:180] and "bg-zinc-900" not in frag[:180]:
        frag = f'<div class="bg-gray-900 text-white w-full">{frag}</div>'
    out = ("\n".join(styles) + "\n" + frag).strip() if styles else frag
    return out, is_dark


def _rewrite_tw_classes(cls_str: str, is_dark: bool) -> str:
    tokens = cls_str.split()
    out: list[str] = []
    # Collect dark-mode overrides so we can replace matching light prefixes cleanly
    dark_overrides: list[str] = []
    if is_dark:
        for t in tokens:
            if t.startswith("dark:"):
                dark_overrides.append(t[5:])
    override_prefixes = {d.split("-")[0] + "-" for d in dark_overrides if "-" in d}
    for t in tokens:
        if t.startswith("dark:"):
            if is_dark:
                t = t[5:]
            else:
                continue
        elif is_dark and any(t.startswith(p) for p in override_prefixes) and t not in dark_overrides:
            # Skip light bg-white / text-gray-900 when overridden by dark:bg-gray-900 / dark:text-white
            if t.startswith(("bg-", "text-", "border-")):
                continue
        # Expand size-N -> w-N h-N
        m_sz = re.match(r"^size-([a-z0-9.\[\]]+)$", t)
        if m_sz:
            v = m_sz.group(1)
            out.append(f"w-{v}")
            out.append(f"h-{v}")
        else:
            out.append(t)
    return " ".join(out)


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
                    rel_low = rel.lower()
                    # Prioritize high-craft marketing/dashboard sections in HyperUI (skip tiny form controls & accordions)
                    if repo["name"] == "hyperui":
                        if any(sk in rel_low for sk in _HYPERUI_SKIP_CATS):
                            continue
                        if not any(gk in rel_low for gk in _HYPERUI_GOOD_CATS):
                            continue
                    raw = fp.read_text(encoding="utf-8", errors="ignore")
                    is_dark = False
                    if fp.suffix == ".js":
                        html = _extract_html_from_tailblocks_js(raw)
                        htmls = [html] if html else []
                    elif fp.suffix == ".md":
                        htmls = _extract_html_fences_from_md(raw)[:2]
                    elif repo["name"] == "hyperui":
                        h_norm, is_dark = _normalize_hyperui_html(raw)
                        htmls = [h_norm]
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
                                "color_scheme": "dark" if is_dark else "light",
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
            w, h = (1280, 800) if is_full else (960, 0)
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
                    {
                        "repo": ent["repo"],
                        "rel_path": ent["rel_path"],
                        "is_full_page": is_full,
                        "color_scheme": ent.get("color_scheme", "light"),
                    },
                    ensure_ascii=False,
                ),
                width=w,
                height=h,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
