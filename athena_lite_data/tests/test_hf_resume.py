"""Unit test simulating mid-shard crash & resume round-trip, SHA-256 checks, and hard human gates."""

from __future__ import annotations

import json
from pathlib import Path

import pyarrow.parquet as pq
import pytest

from athena_lite_data.src.hf_ckpt import (
    FinalOverwriteError,
    GateNotApprovedError,
    HFCheckpointManager,
    IntegrityError,
    LocalMockHfApi,
    atomic_write_parquet,
    sha256_file,
)
from athena_lite_data.src.schema import CanonicalRecord, records_to_table, table_to_records


def _make_records(prefix: str, start: int, count: int) -> list[CanonicalRecord]:
    return [
        CanonicalRecord(
            sample_id=f"{prefix}_{i:04d}",
            source_name="crello",
            source_dataset_id="cyberagent/crello",
            source_item_id=str(i),
            source_split="train",
            origin_type="human_authored",
            license_tier="permissive",
            license_note="CDLA-Permissive-2.0",
            domain="poster_social",
            prompt=f"Poster {i}",
            canonical_code=f'<div style="width:512px;height:512px;">Card {i}</div>',
        )
        for i in range(start, start + count)
    ]


def test_crash_resume_and_sha256_parity(tmp_path):
    cfg = {
        "dataset_version": "v1.0",
        "seed": 42,
        "checkpoint_shard_size": 10,
        "checkpoint_interval_seconds": 1200,
    }
    hub_dir = tmp_path / "mock_hub"
    work_a = tmp_path / "session_a"
    api = LocalMockHfApi(hub_dir)

    ckpt_a = HFCheckpointManager(work_a, cfg, repo_id="odyssey/test-repo", hf_api=api)

    # Commit shard 0 cleanly (rows 0..9)
    shard0_recs = _make_records("s", 0, 10)
    rel0 = "compiled/shards/crello_0000.parquet"
    lp0 = work_a / rel0
    digest0 = atomic_write_parquet(lp0, records_to_table(shard0_recs))
    # Verify no lingering .tmp file
    assert not (lp0.with_name(f"{lp0.name}.tmp")).exists()
    ckpt_a.commit_shard("ingest_compile", rel0, lp0, len(shard0_recs), ("crello", 1, 9, 10))

    # Simulate mid-upload network crash on shard 1 cursor update!
    shard1_recs = _make_records("s", 10, 10)
    rel1 = "compiled/shards/crello_0001.parquet"
    lp1 = work_a / rel1
    atomic_write_parquet(lp1, records_to_table(shard1_recs))
    api.fail_on_call = api.call_count + 3  # fail on cursor.json upload attempt #1 -> retry succeeds!
    ckpt_a.commit_shard("ingest_compile", rel1, lp1, len(shard1_recs), ("crello", 2, 19, 20))

    # Simulate fresh Kaggle session B resuming from remote HF Hub
    work_b = tmp_path / "session_b"
    api_b = LocalMockHfApi(hub_dir)
    ckpt_b = HFCheckpointManager(work_b, cfg, repo_id="odyssey/test-repo", hf_api=api_b)
    cursor = ckpt_b.resume_from_remote()
    assert cursor["sources"]["crello"]["row_idx"] == 19
    assert cursor["sources"]["crello"]["shard_idx"] == 2
    assert ckpt_b.manifest["shards"][rel0]["sha256"] == digest0

    # Continue from row_idx + 1 (20..24) with zero duplicates
    shard2_recs = _make_records("s", 20, 5)
    rel2 = "compiled/shards/crello_0002.parquet"
    lp2 = work_b / rel2
    atomic_write_parquet(lp2, records_to_table(shard2_recs))
    ckpt_b.commit_shard("ingest_compile", rel2, lp2, len(shard2_recs), ("crello", 3, 24, 25))

    # Verify total parity & zero duplicates across all 3 remote shards
    all_ids: list[str] = []
    for rel in (rel0, rel1, rel2):
        dest = tmp_path / "verify" / rel
        api_b.download_file("odyssey/test-repo", rel, tmp_path / "verify")
        assert sha256_file(dest) == ckpt_b.manifest["shards"][rel]["sha256"]
        recs = table_to_records(pq.read_table(dest))
        all_ids.extend(r.sample_id for r in recs)

    assert len(all_ids) == 25
    assert len(set(all_ids)) == 25


def test_corrupted_local_shard_raises_integrity_error(tmp_path):
    cfg = {"dataset_version": "v1.0", "seed": 42}
    api = LocalMockHfApi(tmp_path / "hub")
    work = tmp_path / "work"
    ckpt = HFCheckpointManager(work, cfg, repo_id="odyssey/test-repo", hf_api=api)

    rel = "compiled/shards/crello_0000.parquet"
    lp = work / rel
    atomic_write_parquet(lp, records_to_table(_make_records("c", 0, 3)))
    ckpt.commit_shard("ingest_compile", rel, lp, 3, ("crello", 1, 2, 3))

    # Corrupt local file
    lp.write_bytes(b"corrupted bytes")
    with pytest.raises(IntegrityError):
        ckpt.resume_from_remote()


def test_hard_human_gate_and_final_overwrite_protection(tmp_path):
    cfg = {"dataset_version": "v1.0", "seed": 42}
    api = LocalMockHfApi(tmp_path / "hub")
    work = tmp_path / "work"
    ckpt = HFCheckpointManager(work, cfg, repo_id="odyssey/test-repo", hf_api=api)

    with pytest.raises(GateNotApprovedError):
        ckpt.require_gate_approved("A")

    dec_path = tmp_path / "human_decisions_A.json"
    dec_path.write_text(json.dumps({"gate": "A", "decisions": {}}), encoding="utf-8")
    ckpt.approve_gate("A", decisions_path=dec_path)
    ckpt.require_gate_approved("A")  # now succeeds

    # Protect final/ shards from silent overwrite
    final_lp = work / "final" / "cpt_train.parquet"
    atomic_write_parquet(final_lp, records_to_table(_make_records("f", 0, 2)))
    ckpt.commit_shard("final", "final/cpt_train.parquet", final_lp, 2)
    with pytest.raises(FinalOverwriteError):
        ckpt.commit_shard("final", "final/cpt_train.parquet", final_lp, 2)
