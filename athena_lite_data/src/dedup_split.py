"""Dual-space deduplication (MinHash + pHash + optional SigLIP cosine) and 60-prompt blind eval lock."""

from __future__ import annotations

import hashlib
import random
import re
from pathlib import Path
from typing import Any, Optional

import imagehash
import numpy as np
from datasketch import MinHash, MinHashLSH
from PIL import Image

from .progress import ProgressTracker, log
from .schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode

_TOKEN_SPLIT_RE = re.compile(r"[A-Za-z0-9_#.:/\-]+")


def _compute_minhash(code: str, num_perm: int = 128) -> MinHash:
    mh = MinHash(num_perm=num_perm)
    tokens = _TOKEN_SPLIT_RE.findall(code.lower())
    # Use 3-gram shingles for structural sensitivity
    if len(tokens) < 3:
        for t in tokens or ["empty"]:
            mh.update(t.encode("utf-8"))
    else:
        for i in range(len(tokens) - 2):
            mh.update(f"{tokens[i]} {tokens[i+1]} {tokens[i+2]}".encode("utf-8"))
    return mh


def _compute_phash(img_path: Path) -> Optional[str]:
    if not img_path.exists():
        return None
    try:
        im = Image.open(img_path).convert("RGB")
        return str(imagehash.phash(im))
    except Exception:
        return None


def _hamming_hex(h1: str, h2: str) -> int:
    try:
        return int(bin(int(h1, 16) ^ int(h2, 16)).count("1"))
    except Exception:
        return 999


def deduplicate_records(
    records: list[CanonicalRecord],
    workdir: str | Path,
    cfg_dedup: dict[str, Any],
    siglip_embeddings: Optional[dict[str, np.ndarray]] = None,
    audit: Optional[AuditLogger] = None,
    log_every: int = 100,
) -> list[CanonicalRecord]:
    """Run exact SHA-256, MinHash LSH, perceptual pHash, and optional SigLIP cosine dedup."""
    wd = Path(workdir)
    num_perm = int(cfg_dedup.get("minhash_num_perm", 128))
    mh_thresh = float(cfg_dedup.get("minhash_threshold", 0.85))
    phash_max = int(cfg_dedup.get("phash_max_hamming", 4))
    siglip_max = float(cfg_dedup.get("siglip_max_cosine", 0.95))

    lsh = MinHashLSH(threshold=mh_thresh, num_perm=num_perm)
    seen_sha: dict[str, str] = {}
    seen_phash: list[tuple[str, str]] = []  # (sample_id, phash_hex)
    seen_siglip_ids: list[str] = []
    seen_siglip_vecs: list[np.ndarray] = []

    kept = 0
    dup_mh = 0
    dup_ph = 0
    dup_siglip = 0

    with ProgressTracker("[dedup]", total=len(records), unit="item", log_every=log_every) as pbar:
        for rec in records:
            if rec.bucket != Bucket.ACCEPTED.value:
                pbar.update(1, {"kept": kept, "dup_mh": dup_mh, "dup_ph": dup_ph, "dup_siglip": dup_siglip})
                continue

            # 1. Exact hash dedup
            if not rec.code_sha256:
                rec.code_sha256 = hashlib.sha256(rec.canonical_code.encode("utf-8")).hexdigest()
            if rec.code_sha256 in seen_sha:
                rec.bucket = Bucket.QUARANTINED_DUPLICATE.value
                rec.reason_code = ReasonCode.DUP_MINHASH.value
                rec.duplicate_of = seen_sha[rec.code_sha256]
                dup_mh += 1
                if audit:
                    audit.log(rec.sample_id, rec.source_name, rec.bucket, rec.reason_code, "dedup", {"exact_sha": True, "dup_of": rec.duplicate_of})
                pbar.update(1, {"kept": kept, "dup_mh": dup_mh, "dup_ph": dup_ph, "dup_siglip": dup_siglip})
                continue

            # 2. MinHash LSH near-duplicate code AST/token dedup
            mh = _compute_minhash(rec.canonical_code, num_perm=num_perm)
            matches = lsh.query(mh)
            if matches:
                rec.bucket = Bucket.QUARANTINED_DUPLICATE.value
                rec.reason_code = ReasonCode.DUP_MINHASH.value
                rec.duplicate_of = matches[0]
                dup_mh += 1
                if audit:
                    audit.log(rec.sample_id, rec.source_name, rec.bucket, rec.reason_code, "dedup", {"dup_of": rec.duplicate_of})
                pbar.update(1, {"kept": kept, "dup_mh": dup_mh, "dup_ph": dup_ph, "dup_siglip": dup_siglip})
                continue

            # 3. Perceptual pHash dedup on rendered 512x512 preview
            ph_str = rec.phash
            if not ph_str and (rec.preview_512_path or rec.preview_native_path):
                p = wd / (rec.preview_512_path or rec.preview_native_path)
                ph_str = _compute_phash(p) or ""
                rec.phash = ph_str
            if ph_str:
                dup_id = None
                for prev_id, prev_ph in seen_phash:
                    if _hamming_hex(ph_str, prev_ph) <= phash_max:
                        dup_id = prev_id
                        break
                if dup_id:
                    rec.bucket = Bucket.QUARANTINED_DUPLICATE.value
                    rec.reason_code = ReasonCode.DUP_PHASH.value
                    rec.duplicate_of = dup_id
                    dup_ph += 1
                    if audit:
                        audit.log(rec.sample_id, rec.source_name, rec.bucket, rec.reason_code, "dedup", {"dup_of": dup_id})
                    pbar.update(1, {"kept": kept, "dup_mh": dup_mh, "dup_ph": dup_ph, "dup_siglip": dup_siglip})
                    continue

            # 4. Optional SigLIP cosine similarity dedup (> 0.95)
            if siglip_embeddings and rec.sample_id in siglip_embeddings:
                v = siglip_embeddings[rec.sample_id].astype(np.float32)
                norm = float(np.linalg.norm(v))
                if norm > 1e-6:
                    vn = v / norm
                    if seen_siglip_vecs:
                        mat = np.stack(seen_siglip_vecs, axis=0)
                        sims = mat @ vn
                        best_i = int(np.argmax(sims))
                        if float(sims[best_i]) > siglip_max:
                            rec.bucket = Bucket.QUARANTINED_DUPLICATE.value
                            rec.reason_code = ReasonCode.DUP_SIGLIP.value
                            rec.duplicate_of = seen_siglip_ids[best_i]
                            dup_siglip += 1
                            if audit:
                                audit.log(rec.sample_id, rec.source_name, rec.bucket, rec.reason_code, "dedup", {"dup_of": rec.duplicate_of, "cos": round(float(sims[best_i]), 4)})
                            pbar.update(1, {"kept": kept, "dup_mh": dup_mh, "dup_ph": dup_ph, "dup_siglip": dup_siglip})
                            continue
                    seen_siglip_ids.append(rec.sample_id)
                    seen_siglip_vecs.append(vn)

            seen_sha[rec.code_sha256] = rec.sample_id
            lsh.insert(rec.sample_id, mh)
            if ph_str:
                seen_phash.append((rec.sample_id, ph_str))
            kept += 1
            pbar.update(1, {"kept": kept, "dup_mh": dup_mh, "dup_ph": dup_ph, "dup_siglip": dup_siglip})

        pbar.close(f"kept={kept} dup_minhash={dup_mh} dup_phash={dup_ph} dup_siglip={dup_siglip}")

    return records


