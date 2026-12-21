"""Synthetic 2-turn bug-injection critique/repair generator STRICTLY from human-approved Gold SFT seeds."""

from __future__ import annotations

import difflib
import random
import re
from typing import Any, Optional

from .progress import ProgressTracker
from .schema import Bucket, CanonicalRecord, make_sample_id


def _inject_low_contrast(code: str) -> tuple[str, str]:
    # Change dark readable text to near-white low contrast
    mutated, n = re.subn(
        r"(color\s*:\s*)(#[0-9a-fA-F]{3,6}|black|rgb\([^)]+\))",
        r"\1#e5e7eb",
        code,
        count=1,
        flags=re.IGNORECASE,
    )
    if n == 0:
        return "", ""
    return mutated, "Body text color has unreadable WCAG contrast against the light background. Restore high-contrast ink."


def _inject_overflow_clip(code: str) -> tuple[str, str]:
    mutated, n = re.subn(
        r"(left\s*:\s*)(-?\d+(?:\.\d+)?px)",
        r"\1-120px",
        code,
        count=1,
        flags=re.IGNORECASE,
    )
    if n == 0:
        return "", ""
    return mutated, "Element is shifted past the left artboard edge and clipped. Restore the intended left offset."


def _inject_svg_stroke_drop(code: str) -> tuple[str, str]:
    mutated, n = re.subn(r'fill\s*=\s*"#[0-9a-fA-F]{3,6}"', 'fill="#f8fafc"', code, count=1)
    if n == 0:
        return "", ""
    return mutated, "Primary vector fill lost contrast against the canvas background. Restore original fill color."


def generate_critique_pairs(
    records: list[CanonicalRecord],
    target_count: int = 1500,
    seed: int = 42,
) -> list[CanonicalRecord]:
    """Generate 2-turn critique + unified-diff repair pairs ONLY from human-approved Gold SFT seeds."""
    rng = random.Random(seed)
    gold_seeds = [
        r for r in records
        if r.bucket == Bucket.ACCEPTED.value and r.is_gold_sft and r.split_assigned != "eval_60_blind"
    ]
    if not gold_seeds:
        return []

    rng.shuffle(gold_seeds)
    pairs: list[CanonicalRecord] = []

    with ProgressTracker("[critique] bug-inject", total=len(gold_seeds), unit="seed", log_every=50) as pbar:
        for seed_rec in gold_seeds:
            if len(pairs) >= target_count:
                break
            injectors = (
                [_inject_svg_stroke_drop]
                if seed_rec.code_format == "svg"
                else [_inject_low_contrast, _inject_overflow_clip]
            )
            for inj_fn in injectors:
                if len(pairs) >= target_count:
                    break
                buggy, critique = inj_fn(seed_rec.canonical_code)
                if not buggy or buggy == seed_rec.canonical_code:
                    continue
                diff = "".join(
                    difflib.unified_diff(
                        buggy.splitlines(keepends=True),
                        seed_rec.canonical_code.splitlines(keepends=True),
                        fromfile="buggy",
                        tofile="fixed",
                    )
                )
                pid = make_sample_id("critique", f"{seed_rec.sample_id}_{inj_fn.__name__}")
                pairs.append(
                    CanonicalRecord(
                        sample_id=pid,
                        source_name=f"{seed_rec.source_name}_critique",
                        source_dataset_id=seed_rec.source_dataset_id,
                        source_item_id=seed_rec.source_item_id,
                        source_split=seed_rec.split_assigned,
                        origin_type=seed_rec.origin_type,
                        license_tier=seed_rec.license_tier,
                        license_note=seed_rec.license_note,
                        domain=seed_rec.domain,
                        task_type="critique_repair",
                        prompt=f"Critique the layout defect and output the corrected code.\nDefect hint: {critique}",
                        code_format=seed_rec.code_format,
                        canonical_code=seed_rec.canonical_code,
                        input_code=buggy,
                        width=seed_rec.width,
                        height=seed_rec.height,
                        split_assigned="cpt_train",
                        style_tags=list(seed_rec.style_tags),
                        notes=diff[:4000],
                    )
                )
            pbar.update(1, {"pairs": len(pairs), "target": target_count})
        pbar.close(f"generated {len(pairs)} 2-turn critique pairs from {len(gold_seeds)} gold seeds")
    return pairs
