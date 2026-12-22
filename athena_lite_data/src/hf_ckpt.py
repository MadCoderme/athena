"""Atomic resumable Hugging Face Hub checkpointing & hard human gate enforcement."""

from __future__ import annotations

import hashlib
import io
import json
import os
import shutil
import subprocess
import tarfile
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Optional

import pyarrow as pa
import pyarrow.parquet as pq
import zstandard as zstd

from .progress import log

try:
    from huggingface_hub import HfApi, hf_hub_download
except ImportError:  # pragma: no cover
    HfApi = None  # type: ignore[assignment]
    hf_hub_download = None  # type: ignore[assignment]


class GateNotApprovedError(RuntimeError):
    """Raised whenever a stage attempts to bypass a mandatory manual human gate."""


class FinalOverwriteError(RuntimeError):
    """Raised when attempting to overwrite final/ shards or approved gates without --force."""


class IntegrityError(RuntimeError):
    """Raised when a local or remote SHA-256 / size check fails."""


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def sha256_file(path: str | Path) -> str:
    h = hashlib.sha256()
    with Path(path).open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def compute_config_hash(config: dict[str, Any]) -> str:
    payload = json.dumps(config, sort_keys=True, ensure_ascii=False).encode("utf-8")
    return sha256_bytes(payload)[:16]


def get_git_commit(repo_root: str | Path) -> str:
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "--short", "HEAD"],
            cwd=str(repo_root),
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
        return out or "uncommitted"
    except Exception:
        return "no-git"


def atomic_write_bytes(path: str | Path, data: bytes) -> str:
    """Write bytes to <path>.tmp, flush + fsync, compute SHA-256, then atomically replace."""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp = target.with_name(f"{target.name}.tmp")
    with tmp.open("wb") as fh:
        fh.write(data)
        fh.flush()
        os.fsync(fh.fileno())
    digest = sha256_bytes(data)
    os.replace(tmp, target)
    return digest


def atomic_write_json(path: str | Path, obj: Any) -> str:
    raw = json.dumps(obj, indent=2, sort_keys=True, ensure_ascii=False).encode("utf-8")
    return atomic_write_bytes(path, raw)


def atomic_write_parquet(path: str | Path, table: pa.Table, compression: str = "zstd") -> str:
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp = target.with_name(f"{target.name}.tmp")
    pq.write_table(table, tmp, compression=compression)
    with tmp.open("rb") as fh:
        os.fsync(fh.fileno())
    digest = sha256_file(tmp)
    os.replace(tmp, target)
    return digest


def atomic_write_tar_zst(path: str | Path, files: list[tuple[str, Path]], level: int = 3) -> str:
    """Pack [(arcname, local_path), ...] atomically into a .tar.zst archive."""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    tmp = target.with_name(f"{target.name}.tmp")
    cctx = zstd.ZstdCompressor(level=level)
    with tmp.open("wb") as raw_fh:
        with cctx.stream_writer(raw_fh, closefd=False) as zw:
            with tarfile.open(fileobj=zw, mode="w|") as tar:
                for arcname, local_path in files:
                    tar.add(str(local_path), arcname=arcname)
        raw_fh.flush()
        os.fsync(raw_fh.fileno())
    digest = sha256_file(tmp)
    os.replace(tmp, target)
    return digest


@dataclass
class _MockPathInfo:
    path: str
    size: int


