"""Atomic resumable Hugging Face Hub checkpointing for Master Study runs.

Remote layout inside `hf://datasets/<HF_DATASET_REPO>/master_studies/`:
  state/cursor.json       <- committed LAST (completed `(model_key, ref_id)` map)
  state/manifest.json     <- model hashes, font pack SHA-256, config hash, stats
  runs/<model_key>/shards/
  renders/<model_key>/    <- .tar.zst bundles of ref / v1 / v2 PNGs
  reviews/                <- standalone Contact Sheet & Bake-Off HTMLs
"""

from __future__ import annotations

import hashlib
import json
import os
import tarfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Optional

import zstandard as zstd

try:
    from huggingface_hub import HfApi, hf_hub_download
except ImportError:  # pragma: no cover
    HfApi = None  # type: ignore[assignment]
    hf_hub_download = None  # type: ignore[assignment]


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: str | Path) -> str:
    h = hashlib.sha256()
    with Path(path).open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def atomic_write_bytes(path: Path, data: bytes) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f"{path.name}.tmp")
    with tmp.open("wb") as fh:
        fh.write(data)
        fh.flush()
        os.fsync(fh.fileno())
    digest = sha256_bytes(data)
    os.replace(tmp, path)
    return digest


def atomic_write_json(path: Path, obj: Any) -> str:
    raw = json.dumps(obj, indent=2, sort_keys=True, ensure_ascii=False).encode("utf-8")
    return atomic_write_bytes(path, raw)


def atomic_write_tar_zst(path: Path, files: list[tuple[str, Path]], level: int = 3) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f"{path.name}.tmp")
    cctx = zstd.ZstdCompressor(level=level)
    with tmp.open("wb") as raw_fh:
        with cctx.stream_writer(raw_fh, closefd=False) as zw:
            with tarfile.open(fileobj=zw, mode="w|") as tar:
                for arcname, local_path in files:
                    if local_path.exists():
                        tar.add(str(local_path), arcname=arcname)
        raw_fh.flush()
        os.fsync(raw_fh.fileno())
    digest = sha256_file(tmp)
    os.replace(tmp, path)
    return digest


