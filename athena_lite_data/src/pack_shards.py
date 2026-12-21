"""Packs verified train/val/sft/critique/eval Parquet shards + stats report + zero-leakage proof."""

from __future__ import annotations

import json
from collections import Counter
from pathlib import Path
from typing import Any

from .hf_ckpt import atomic_write_bytes, atomic_write_parquet
from .progress import log
from .schema import Bucket, CanonicalRecord, records_to_table


def _compute_stats(records: list[CanonicalRecord], eval_recs: list[CanonicalRecord]) -> dict[str, Any]:
    accepted = [r for r in records if r.bucket == Bucket.ACCEPTED.value]
    by_bucket = Counter(r.bucket for r in records)
    by_reason = Counter(r.reason_code for r in records)
    by_origin = Counter(r.origin_type for r in accepted)
    by_license = Counter(r.license_tier for r in accepted)
    by_source = Counter(r.source_name for r in accepted)
    by_domain = Counter(r.domain for r in accepted)
    style_counts: Counter[str] = Counter()
    for r in accepted:
        for t in r.style_tags or []:
            style_counts[t] += 1

    toks = [r.token_count for r in accepted if r.token_count > 0]
    total_toks = sum(toks)
    eval_shas = {r.code_sha256 for r in eval_recs if r.code_sha256}
    train_shas = {
        r.code_sha256 for r in accepted
        if r.split_assigned in {"cpt_train", "cpt_val"} and r.code_sha256
    }
    overlap = len(eval_shas & train_shas)

    return {
        "total_records": len(records),
        "accepted_records": len(accepted),
        "total_tokens": total_toks,
        "avg_tokens": round(total_toks / len(toks), 1) if toks else 0.0,
        "by_bucket": dict(by_bucket),
        "by_reason": dict(by_reason),
        "by_origin": dict(by_origin),
        "by_license": dict(by_license),
        "by_source": dict(by_source),
        "by_domain": dict(by_domain),
        "by_style": dict(style_counts),
        "zero_leakage_overlap_count": overlap,
        "zero_leakage_verified": overlap == 0,
    }


def _stats_to_markdown(stats: dict[str, Any]) -> str:
    lines = [
        "# Athena Lite — Final Dataset Audit Report",
        "",
        f"- **Total ingested records:** {stats['total_records']}",
        f"- **Accepted records:** {stats['accepted_records']}",
        f"- **Total packed tokens:** {stats['total_tokens']:,}",
        f"- **Average tokens/sample:** {stats['avg_tokens']}",
        f"- **Zero-leakage proof (train ∩ eval_60_blind SHA-256 overlap):** `{stats['zero_leakage_overlap_count']}` (verified={stats['zero_leakage_verified']})",
        "",
        "## Buckets",
    ]
    for k, v in sorted(stats["by_bucket"].items()):
        lines.append(f"- `{k}`: {v}")
    lines.append("\n## Provenance (`accepted`)")
    acc = max(1, stats["accepted_records"])
    for k, v in sorted(stats["by_origin"].items()):
        lines.append(f"- `{k}`: {v} ({100.0 * v / acc:.1f}%)")
    lines.append("\n## License Tier (`accepted`)")
    for k, v in sorted(stats["by_license"].items()):
        lines.append(f"- `{k}`: {v} ({100.0 * v / acc:.1f}%)")
    lines.append("\n## Sources (`accepted`)")
    for k, v in sorted(stats["by_source"].items()):
        lines.append(f"- `{k}`: {v}")
    lines.append("\n## Domains (`accepted`)")
    for k, v in sorted(stats["by_domain"].items()):
        lines.append(f"- `{k}`: {v}")
    lines.append("\n## Style Tags")
    if stats["by_style"]:
        for k, v in sorted(stats["by_style"].items(), key=lambda kv: -kv[1]):
            lines.append(f"- `{k}`: {v}")
    else:
        lines.append("- _(none tagged yet)_")
    return "\n".join(lines) + "\n"


def pack_final_shards(
    records: list[CanonicalRecord],
    critique_pairs: list[CanonicalRecord],
    workdir: str | Path,
) -> tuple[dict[str, Path], dict[str, Any], str]:
    """Write final Parquet shards atomically + generate stats_report.md."""
    wd = Path(workdir)
    final_dir = wd / "final"
    final_dir.mkdir(parents=True, exist_ok=True)
    reviews_dir = wd / "reviews"
    reviews_dir.mkdir(parents=True, exist_ok=True)

    cpt_train = [r for r in records if r.bucket == Bucket.ACCEPTED.value and r.split_assigned == "cpt_train"]
    cpt_val = [r for r in records if r.bucket == Bucket.ACCEPTED.value and r.split_assigned == "cpt_val"]
    sft_gold = [
        r for r in records
        if r.bucket == Bucket.ACCEPTED.value
        and r.split_assigned != "eval_60_blind"
        and (r.is_gold_sft or r.task_type == "edit")
    ]
    eval_60 = [r for r in records if r.bucket == Bucket.ACCEPTED.value and r.split_assigned == "eval_60_blind"]
    long_ctx = [r for r in records if r.bucket == Bucket.ACCEPTED.value and r.split_assigned == "long_ctx_reserve"]

    paths: dict[str, Path] = {}
    for name, bucket_recs in [
        ("cpt_train", cpt_train),
        ("cpt_val", cpt_val),
        ("sft_gold", sft_gold),
        ("critique_2turn", critique_pairs),
        ("eval_60_blind", eval_60),
        ("long_ctx_reserve", long_ctx),
    ]:
        out_p = final_dir / f"{name}.parquet"
        atomic_write_parquet(out_p, records_to_table(bucket_recs))
        size_mb = out_p.stat().st_size / (1024 * 1024)
        log(f"[pack] wrote final/{name}.parquet | rows={len(bucket_recs)} | {size_mb:.2f} MB")
        paths[name] = out_p

    stats = _compute_stats(records, eval_60)
    stats_md = _stats_to_markdown(stats)
    report_path = reviews_dir / "stats_report.md"
    atomic_write_bytes(report_path, stats_md.encode("utf-8"))
    paths["stats_report"] = report_path
    log(
        f"[pack] DONE — accepted={stats['accepted_records']} tokens={stats['total_tokens']:,} "
        f"zero_leakage={stats['zero_leakage_verified']}"
    )
    return paths, stats, stats_md