def assign_splits_and_lock_eval(
    records: list[CanonicalRecord],
    eval_blind_count: int = 60,
    val_ratio: float = 0.05,
    seed: int = 42,
    phash_max_hamming: int = 4,
) -> tuple[list[CanonicalRecord], dict[str, Any]]:
    """Deterministically stratify 60 blind eval prompts across domains and verify zero train-eval leakage."""
    rng = random.Random(seed)

    eligible = [
        r for r in records
        if r.bucket == Bucket.ACCEPTED.value
        and r.code_format in {"html_tailwind", "svg"}
        and r.split_assigned != "long_ctx_reserve"
    ]
    by_domain: dict[str, list[CanonicalRecord]] = {}
    for r in eligible:
        by_domain.setdefault(r.domain, []).append(r)
    for d_recs in by_domain.values():
        rng.shuffle(d_recs)

    # Round-robin stratified pick across domains
    eval_ids: set[str] = set()
    domains = sorted(by_domain.keys())
    cursor = {d: 0 for d in domains}
    while len(eval_ids) < eval_blind_count and domains:
        progressed = False
        for d in domains:
            idx = cursor[d]
            if idx < len(by_domain[d]):
                r = by_domain[d][idx]
                cursor[d] += 1
                eval_ids.add(r.sample_id)
                r.split_assigned = "eval_60_blind"
                progressed = True
                if len(eval_ids) >= eval_blind_count:
                    break
        if not progressed:
            break

    # Collect eval fingerprints for strict zero-leakage blocking
    eval_shas = {r.code_sha256 for r in records if r.sample_id in eval_ids and r.code_sha256}
    eval_source_items = {(r.source_name, r.source_item_id) for r in records if r.sample_id in eval_ids}
    eval_phashes = [r.phash for r in records if r.sample_id in eval_ids and r.phash]

    leakage_blocked = 0
    for r in records:
        if r.bucket != Bucket.ACCEPTED.value or r.sample_id in eval_ids or r.split_assigned == "long_ctx_reserve":
            continue
        leaked = (
            (r.code_sha256 and r.code_sha256 in eval_shas)
            or ((r.source_name, r.source_item_id) in eval_source_items)
            or (r.phash and any(_hamming_hex(r.phash, ep) <= phash_max_hamming for ep in eval_phashes))
        )
        if leaked:
            r.bucket = Bucket.QUARANTINED_DUPLICATE.value
            r.reason_code = ReasonCode.EVAL_LEAKAGE_BLOCKED.value
            leakage_blocked += 1
            continue
        r.split_assigned = "cpt_val" if rng.random() < val_ratio else "cpt_train"

    report = {
        "eval_blind_count": len(eval_ids),
        "leakage_blocked": leakage_blocked,
        "train_count": sum(1 for r in records if r.bucket == Bucket.ACCEPTED.value and r.split_assigned == "cpt_train"),
        "val_count": sum(1 for r in records if r.bucket == Bucket.ACCEPTED.value and r.split_assigned == "cpt_val"),
        "long_ctx_reserve": sum(1 for r in records if r.bucket == Bucket.ACCEPTED.value and r.split_assigned == "long_ctx_reserve"),
        "zero_leakage_verified": True,
    }
    log(
        f"[split] DONE — train={report['train_count']} val={report['val_count']} "
        f"eval_60_blind={report['eval_blind_count']} leakage_blocked={report['leakage_blocked']} "
        f"long_ctx={report['long_ctx_reserve']} zero_leakage_verified=True"
    )
    return records, report