class MasterStudyCheckpointer:
    """Crash-safe HF Hub checkpoint manager for Kaggle 12h Master Study runs."""

    def __init__(
        self,
        workdir: Path,
        repo_id: str = "",
        remote_prefix: str = "master_studies",
        token: Optional[str] = None,
        no_upload: bool = False,
        hf_api: Any = None,
    ):
        self.workdir = Path(workdir)
        self.workdir.mkdir(parents=True, exist_ok=True)
        self.state_dir = self.workdir / "state"
        self.state_dir.mkdir(parents=True, exist_ok=True)
        self.remote_prefix = remote_prefix.strip("/")
        self.repo_id = repo_id or os.environ.get("HF_DATASET_REPO", "")
        self.token = token or os.environ.get("HF_TOKEN", "")
        self.no_upload = no_upload or not self.repo_id

        self.api = hf_api
        if self.api is None and not self.no_upload and self.repo_id:
            if HfApi is None:
                raise ImportError("huggingface_hub is required for remote HF checkpointing.")
            self.api = HfApi(token=self.token or None)

        self.cursor_path = self.state_dir / "cursor.json"
        self.manifest_path = self.state_dir / "manifest.json"
        self.cursor: dict[str, Any] = self._load_json(self.cursor_path, {"completed": {}, "shards": []})
        self.manifest: dict[str, Any] = self._load_json(self.manifest_path, {"runs": {}, "created_at": utc_now_iso()})

    @staticmethod
    def _load_json(path: Path, default: dict[str, Any]) -> dict[str, Any]:
        if path.exists():
            try:
                return json.loads(path.read_text(encoding="utf-8"))
            except Exception:
                return default
        return default

    def _upload_with_retry(self, local_path: Path, path_in_repo: str, commit_msg: str, max_retries: int = 5) -> None:
        if self.no_upload or self.api is None:
            return
        expected_size = local_path.stat().st_size
        last_err: Optional[Exception] = None
        for attempt in range(1, max_retries + 1):
            try:
                self.api.create_repo(repo_id=self.repo_id, repo_type="dataset", private=True, exist_ok=True)
                self.api.upload_file(
                    path_or_fileobj=str(local_path),
                    path_in_repo=path_in_repo,
                    repo_id=self.repo_id,
                    repo_type="dataset",
                    commit_message=commit_msg,
                )
                infos = self.api.get_paths_info(repo_id=self.repo_id, paths=[path_in_repo], repo_type="dataset")
                if infos and int(infos[0].size) != expected_size:
                    raise RuntimeError(f"Size mismatch on {path_in_repo}: {infos[0].size} != {expected_size}")
                return
            except Exception as exc:
                last_err = exc
                if attempt < max_retries:
                    time.sleep(min(30.0, 2.0 ** attempt))
        raise RuntimeError(f"HF upload failed for {path_in_repo}: {last_err}")

    def resume_from_remote(self) -> None:
        if self.no_upload or hf_hub_download is None:
            return
        for name, target in [("cursor.json", self.cursor_path), ("manifest.json", self.manifest_path)]:
            remote_file = f"{self.remote_prefix}/state/{name}"
            try:
                fp = hf_hub_download(
                    repo_id=self.repo_id,
                    filename=remote_file,
                    repo_type="dataset",
                    local_dir=str(self.workdir / "_hf_state_dl"),
                    token=self.token or None,
                )
                atomic_write_bytes(target, Path(fp).read_bytes())
            except Exception:
                pass
        self.cursor = self._load_json(self.cursor_path, self.cursor)
        self.manifest = self._load_json(self.manifest_path, self.manifest)

    def is_completed(self, model_key: str, ref_id: str) -> bool:
        return ref_id in set(self.cursor.get("completed", {}).get(model_key, []))

    def mark_completed(self, model_key: str, ref_id: str) -> None:
        comp = self.cursor.setdefault("completed", {})
        lst = comp.setdefault(model_key, [])
        if ref_id not in lst:
            lst.append(ref_id)

    def commit_shard(
        self,
        model_key: str,
        shard_idx: int,
        records: list[dict[str, Any]],
        render_files: list[tuple[str, Path]],
    ) -> dict[str, Any]:
        shard_rel = f"runs/{model_key}/shards/shard_{shard_idx:04d}.jsonl"
        shard_local = self.workdir / shard_rel
        raw_bytes = ("\n".join(json.dumps(r, ensure_ascii=False) for r in records) + "\n").encode("utf-8")
        shard_sha = atomic_write_bytes(shard_local, raw_bytes)

        bundle_rel = f"renders/{model_key}/bundle_{shard_idx:04d}.tar.zst"
        bundle_local = self.workdir / bundle_rel
        bundle_sha = atomic_write_tar_zst(bundle_local, render_files)

        self._upload_with_retry(shard_local, f"{self.remote_prefix}/{shard_rel}", f"shard {model_key} #{shard_idx}")
        self._upload_with_retry(bundle_local, f"{self.remote_prefix}/{bundle_rel}", f"renders {model_key} #{shard_idx}")

        for r in records:
            self.mark_completed(model_key, str(r["ref_id"]))
        entry = {
            "model_key": model_key,
            "shard_idx": shard_idx,
            "count": len(records),
            "shard_rel": shard_rel,
            "shard_sha256": shard_sha,
            "bundle_rel": bundle_rel,
            "bundle_sha256": bundle_sha,
            "committed_at": utc_now_iso(),
        }
        self.cursor.setdefault("shards", []).append(entry)
        self.manifest["updated_at"] = utc_now_iso()
        atomic_write_json(self.manifest_path, self.manifest)
        atomic_write_json(self.cursor_path, self.cursor)
        self._upload_with_retry(self.manifest_path, f"{self.remote_prefix}/state/manifest.json", "update manifest")
        # Upload cursor.json LAST as atomic commit marker
        self._upload_with_retry(self.cursor_path, f"{self.remote_prefix}/state/cursor.json", "commit cursor")
        return entry

    def upload_review_html(self, html_path: Path) -> None:
        rel = f"reviews/{html_path.name}"
        self._upload_with_retry(html_path, f"{self.remote_prefix}/{rel}", f"upload review {html_path.name}")