class LocalMockHfApi:
    """Filesystem-backed drop-in mock for HfApi used in deterministic resume unit tests."""

    def __init__(self, root: str | Path, fail_on_call: Optional[int] = None):
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)
        self.fail_on_call = fail_on_call
        self.call_count = 0

    def create_repo(self, repo_id: str, repo_type: str = "dataset", private: bool = True, exist_ok: bool = True) -> None:
        (self.root / repo_id.replace("/", "__")).mkdir(parents=True, exist_ok=True)

    def _repo_dir(self, repo_id: str) -> Path:
        return self.root / repo_id.replace("/", "__")

    def upload_file(
        self,
        path_or_fileobj: str | Path,
        path_in_repo: str,
        repo_id: str,
        repo_type: str = "dataset",
        commit_message: Optional[str] = None,
    ) -> str:
        self.call_count += 1
        if self.fail_on_call is not None and self.call_count == self.fail_on_call:
            raise ConnectionError(f"Simulated network drop on upload #{self.call_count}: {path_in_repo}")
        dest = self._repo_dir(repo_id) / path_in_repo
        dest.parent.mkdir(parents=True, exist_ok=True)
        src = Path(path_or_fileobj)
        data = src.read_bytes()
        atomic_write_bytes(dest, data)
        return str(dest)

    def get_paths_info(self, repo_id: str, paths: list[str], repo_type: str = "dataset") -> list[_MockPathInfo]:
        base = self._repo_dir(repo_id)
        out: list[_MockPathInfo] = []
        for p in paths:
            fp = base / p
            if fp.exists():
                out.append(_MockPathInfo(path=p, size=fp.stat().st_size))
        return out

    def download_file(self, repo_id: str, filename: str, local_dir: str | Path) -> str:
        src = self._repo_dir(repo_id) / filename
        if not src.exists():
            raise FileNotFoundError(f"Remote file not found: {filename}")
        dest = Path(local_dir) / filename
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dest)
        return str(dest)

    def list_repo_files(self, repo_id: str, repo_type: str = "dataset") -> list[str]:
        base = self._repo_dir(repo_id)
        if not base.exists():
            return []
        return sorted(str(p.relative_to(base)) for p in base.rglob("*") if p.is_file())


