#!/usr/bin/env python3
"""Validate licenses and collect design images from JSONL discovery manifests and/or local folders.

Supports:
  - Single or multiple JSONL manifests (comma-separated paths or a directory of `*.jsonl`)
  - Local folders of manually saved `.png`/`.jpg`/`.jpeg`/`.webp` screenshots (`--local-dir`)
  - Strict license segregation:
      * Permissive (CC0 / CC-BY / CC-BY-SA / MIT / Apache-2.0) -> `license_tier = "permissive"`
      * Research NC (`--include-nc`) -> `license_tier = "research_nc"`
      * Private Reference (`--include-private-ref`, e.g. Dribbble/Awwwards) -> `license_tier = "private_reference"`
      * Empty, UNKNOWN, and NoDerivs (`-ND`) licenses -> ALWAYS rejected

Produces:
  - `<outdir>/images/<id>.<ext>`         (validated >= min_dim, SHA-256 deduplicated)
  - `<outdir>/manifest_ready.jsonl`      (portable `image_rel_path` + resolved `image_path`)
  - `<outdir>/rejected_licenses.jsonl`   (every disallowed/invalid/dup row logged explicitly)
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import mimetypes
import re
import shutil
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any, Optional

from PIL import Image

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from athena_lite_data.src.progress import ProgressTracker, log
from athena_lite_data.src.schema import LicenseTier, ReasonCode

USER_AGENT = "AthenaLiteResearchCollector/0.1 (curated design collection; polite rate limit)"

PERMISSIVE_SPDX = {
    "CC0",
    "CC0-1.0",
    "PDM",
    "PUBLIC-DOMAIN",
    "CC-BY",
    "CC-BY-2.0",
    "CC-BY-3.0",
    "CC-BY-4.0",
    "CC-BY-SA",
    "CC-BY-SA-2.0",
    "CC-BY-SA-3.0",
    "CC-BY-SA-4.0",
    "MIT",
    "APACHE-2.0",
    "APACHE2",
}

RESEARCH_NC_SPDX = {
    "CC-BY-NC",
    "CC-BY-NC-2.0",
    "CC-BY-NC-3.0",
    "CC-BY-NC-4.0",
    "CC-BY-NC-SA",
    "CC-BY-NC-SA-2.0",
    "CC-BY-NC-SA-3.0",
    "CC-BY-NC-SA-4.0",
}

PRIVATE_REFERENCE_SPDX = {
    "PRIVATE-REFERENCE",
    "REFERENCE-ONLY",
    "ALL-RIGHTS-RESERVED",
    "PROPRIETARY",
}

IMAGE_EXTS = {".png", ".jpg", ".jpeg", ".webp"}


def normalize_spdx(raw: str) -> str:
    """Normalize common SPDX / human license strings to canonical uppercase hyphenated form."""
    if not raw:
        return ""
    s = str(raw).strip().upper()
    s = re.sub(r"[\s_]+", "-", s)
    s = re.sub(r"-+", "-", s).strip("-")
    aliases = {
        "CC01.0": "CC0-1.0",
        "CC-ZERO": "CC0-1.0",
        "NO-COPYRIGHT": "CC0-1.0",
        "PUBLICDOMAIN": "PDM",
        "APACHE": "APACHE-2.0",
        "APACHE-2": "APACHE-2.0",
        "CC-ATTRIBUTION": "CC-BY-4.0",
        "CC-BY-4": "CC-BY-4.0",
        "CC-BY-SA-4": "CC-BY-SA-4.0",
        "CC-BY-NC-4": "CC-BY-NC-4.0",
        "PRIVATE-REF": "PRIVATE-REFERENCE",
    }
    return aliases.get(s, s)


def classify_spdx_license(
    raw_spdx: str,
    include_nc: bool = False,
    include_private_ref: bool = False,
) -> tuple[bool, str, str]:
    """Strictly classify a license string against the Athena Lite SPDX allowlist.

    Returns: `(allowed, license_tier_or_empty, normalized_spdx)`.
    Always rejects empty, UNKNOWN, and any ND (NoDerivs) license.
    By default (`include_private_ref=False`), ALL_RIGHTS_RESERVED and PRIVATE_REFERENCE are rejected.
    """
    norm = normalize_spdx(raw_spdx)
    if not norm or "UNKNOWN" in norm:
        return False, "", norm or "MISSING"
    if "-ND" in norm or norm.endswith("ND") or "NODERIV" in norm:
        return False, "", norm
    if norm in PERMISSIVE_SPDX:
        return True, LicenseTier.PERMISSIVE.value, norm
    if norm in RESEARCH_NC_SPDX:
        if include_nc:
            return True, LicenseTier.RESEARCH_NC.value, norm
        return False, "", norm
    if norm in PRIVATE_REFERENCE_SPDX or "ALL-RIGHTS-RESERVED" in norm:
        if include_private_ref:
            return True, LicenseTier.PRIVATE_REFERENCE.value, norm
        return False, "", norm
    return False, "", norm


def _safe_filename(raw_id: str) -> str:
    cleaned = re.sub(r"[^a-zA-Z0-9._-]+", "_", str(raw_id or "")).strip("_")
    return cleaned or hashlib.sha1(str(raw_id).encode("utf-8")).hexdigest()[:16]


def _download_bytes(url: str, timeout: int = 15, max_retries: int = 3) -> tuple[bytes, str]:
    last_err: Optional[Exception] = None
    for attempt in range(1, max_retries + 1):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                ctype = (resp.headers.get("Content-Type") or "").split(";")[0].strip().lower()
                data = resp.read()
                if len(data) > 15 * 1024 * 1024:
                    raise ValueError(f"Image exceeds 15 MB safety limit ({len(data)} bytes)")
                return data, ctype
        except Exception as exc:
            last_err = exc
            if attempt < max_retries:
                time.sleep(1.5 * attempt)
    raise RuntimeError(f"Failed to download {url}: {last_err}")


def _guess_ext(url: str, ctype: str, pil_format: Optional[str]) -> str:
    if pil_format:
        fmt = pil_format.lower()
        if fmt == "jpeg":
            return ".jpg"
        if fmt in {"png", "webp", "gif"}:
            return f".{fmt}"
    if ctype:
        guessed = mimetypes.guess_extension(ctype) or ""
        if guessed in {".jpg", ".jpeg", ".png", ".webp", ".gif"}:
            return ".jpg" if guessed == ".jpeg" else guessed
    ext = Path(urllib.parse.urlparse(url).path).suffix.lower()
    if ext in {".jpg", ".jpeg", ".png", ".webp", ".gif"}:
        return ".jpg" if ext == ".jpeg" else ext
    return ".png"


def _append_jsonl(path: Path, row: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(row, ensure_ascii=False) + "\n")
        fh.flush()


def _resolve_input_jsonls(input_spec: Optional[Path | str | list[Path | str]]) -> list[Path]:
    if not input_spec:
        return []
    raw_items: list[str] = []
    if isinstance(input_spec, (list, tuple)):
        for it in input_spec:
            raw_items.extend(s.strip() for s in str(it).split(",") if s.strip())
    else:
        raw_items.extend(s.strip() for s in str(input_spec).split(",") if s.strip())

    paths: list[Path] = []
    for item in raw_items:
        p = Path(item)
        if not p.exists():
            raise FileNotFoundError(f"Input JSONL or directory not found: {p}")
        if p.is_dir():
            paths.extend(sorted(p.glob("*.jsonl")))
        else:
            paths.append(p)
    return paths


def _collect_local_dir_rows(
    local_dir: Path,
    default_license: str,
    default_domain: str,
    default_platform: str,
    default_category: str,
) -> list[dict[str, Any]]:
    if not local_dir.exists() or not local_dir.is_dir():
        raise FileNotFoundError(f"Local image directory not found: {local_dir}")
    rows: list[dict[str, Any]] = []
    for p in sorted(local_dir.rglob("*")):
        if not p.is_file() or p.suffix.lower() not in IMAGE_EXTS:
            continue
        rel = p.relative_to(local_dir).as_posix()
        digest = hashlib.sha1(rel.encode("utf-8")).hexdigest()[:10]
        item_id = _safe_filename(f"{default_platform}_{p.stem}_{digest}")
        rows.append(
            {
                "id": item_id,
                "source_platform": default_platform,
                "source_url": "",
                "image_url": "",
                "image_path": str(p.resolve()),
                "title": p.stem.replace("_", " ").replace("-", " ").strip(),
                "alt_text": "",
                "description": "",
                "tags": [],
                "author": "",
                "license_spdx": default_license,
                "category": default_category,
                "domain": default_domain,
            }
        )
    return rows


def fetch_manifest(
    input_jsonl: Optional[Path | str | list[Path | str]] = None,
    outdir: Path = Path("work/raster_pool"),
    include_nc: bool = False,
    include_private_ref: bool = False,
    delay: float = 1.0,
    max_items: int = 0,
    min_dim: int = 256,
    local_dir: Optional[Path | str] = None,
    default_license: str = "PRIVATE_REFERENCE",
    default_domain: str = "ui_web",
    default_platform: str = "local_folder",
    default_category: str = "curated_gallery",
    merge_existing: bool = False,
) -> dict[str, int]:
    """Validate licenses and download/copy images into `<outdir>/images/` and write `manifest_ready.jsonl`."""
    jsonl_paths = _resolve_input_jsonls(input_jsonl)
    if not jsonl_paths and not local_dir:
        raise ValueError("Provide at least one --input JSONL/directory or --local-dir folder.")

    outdir = Path(outdir)
    outdir.mkdir(parents=True, exist_ok=True)
    images_dir = outdir / "images"
    images_dir.mkdir(parents=True, exist_ok=True)
    ready_path = outdir / "manifest_ready.jsonl"
    rejected_path = outdir / "rejected_licenses.jsonl"

    seen_sha256: set[str] = set()
    existing_ids: set[str] = set()
    if merge_existing and ready_path.exists():
        for line in ready_path.read_text(encoding="utf-8", errors="ignore").splitlines():
            s = line.strip()
            if not s:
                continue
            try:
                rec = json.loads(s)
                if rec.get("image_sha256"):
                    seen_sha256.add(str(rec["image_sha256"]))
                if rec.get("id"):
                    existing_ids.add(str(rec["id"]))
            except Exception:
                pass
    else:
        ready_path.write_text("", encoding="utf-8")
        rejected_path.write_text("", encoding="utf-8")

    raw_rows: list[dict[str, Any]] = []
    for jp in jsonl_paths:
        for line_no, line in enumerate(jp.read_text(encoding="utf-8", errors="ignore").splitlines(), start=1):
            s = line.strip()
            if not s:
                continue
            try:
                raw_rows.append(json.loads(s))
            except Exception as exc:
                _append_jsonl(
                    rejected_path,
                    {
                        "file": str(jp),
                        "line": line_no,
                        "reason_code": ReasonCode.SCHEMA_SKIP.value,
                        "error": f"Invalid JSON: {exc}",
                    },
                )

    if local_dir:
        raw_rows.extend(
            _collect_local_dir_rows(
                Path(local_dir),
                default_license=default_license,
                default_domain=default_domain,
                default_platform=default_platform,
                default_category=default_category,
            )
        )

    if max_items > 0:
        raw_rows = raw_rows[:max_items]

    stats = {
        "total": len(raw_rows),
        "accepted": 0,
        "rejected_license": 0,
        "rejected_image": 0,
        "dedup_skipped": 0,
    }

    with ProgressTracker("[gallery_fetch]", total=len(raw_rows), unit="item", log_every=10) as pbar:
        for idx, row in enumerate(raw_rows):
            item_id = _safe_filename(row.get("id") or f"item_{idx:05d}")
            if item_id in existing_ids:
                stats["dedup_skipped"] += 1
                pbar.update(1, {"ok": stats["accepted"], "dup": stats["dedup_skipped"]})
                continue

            raw_license = str(row.get("license_spdx") or "")
            allowed, license_tier, norm_spdx = classify_spdx_license(
                raw_license,
                include_nc=include_nc,
                include_private_ref=include_private_ref,
            )
            if not allowed:
                stats["rejected_license"] += 1
                _append_jsonl(
                    rejected_path,
                    {
                        "id": item_id,
                        "source_url": row.get("source_url", ""),
                        "license_spdx": raw_license,
                        "normalized_spdx": norm_spdx,
                        "reason_code": ReasonCode.LICENSE_NOT_PERMISSIVE.value,
                    },
                )
                pbar.update(1, {"ok": stats["accepted"], "lic_rej": stats["rejected_license"]})
                continue

            local_src = str(row.get("image_path") or "").strip()
            img_url = str(row.get("image_url") or "").strip()
            img_bytes: Optional[bytes] = None
            ctype = ""
            cached_path: Optional[Path] = None

            existing = list(images_dir.glob(f"{item_id}.*"))
            if existing:
                cached_path = existing[0]
                img_bytes = cached_path.read_bytes()
            elif local_src and Path(local_src).exists():
                src_p = Path(local_src)
                img_bytes = src_p.read_bytes()
                ctype = mimetypes.guess_type(str(src_p))[0] or ""
            elif img_url.startswith(("http://", "https://")):
                try:
                    img_bytes, ctype = _download_bytes(img_url)
                    if delay > 0 and idx < len(raw_rows) - 1:
                        time.sleep(delay)
                except Exception as exc:
                    stats["rejected_image"] += 1
                    _append_jsonl(
                        rejected_path,
                        {
                            "id": item_id,
                            "source_url": row.get("source_url", ""),
                            "image_url": img_url,
                            "reason_code": ReasonCode.H3_BASE64_EXT.value,
                            "error": str(exc),
                        },
                    )
                    pbar.update(1, {"ok": stats["accepted"], "img_rej": stats["rejected_image"]})
                    continue
            else:
                stats["rejected_image"] += 1
                _append_jsonl(
                    rejected_path,
                    {
                        "id": item_id,
                        "source_url": row.get("source_url", ""),
                        "reason_code": ReasonCode.SCHEMA_SKIP.value,
                        "error": "Missing valid local image_path or http(s) image_url",
                    },
                )
                pbar.update(1, {"ok": stats["accepted"], "img_rej": stats["rejected_image"]})
                continue

            try:
                with Image.open(io.BytesIO(img_bytes)) as im:
                    pil_fmt = im.format
                    w, h = im.size
            except Exception as exc:
                stats["rejected_image"] += 1
                _append_jsonl(
                    rejected_path,
                    {
                        "id": item_id,
                        "source_url": row.get("source_url", ""),
                        "reason_code": ReasonCode.SCHEMA_SKIP.value,
                        "error": f"Unreadable image: {exc}",
                    },
                )
                pbar.update(1, {"ok": stats["accepted"], "img_rej": stats["rejected_image"]})
                continue

            if w < min_dim or h < min_dim:
                stats["rejected_image"] += 1
                _append_jsonl(
                    rejected_path,
                    {
                        "id": item_id,
                        "source_url": row.get("source_url", ""),
                        "reason_code": ReasonCode.SCHEMA_SKIP.value,
                        "error": f"Image too small: {w}x{h} < {min_dim}x{min_dim}",
                    },
                )
                pbar.update(1, {"ok": stats["accepted"], "img_rej": stats["rejected_image"]})
                continue

            sha = hashlib.sha256(img_bytes).hexdigest()
            if sha in seen_sha256:
                stats["dedup_skipped"] += 1
                _append_jsonl(
                    rejected_path,
                    {
                        "id": item_id,
                        "source_url": row.get("source_url", ""),
                        "reason_code": ReasonCode.DUP_MINHASH.value,
                        "error": f"Duplicate image_sha256={sha[:12]}",
                    },
                )
                pbar.update(1, {"ok": stats["accepted"], "dup": stats["dedup_skipped"]})
                continue
            seen_sha256.add(sha)

            if cached_path is not None:
                out_img = cached_path
            else:
                ext = _guess_ext(img_url or local_src, ctype, pil_fmt)
                out_img = images_dir / f"{item_id}{ext}"
                if local_src and Path(local_src).exists() and Path(local_src).resolve() != out_img.resolve():
                    shutil.copy2(local_src, out_img)
                else:
                    tmp_path = out_img.with_suffix(out_img.suffix + ".tmp")
                    tmp_path.write_bytes(img_bytes)
                    tmp_path.replace(out_img)

            raw_tags = row.get("tags") or []
            if isinstance(raw_tags, str):
                tags = [t.strip() for t in raw_tags.split(",") if t.strip()][:12]
            elif isinstance(raw_tags, list):
                tags = [str(t).strip() for t in raw_tags if str(t).strip()][:12]
            else:
                tags = []

            ready_row = {
                "id": item_id,
                "source_platform": str(row.get("source_platform") or default_platform),
                "source_url": str(row.get("source_url") or ""),
                "image_url": img_url,
                "image_path": str(out_img.resolve()),
                "image_rel_path": f"images/{out_img.name}",
                "width": int(w),
                "height": int(h),
                "image_sha256": sha,
                "license_spdx": norm_spdx,
                "license_tier": license_tier,
                "author": str(row.get("author") or ""),
                "title": str(row.get("title") or "").strip(),
                "alt_text": str(row.get("alt_text") or "").strip(),
                "description": str(row.get("description") or "").strip(),
                "tags": tags,
                "category": str(row.get("category") or default_category),
                "domain": str(row.get("domain") or default_domain),
            }
            _append_jsonl(ready_path, ready_row)
            existing_ids.add(item_id)
            stats["accepted"] += 1
            pbar.update(1, {"ok": stats["accepted"], "lic_rej": stats["rejected_license"]})

    log(
        f"[gallery_fetch] done: total={stats['total']} accepted={stats['accepted']} "
        f"rejected_license={stats['rejected_license']} rejected_image={stats['rejected_image']} "
        f"dedup_skipped={stats['dedup_skipped']} -> {ready_path}"
    )
    return stats


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Validate licenses & collect design images from JSONL exports and/or local folders"
    )
    ap.add_argument(
        "--input",
        default="",
        type=str,
        help="Comma-separated JSONL path(s) or a directory containing *.jsonl files",
    )
    ap.add_argument("--local-dir", default="", type=str, help="Local folder of saved PNG/JPG/WEBP images")
    ap.add_argument("--outdir", default="work/raster_pool", type=str, help="Output directory")
    ap.add_argument("--default-license", default="PRIVATE_REFERENCE", type=str, help="License tag for --local-dir items")
    ap.add_argument("--default-domain", default="ui_web", type=str, help="Domain tag for --local-dir items")
    ap.add_argument("--default-platform", default="local_folder", type=str, help="Platform tag for --local-dir items")
    ap.add_argument("--default-category", default="curated_gallery", type=str, help="Category tag for --local-dir items")
    ap.add_argument("--include-nc", action="store_true", help="Allow CC-BY-NC / CC-BY-NC-SA (tagged research_nc)")
    ap.add_argument(
        "--include-private-ref",
        action="store_true",
        help="Allow PRIVATE_REFERENCE / ALL_RIGHTS_RESERVED (e.g. Dribbble/Awwwards), segregated as license_tier=private_reference",
    )
    ap.add_argument("--merge", action="store_true", help="Merge into existing manifest_ready.jsonl instead of resetting it")
    ap.add_argument("--delay", default=1.0, type=float, help="Polite delay in seconds between downloads")
    ap.add_argument("--max-items", default=0, type=int, help="Optional cap on processed rows (0 = all)")
    ap.add_argument("--min-dim", default=256, type=int, help="Minimum image width & height in pixels")
    args = ap.parse_args()

    fetch_manifest(
        input_jsonl=args.input or None,
        outdir=Path(args.outdir),
        include_nc=args.include_nc,
        include_private_ref=args.include_private_ref,
        delay=args.delay,
        max_items=args.max_items,
        min_dim=args.min_dim,
        local_dir=args.local_dir or None,
        default_license=args.default_license,
        default_domain=args.default_domain,
        default_platform=args.default_platform,
        default_category=args.default_category,
        merge_existing=args.merge,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
