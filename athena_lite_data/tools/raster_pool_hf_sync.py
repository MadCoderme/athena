#!/usr/bin/env python3
"""Temporary private Hugging Face Dataset staging sync for Local PC -> Kaggle GPU raster pools.

Subcommands:
  push   Pack `<pool-dir>/images/` into chunked `.tar.zst` bundles, upload portable manifest +
         bundles to a PRIVATE HF dataset repo, and commit `raster_pool_state.json` LAST.
  pull   Download `raster_pool_state.json` + `manifest_portable.jsonl` + bundles on Kaggle,
         verify every bundle SHA-256, safely extract into `<outdir>/images/`, and write
         `<outdir>/manifest_ready.jsonl` with resolved local paths.
  purge  Delete only `<remote-prefix>/` staging files from HF after Kaggle completes (`--yes` required).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tarfile
import tempfile
import time
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable, Optional

import zstandard as zstd

REPO_ROOT = Path(__file__).resolve().parents[2]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from athena_lite_data.src.hf_ckpt import (
    HfApi,
    IntegrityError,
    atomic_write_json,
    atomic_write_tar_zst,
    hf_hub_download,
    sha256_file,
)
from athena_lite_data.src.progress import ProgressTracker, log

DEFAULT_REMOTE_PREFIX = "staging/raster_pool"
DEFAULT_BUNDLE_SIZE = 500


def _utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def _upload_with_retry(
    api: Any,
    local_path: Path,
    path_in_repo: str,
    repo_id: str,
    commit_message: str,
    max_retries: int = 5,
) -> None:
    expected_size = local_path.stat().st_size
    last_err: Optional[Exception] = None
    for attempt in range(1, max_retries + 1):
        try:
            api.upload_file(
                path_or_fileobj=str(local_path),
                path_in_repo=path_in_repo,
                repo_id=repo_id,
                repo_type="dataset",
                commit_message=commit_message,
            )
            infos = api.get_paths_info(repo_id=repo_id, paths=[path_in_repo], repo_type="dataset")
            if not infos or int(infos[0].size) != expected_size:
                actual = infos[0].size if infos else "missing"
                raise IntegrityError(
                    f"Remote size mismatch for {path_in_repo}: expected={expected_size}, actual={actual}"
                )
            return
        except IntegrityError:
            raise
        except Exception as exc:
            last_err = exc
            if attempt < max_retries:
                wait = min(30.0, 2.0 ** attempt)
                log(f"[hf_sync ↻] retry {attempt}/{max_retries} for {path_in_repo} in {wait:.0f}s: {exc}")
                time.sleep(wait)
    raise RuntimeError(f"Failed uploading {path_in_repo} after {max_retries} attempts: {last_err}")


def _download_remote_file(
    repo_id: str,
    filename: str,
    local_dir: Path,
    api: Any = None,
    token: Optional[str] = None,
    download_fn: Optional[Callable[..., str]] = None,
) -> Path:
    local_dir.mkdir(parents=True, exist_ok=True)
    if download_fn is not None:
        return Path(download_fn(repo_id=repo_id, filename=filename, local_dir=str(local_dir)))
    if api is not None and hasattr(api, "download_file"):
        return Path(api.download_file(repo_id=repo_id, filename=filename, local_dir=str(local_dir)))
    if hf_hub_download is None:
        raise ImportError("huggingface_hub is required for downloading from Hugging Face.")
    path = hf_hub_download(
        repo_id=repo_id,
        filename=filename,
        repo_type="dataset",
        local_dir=str(local_dir),
        token=token or None,
    )
    return Path(path)


def _safe_extract_tar_zst(archive_path: Path, dest_dir: Path) -> int:
    """Safely extract a `.tar.zst` archive into `dest_dir`, rejecting absolute paths and `..` traversal."""
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest_root = dest_dir.resolve()
    extracted = 0
    dctx = zstd.ZstdDecompressor()
    with archive_path.open("rb") as raw_fh:
        with dctx.stream_reader(raw_fh) as zr:
            with tarfile.open(fileobj=zr, mode="r|") as tar:
                for member in tar:
                    if not member.isfile():
                        continue
                    name = member.name.replace("\\", "/")
                    parts = Path(name).parts
                    if name.startswith("/") or ".." in parts or not parts:
                        raise IntegrityError(f"Unsafe tar member path rejected: {member.name}")
                    # Strip optional leading "images/" so files land directly inside dest_dir
                    rel_parts = parts[1:] if (len(parts) > 1 and parts[0] == "images") else parts
                    target = (dest_root / Path(*rel_parts)).resolve()
                    if dest_root not in target.parents and target != dest_root:
                        raise IntegrityError(f"Tar extraction escaped destination: {member.name}")
                    target.parent.mkdir(parents=True, exist_ok=True)
                    src_f = tar.extractfile(member)
                    if src_f is None:
                        continue
                    tmp = target.with_name(f"{target.name}.tmp")
                    with tmp.open("wb") as out_f:
                        shutil.copyfileobj(src_f, out_f)
                    os.replace(tmp, target)
                    extracted += 1
    return extracted


def _ensure_private_repo_if_needed(api: Any, repo_id: str, has_private_ref: bool) -> None:
    api.create_repo(repo_id=repo_id, repo_type="dataset", private=True, exist_ok=True)
    repo_info_fn = getattr(api, "repo_info", None)
    if repo_info_fn is not None:
        info = repo_info_fn(repo_id=repo_id, repo_type="dataset")
        is_private = getattr(info, "private", True)
        if is_private is False and has_private_ref:
            raise PermissionError(
                f"REFUSED: HF repo '{repo_id}' is PUBLIC, but manifest contains `private_reference` designs! "
                "Create/switch to a PRIVATE HF Dataset repo before pushing."
            )


def _load_ready_manifest(pool_dir: Path) -> list[dict[str, Any]]:
    manifest_path = pool_dir / "manifest_ready.jsonl"
    if not manifest_path.exists():
        raise FileNotFoundError(f"manifest_ready.jsonl not found in {pool_dir}")
    rows: list[dict[str, Any]] = []
    for line in manifest_path.read_text(encoding="utf-8", errors="ignore").splitlines():
        s = line.strip()
        if not s:
            continue
        rows.append(json.loads(s))
    return rows


def push_raster_pool(
    pool_dir: Path | str,
    repo_id: str,
    remote_prefix: str = DEFAULT_REMOTE_PREFIX,
    bundle_size: int = DEFAULT_BUNDLE_SIZE,
    token: Optional[str] = None,
    api: Any = None,
) -> dict[str, Any]:
    """Pack and atomically upload a local raster pool to a PRIVATE Hugging Face Dataset repo."""
    pool_path = Path(pool_dir)
    prefix = remote_prefix.strip("/")
    rows = _load_ready_manifest(pool_path)
    if not rows:
        raise ValueError(f"manifest_ready.jsonl in {pool_path} is empty — nothing to push.")
    if not repo_id:
        raise ValueError("Missing HF repo ID (pass --repo-id or set HF_DATASET_REPO env var).")

    if api is None:
        if HfApi is None:
            raise ImportError("huggingface_hub is required for push.")
        api = HfApi(token=token or None)

    license_counts = Counter(str(r.get("license_tier") or "unknown") for r in rows)
    has_private_ref = license_counts.get("private_reference", 0) > 0
    _ensure_private_repo_if_needed(api, repo_id, has_private_ref=has_private_ref)

    # Resolve local image files & build portable manifest rows
    image_entries: list[tuple[str, Path]] = []
    portable_rows: list[dict[str, Any]] = []
    seen_rel: set[str] = set()

    for r in rows:
        img_p = Path(str(r.get("image_path") or ""))
        rel_str = str(r.get("image_rel_path") or "").strip()
        if not img_p.exists() and rel_str:
            img_p = pool_path / rel_str
        if not img_p.exists():
            raise FileNotFoundError(f"Referenced image not found: {img_p} (id={r.get('id')})")
        arc_rel = f"images/{img_p.name}"
        if arc_rel not in seen_rel:
            image_entries.append((arc_rel, img_p))
            seen_rel.add(arc_rel)
        portable = dict(r)
        portable["image_path"] = arc_rel
        portable["image_rel_path"] = arc_rel
        portable_rows.append(portable)

    bundle_size = max(1, int(bundle_size))
    bundles_meta: list[dict[str, Any]] = []

    with tempfile.TemporaryDirectory(prefix="athena_pool_push_") as tmp_str:
        tmp_dir = Path(tmp_str)
        chunks = [image_entries[i : i + bundle_size] for i in range(0, len(image_entries), bundle_size)]
        with ProgressTracker("[hf_sync:push]", total=len(chunks), unit="bundle", log_every=1) as pbar:
            for b_idx, chunk in enumerate(chunks):
                b_name = f"bundle_{b_idx:04d}.tar.zst"
                b_local = tmp_dir / b_name
                b_sha = atomic_write_tar_zst(b_local, chunk)
                b_remote = f"{prefix}/bundles/{b_name}"
                _upload_with_retry(
                    api=api,
                    local_path=b_local,
                    path_in_repo=b_remote,
                    repo_id=repo_id,
                    commit_message=f"stage raster pool bundle {b_name} ({len(chunk)} images)",
                )
                bundles_meta.append(
                    {
                        "filename": b_name,
                        "remote_path": b_remote,
                        "sha256": b_sha,
                        "size_bytes": b_local.stat().st_size,
                        "file_count": len(chunk),
                    }
                )
                pbar.update(1, {"files": len(chunk), "mb": round(b_local.stat().st_size / 1e6, 2)})

        portable_local = tmp_dir / "manifest_portable.jsonl"
        portable_local.write_text(
            "\n".join(json.dumps(r, ensure_ascii=False) for r in portable_rows) + "\n",
            encoding="utf-8",
        )
        manifest_sha = sha256_file(portable_local)
        manifest_remote = f"{prefix}/manifest_portable.jsonl"
        _upload_with_retry(
            api=api,
            local_path=portable_local,
            path_in_repo=manifest_remote,
            repo_id=repo_id,
            commit_message=f"stage portable manifest ({len(portable_rows)} rows)",
        )

        # Atomic commit marker uploaded LAST
        state = {
            "schema_version": 1,
            "repo_id": repo_id,
            "remote_prefix": prefix,
            "created_at": _utc_now_iso(),
            "row_count": len(portable_rows),
            "image_count": len(image_entries),
            "license_tier_counts": dict(license_counts),
            "manifest_remote_path": manifest_remote,
            "manifest_sha256": manifest_sha,
            "bundles": bundles_meta,
        }
        state_local = tmp_dir / "raster_pool_state.json"
        atomic_write_json(state_local, state)
        state_remote = f"{prefix}/raster_pool_state.json"
        _upload_with_retry(
            api=api,
            local_path=state_local,
            path_in_repo=state_remote,
            repo_id=repo_id,
            commit_message="commit raster_pool_state.json",
        )

    log(
        f"[hf_sync:push] committed {len(portable_rows)} rows / {len(image_entries)} images "
        f"({len(bundles_meta)} bundle(s)) -> hf://datasets/{repo_id}/{prefix} | tiers={dict(license_counts)}"
    )
    return state


def pull_raster_pool(
    outdir: Path | str,
    repo_id: str,
    remote_prefix: str = DEFAULT_REMOTE_PREFIX,
    token: Optional[str] = None,
    api: Any = None,
    download_fn: Optional[Callable[..., str]] = None,
) -> dict[str, Any]:
    """Download, SHA-256 verify, safely extract bundles, and write resolved `manifest_ready.jsonl`."""
    out_path = Path(outdir)
    images_dir = out_path / "images"
    images_dir.mkdir(parents=True, exist_ok=True)
    prefix = remote_prefix.strip("/")

    if not repo_id:
        raise ValueError("Missing HF repo ID (pass --repo-id or set HF_DATASET_REPO env var).")
    if api is None and download_fn is None and token is None:
        token = os.environ.get("HF_TOKEN") or None

    with tempfile.TemporaryDirectory(prefix="athena_pool_pull_") as tmp_str:
        tmp_dir = Path(tmp_str)
        state_fp = _download_remote_file(
            repo_id=repo_id,
            filename=f"{prefix}/raster_pool_state.json",
            local_dir=tmp_dir,
            api=api,
            token=token,
            download_fn=download_fn,
        )
        state = json.loads(state_fp.read_text(encoding="utf-8"))

        manifest_remote = str(state.get("manifest_remote_path") or f"{prefix}/manifest_portable.jsonl")
        manifest_fp = _download_remote_file(
            repo_id=repo_id,
            filename=manifest_remote,
            local_dir=tmp_dir,
            api=api,
            token=token,
            download_fn=download_fn,
        )
        expected_manifest_sha = str(state.get("manifest_sha256") or "")
        if expected_manifest_sha:
            actual_manifest_sha = sha256_file(manifest_fp)
            if actual_manifest_sha != expected_manifest_sha:
                raise IntegrityError(
                    f"Manifest SHA-256 mismatch: expected={expected_manifest_sha}, actual={actual_manifest_sha}"
                )

        bundles = state.get("bundles") or []
        extracted_total = 0
        with ProgressTracker("[hf_sync:pull]", total=len(bundles), unit="bundle", log_every=1) as pbar:
            for b in bundles:
                b_remote = str(b["remote_path"])
                expected_sha = str(b["sha256"])
                b_fp = _download_remote_file(
                    repo_id=repo_id,
                    filename=b_remote,
                    local_dir=tmp_dir,
                    api=api,
                    token=token,
                    download_fn=download_fn,
                )
                actual_sha = sha256_file(b_fp)
                if actual_sha != expected_sha:
                    raise IntegrityError(
                        f"Bundle SHA-256 mismatch for {b_remote}: expected={expected_sha}, actual={actual_sha}"
                    )
                n_ext = _safe_extract_tar_zst(b_fp, images_dir)
                extracted_total += n_ext
                pbar.update(1, {"extracted": n_ext})

        # Rewrite portable manifest -> resolved local manifest_ready.jsonl
        resolved_rows: list[dict[str, Any]] = []
        for line in manifest_fp.read_text(encoding="utf-8").splitlines():
            s = line.strip()
            if not s:
                continue
            rec = json.loads(s)
            rel_str = str(rec.get("image_rel_path") or rec.get("image_path") or "")
            img_name = Path(rel_str).name
            resolved_img = (images_dir / img_name).resolve()
            if not resolved_img.exists():
                raise FileNotFoundError(f"Extracted image missing on disk: {resolved_img} (id={rec.get('id')})")
            rec["image_path"] = str(resolved_img)
            rec["image_rel_path"] = f"images/{img_name}"
            resolved_rows.append(rec)

    ready_out = out_path / "manifest_ready.jsonl"
    ready_out.write_text(
        "\n".join(json.dumps(r, ensure_ascii=False) for r in resolved_rows) + "\n",
        encoding="utf-8",
    )
    atomic_write_json(out_path / "raster_pool_state.json", state)
    log(
        f"[hf_sync:pull] verified & extracted {extracted_total} images, "
        f"{len(resolved_rows)} manifest rows -> {ready_out}"
    )
    return {
        "outdir": str(out_path),
        "manifest_ready": str(ready_out),
        "row_count": len(resolved_rows),
        "extracted_images": extracted_total,
        "license_tier_counts": state.get("license_tier_counts", {}),
    }


def purge_raster_pool(
    repo_id: str,
    remote_prefix: str = DEFAULT_REMOTE_PREFIX,
    token: Optional[str] = None,
    api: Any = None,
    confirm: bool = False,
) -> int:
    """Delete ONLY files under `<remote_prefix>/` in the HF Dataset repo."""
    if not confirm:
        raise ValueError("Refusing to purge remote staging files without --yes confirmation flag.")
    if not repo_id:
        raise ValueError("Missing HF repo ID (pass --repo-id or set HF_DATASET_REPO env var).")
    prefix = remote_prefix.strip("/")
    if not prefix:
        raise ValueError("Refusing to purge empty remote prefix (would target entire repo).")

    if api is None:
        if HfApi is None:
            raise ImportError("huggingface_hub is required for purge.")
        api = HfApi(token=token or None)

    files = api.list_repo_files(repo_id=repo_id, repo_type="dataset")
    targets = [f for f in files if f == prefix or f.startswith(prefix + "/")]
    if not targets:
        log(f"[hf_sync:purge] no files found under {prefix}/ in {repo_id}.")
        return 0

    delete_folder = getattr(api, "delete_folder", None)
    if delete_folder is not None:
        delete_folder(
            path_in_repo=prefix,
            repo_id=repo_id,
            repo_type="dataset",
            commit_message=f"purge temporary staging prefix {prefix}/",
        )
        log(f"[hf_sync:purge] deleted folder {prefix}/ ({len(targets)} files) from {repo_id}.")
        return len(targets)

    deleted = 0
    for path_in_repo in targets:
        api.delete_file(
            path_in_repo=path_in_repo,
            repo_id=repo_id,
            repo_type="dataset",
            commit_message=f"purge staging file {path_in_repo}",
        )
        deleted += 1
    log(f"[hf_sync:purge] deleted {deleted} file(s) under {prefix}/ from {repo_id}.")
    return deleted


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Sync temporary private HF Dataset raster pools between Local PC and Kaggle GPU"
    )
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_push = sub.add_parser("push", help="Pack & upload local raster pool to a PRIVATE HF Dataset repo")
    p_push.add_argument("--pool-dir", default="work/raster_pool", type=str)
    p_push.add_argument("--repo-id", default="", type=str, help="Defaults to HF_DATASET_REPO env var")
    p_push.add_argument("--remote-prefix", default=DEFAULT_REMOTE_PREFIX, type=str)
    p_push.add_argument("--bundle-size", default=DEFAULT_BUNDLE_SIZE, type=int)
    p_push.add_argument("--token-env", default="HF_TOKEN", type=str)

    p_pull = sub.add_parser("pull", help="Download, verify SHA-256 & extract raster pool on Kaggle")
    p_pull.add_argument("--outdir", default="work/raster_pool", type=str)
    p_pull.add_argument("--repo-id", default="", type=str, help="Defaults to HF_DATASET_REPO env var")
    p_pull.add_argument("--remote-prefix", default=DEFAULT_REMOTE_PREFIX, type=str)
    p_pull.add_argument("--token-env", default="HF_TOKEN", type=str)

    p_purge = sub.add_parser("purge", help="Delete ONLY temporary <remote-prefix>/ files from HF")
    p_purge.add_argument("--repo-id", default="", type=str, help="Defaults to HF_DATASET_REPO env var")
    p_purge.add_argument("--remote-prefix", default=DEFAULT_REMOTE_PREFIX, type=str)
    p_purge.add_argument("--token-env", default="HF_TOKEN", type=str)
    p_purge.add_argument("--yes", action="store_true", help="Required confirmation flag")

    args = ap.parse_args()
    repo_id = args.repo_id or os.environ.get("HF_DATASET_REPO", "")
    token = os.environ.get(args.token_env, "") or None

    if args.cmd == "push":
        push_raster_pool(
            pool_dir=args.pool_dir,
            repo_id=repo_id,
            remote_prefix=args.remote_prefix,
            bundle_size=args.bundle_size,
            token=token,
        )
    elif args.cmd == "pull":
        pull_raster_pool(
            outdir=args.outdir,
            repo_id=repo_id,
            remote_prefix=args.remote_prefix,
            token=token,
        )
    elif args.cmd == "purge":
        purge_raster_pool(
            repo_id=repo_id,
            remote_prefix=args.remote_prefix,
            token=token,
            confirm=args.yes,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