class HFCheckpointManager:
    """Atomic, resumable HF Hub checkpoint manager with SHA-256 manifest & human gate tracking."""

    GATE_ORDER = ["A", "B", "C", "D", "E"]

    def __init__(
        self,
        workdir: str | Path,
        config: dict[str, Any],
        fonts_manifest_path: Optional[str | Path] = None,
        no_upload: bool = False,
        hf_api: Any = None,
        force: bool = False,
        repo_id: Optional[str] = None,
    ):
        self.workdir = Path(workdir)
        self.workdir.mkdir(parents=True, exist_ok=True)
        self.state_dir = self.workdir / "state"
        self.state_dir.mkdir(parents=True, exist_ok=True)
        (self.state_dir / "human_decisions").mkdir(parents=True, exist_ok=True)

        self.config = config
        self.no_upload = no_upload
        self.force = force
        self.dataset_version = str(config.get("dataset_version", "v1.0"))
        self.checkpoint_shard_size = int(config.get("checkpoint_shard_size", 2500))
        self.checkpoint_interval_seconds = int(config.get("checkpoint_interval_seconds", 1200))

        repo_env = config.get("hf_dataset_repo_env", "HF_DATASET_REPO")
        tok_env = config.get("hf_token_env", "HF_TOKEN")
        self.repo_id = repo_id or os.environ.get(repo_env, "")
        self.token = os.environ.get(tok_env, "")

        self.api = hf_api
        if self.api is None and not self.no_upload and self.repo_id:
            if HfApi is None:
                raise ImportError("huggingface_hub is required for remote HF checkpointing.")
            self.api = HfApi(token=self.token or None)

        self.font_pack_sha256 = "unknown"
        if fonts_manifest_path and Path(fonts_manifest_path).exists():
            fm = json.loads(Path(fonts_manifest_path).read_text(encoding="utf-8"))
            self.font_pack_sha256 = fm.get("pinned_font_pack_sha256", "unknown")

        self.manifest_path = self.state_dir / "manifest.json"
        self.cursor_path = self.state_dir / "cursor.json"

        self.manifest = self._load_or_init_manifest()
        self.cursor = self._load_or_init_cursor()
        self._last_ckpt_time = time.monotonic()

    def _load_or_init_manifest(self) -> dict[str, Any]:
        if self.manifest_path.exists():
            return json.loads(self.manifest_path.read_text(encoding="utf-8"))
        return {
            "dataset_version": self.dataset_version,
            "config_hash": compute_config_hash(self.config),
            "git_commit": get_git_commit(Path(__file__).resolve().parents[2]),
            "pinned_font_pack_sha256": self.font_pack_sha256,
            "seed": int(self.config.get("seed", 42)),
            "created_at": utc_now_iso(),
            "updated_at": utc_now_iso(),
            "stages": {},
            "shards": {},  # remote_relpath -> {sha256, size, row_count, stage, committed_at}
            "gates": {
                g: {"status": "pending", "review_files": [], "approved_at": None, "decisions_file": None}
                for g in self.GATE_ORDER
            },
        }

    def _load_or_init_cursor(self) -> dict[str, Any]:
        if self.cursor_path.exists():
            return json.loads(self.cursor_path.read_text(encoding="utf-8"))
        return {
            "dataset_version": self.dataset_version,
            "updated_at": utc_now_iso(),
            "sources": {},  # source_name -> {shard_idx, row_idx, total_processed, last_shard}
            "stages": {},
        }

    def _ensure_repo(self) -> None:
        if self.no_upload or not self.repo_id or self.api is None:
            return
        self.api.create_repo(repo_id=self.repo_id, repo_type="dataset", private=True, exist_ok=True)

    def save_local_state(self) -> None:
        self.manifest["updated_at"] = utc_now_iso()
        self.manifest["pinned_font_pack_sha256"] = self.font_pack_sha256
        self.cursor["updated_at"] = utc_now_iso()
        atomic_write_json(self.manifest_path, self.manifest)
        atomic_write_json(self.cursor_path, self.cursor)

    def should_checkpoint(self, rows_since_ckpt: int, elapsed_override: Optional[float] = None) -> bool:
        elapsed = elapsed_override if elapsed_override is not None else (time.monotonic() - self._last_ckpt_time)
        return rows_since_ckpt >= self.checkpoint_shard_size or elapsed >= self.checkpoint_interval_seconds

    def upload_file_with_retry(self, local_path: str | Path, remote_path: str, max_retries: int = 5) -> Optional[int]:
        if self.no_upload or not self.repo_id or self.api is None:
            return None
        if remote_path.startswith("final/") and remote_path in self.manifest["shards"] and not self.force:
            raise FinalOverwriteError(
                f"Refusing to overwrite existing final shard '{remote_path}' without --force "
                f"or bumping dataset_version."
            )
        self._ensure_repo()
        local_fp = Path(local_path)
        expected_size = local_fp.stat().st_size
        size_mb = expected_size / (1024 * 1024)
        digest_short = sha256_file(local_fp)[:12]
        is_mock = isinstance(self.api, LocalMockHfApi)

        last_err: Optional[Exception] = None
        for attempt in range(1, max_retries + 1):
            t0 = time.monotonic()
            try:
                if not is_mock:
                    log(f"[HF ↑] Uploading {remote_path} ({size_mb:.2f} MB)...")
                self.api.upload_file(
                    path_or_fileobj=str(local_fp),
                    path_in_repo=remote_path,
                    repo_id=self.repo_id,
                    repo_type="dataset",
                    commit_message=f"checkpoint({self.dataset_version}): {remote_path}",
                )
                # Verify remote size matches local bytes
                if hasattr(self.api, "get_paths_info"):
                    infos = self.api.get_paths_info(repo_id=self.repo_id, paths=[remote_path], repo_type="dataset")
                    if not infos or int(infos[0].size) != expected_size:
                        remote_size = infos[0].size if infos else -1
                        raise IntegrityError(
                            f"Remote size mismatch for {remote_path}: expected {expected_size}, got {remote_size}"
                        )
                if not is_mock:
                    elapsed = time.monotonic() - t0
                    log(f"[HF ✓] Verified {remote_path} (sha256={digest_short}, {elapsed:.1f}s)")
                return expected_size
            except Exception as exc:
                last_err = exc
                if attempt < max_retries:
                    backoff = 0.01 if is_mock else min(2.0 ** (attempt - 1), 16.0)
                    if not is_mock:
                        log(f"[HF ↻] Retry {attempt}/{max_retries} for {remote_path} in {backoff:.0f}s after: {exc}")
                    time.sleep(backoff)
        raise RuntimeError(f"Failed uploading {remote_path} after {max_retries} attempts: {last_err}") from last_err

    def commit_shard(
        self,
        stage: str,
        shard_relpath: str,
        local_path: str | Path,
        row_count: int,
        source_cursor: Optional[tuple[str, int, int, int]] = None,
    ) -> dict[str, Any]:
        """Atomically commit a shard: upload data first, update manifest, upload cursor.json LAST."""
        lp = Path(local_path)
        if not lp.exists():
            raise FileNotFoundError(f"Shard does not exist: {lp}")
        digest = sha256_file(lp)
        size = lp.stat().st_size

        # 1. Upload shard payload first and verify size
        self.upload_file_with_retry(lp, shard_relpath)

        # 2. Record verified shard entry in manifest
        entry = {
            "sha256": digest,
            "size": size,
            "row_count": int(row_count),
            "stage": stage,
            "committed_at": utc_now_iso(),
        }
        self.manifest["shards"][shard_relpath] = entry
        self.manifest["stages"].setdefault(stage, {})["last_shard"] = shard_relpath
        self.manifest["stages"][stage]["updated_at"] = utc_now_iso()

        if source_cursor is not None:
            source_name, shard_idx, row_idx, total_processed = source_cursor
            self.cursor["sources"][source_name] = {
                "shard_idx": int(shard_idx),
                "row_idx": int(row_idx),
                "total_processed": int(total_processed),
                "last_shard": shard_relpath,
                "updated_at": utc_now_iso(),
            }

        # 3. Persist local state atomically, upload manifest, then upload cursor.json LAST (commit marker!)
        self.save_local_state()
        self.upload_file_with_retry(self.manifest_path, "state/manifest.json")
        self.upload_file_with_retry(self.cursor_path, "state/cursor.json")
        self._last_ckpt_time = time.monotonic()
        return entry

    def _download_remote(self, remote_path: str, local_dest: Path) -> bool:
        if self.no_upload or not self.repo_id or self.api is None:
            return local_dest.exists()
        try:
            if isinstance(self.api, LocalMockHfApi):
                self.api.download_file(self.repo_id, remote_path, self.workdir)
                return local_dest.exists()
            downloaded = hf_hub_download(
                repo_id=self.repo_id,
                filename=remote_path,
                repo_type="dataset",
                token=self.token or None,
                local_dir=str(self.workdir),
            )
            return Path(downloaded).exists()
        except Exception:
            return False

    def resume_from_remote(self) -> dict[str, Any]:
        """Download remote state & human decisions, verify local shard SHA-256s, return resume cursor."""
        self._download_remote("state/manifest.json", self.manifest_path)
        self._download_remote("state/cursor.json", self.cursor_path)

        if self.manifest_path.exists():
            self.manifest = json.loads(self.manifest_path.read_text(encoding="utf-8"))
        if self.cursor_path.exists():
            self.cursor = json.loads(self.cursor_path.read_text(encoding="utf-8"))

        # Sync human decision files if remote API supports listing
        if not self.no_upload and self.repo_id and self.api is not None and hasattr(self.api, "list_repo_files"):
            try:
                for rf in self.api.list_repo_files(repo_id=self.repo_id, repo_type="dataset"):
                    if rf.startswith("state/human_decisions/") and rf.endswith(".json"):
                        self._download_remote(rf, self.workdir / rf)
            except Exception:
                pass

        # Verify integrity of any locally present committed shards
        for relpath, info in self.manifest.get("shards", {}).items():
            lp = self.workdir / relpath
            if lp.exists():
                actual = sha256_file(lp)
                if actual != info["sha256"]:
                    raise IntegrityError(
                        f"Local shard SHA-256 mismatch for {relpath}: expected {info['sha256']}, got {actual}"
                    )

        if not isinstance(self.api, LocalMockHfApi):
            n_shards = len(self.manifest.get("shards", {}))
            cursors_str = ", ".join(
                f"{k}:row={v.get('row_idx', -1)}" for k, v in sorted(self.cursor.get("sources", {}).items())
            ) or "none"
            log(f"[HF ↓] Resumed state from {self.repo_id or 'local'} — shards={n_shards} | cursors=[{cursors_str}]")

        return self.cursor

    def get_source_cursor(self, source_name: str) -> dict[str, Any]:
        return self.cursor.get("sources", {}).get(
            source_name, {"shard_idx": 0, "row_idx": -1, "total_processed": 0, "last_shard": None}
        )

    def record_gate_ready(self, gate: str, review_files: list[str | Path]) -> None:
        gate = gate.upper()
        if gate not in self.GATE_ORDER:
            raise ValueError(f"Unknown gate: {gate}")
        if self.manifest["gates"][gate]["status"] == "approved" and not self.force:
            return
        rel_files: list[str] = []
        for rf in review_files:
            rp = Path(rf)
            if rp.exists():
                try:
                    rel = str(rp.resolve().relative_to(self.workdir.resolve()))
                except ValueError:
                    rel = f"reviews/{rp.name}"
                self.upload_file_with_retry(rp, rel)
                rel_files.append(rel)
        self.manifest["gates"][gate]["status"] = "awaiting_human"
        self.manifest["gates"][gate]["review_files"] = rel_files
        self.save_local_state()
        self.upload_file_with_retry(self.manifest_path, "state/manifest.json")
        self.upload_file_with_retry(self.cursor_path, "state/cursor.json")

    def approve_gate(self, gate: str, decisions_path: Optional[str | Path] = None) -> None:
        gate = gate.upper()
        if gate not in self.GATE_ORDER:
            raise ValueError(f"Unknown gate: {gate}")
        if self.manifest["gates"][gate]["status"] == "approved" and not self.force and decisions_path is None:
            return
        saved_rel: Optional[str] = None
        if decisions_path is not None:
            dp = Path(decisions_path)
            if not dp.exists():
                raise FileNotFoundError(f"Decisions JSON not found: {dp}")
            # Validate JSON structure
            json.loads(dp.read_text(encoding="utf-8"))
            dest = self.state_dir / "human_decisions" / f"human_decisions_{gate}.json"
            atomic_write_bytes(dest, dp.read_bytes())
            saved_rel = f"state/human_decisions/human_decisions_{gate}.json"
            self.upload_file_with_retry(dest, saved_rel)

        self.manifest["gates"][gate]["status"] = "approved"
        self.manifest["gates"][gate]["approved_at"] = utc_now_iso()
        if saved_rel:
            self.manifest["gates"][gate]["decisions_file"] = saved_rel
        self.save_local_state()
        self.upload_file_with_retry(self.manifest_path, "state/manifest.json")
        self.upload_file_with_retry(self.cursor_path, "state/cursor.json")

    def is_gate_approved(self, gate: str) -> bool:
        gate = gate.upper()
        return self.manifest.get("gates", {}).get(gate, {}).get("status") == "approved"

    def require_gate_approved(self, gate: str) -> None:
        gate = gate.upper()
        if not self.is_gate_approved(gate):
            raise GateNotApprovedError(
                f"STOP_FOR_HUMAN: Gate {gate} has not been approved yet.\n"
                f"Review the HTML contact sheet in reviews/ and run:\n"
                f"  python athena_lite_data/run_pipeline.py --approve-gate {gate} --resume"
            )

    def get_decisions_path(self, gate: str) -> Optional[Path]:
        gate = gate.upper()
        p = self.state_dir / "human_decisions" / f"human_decisions_{gate}.json"
        return p if p.exists() else None

    def prune_uploaded_raw(self) -> int:
        """Delete local raw_parsed shards that are verified committed in manifest."""
        removed = 0
        for relpath, info in list(self.manifest.get("shards", {}).items()):
            if relpath.startswith("raw_parsed/"):
                lp = self.workdir / relpath
                if lp.exists() and sha256_file(lp) == info["sha256"]:
                    lp.unlink()
                    removed += 1
        return removed
