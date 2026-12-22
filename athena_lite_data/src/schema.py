"""Canonical record schema, provenance enums, and JSONL audit logging."""

from __future__ import annotations

import hashlib
import json
import threading
from dataclasses import asdict, dataclass, field
from datetime import datetime, timezone
from enum import Enum
from pathlib import Path
from typing import Any, Optional

import pyarrow as pa


class OriginType(str, Enum):
    HUMAN_AUTHORED = "human_authored"
    HUMAN_PREFERRED = "human_preferred"
    CURATED_TEACHER = "curated_teacher"
    VLM_DISTILLED_FROM_HUMAN = "vlm_distilled_from_human"
    SYNTHETIC_REPLAY = "synthetic_replay"


class LicenseTier(str, Enum):
    PERMISSIVE = "permissive"
    RESEARCH_NC = "research_nc"
    PRIVATE_REFERENCE = "private_reference"


class Bucket(str, Enum):
    ACCEPTED = "accepted"
    QUARANTINED_HYGIENE = "quarantined_hygiene"
    QUARANTINED_COMPILE_ERROR = "quarantined_compile_error"
    QUARANTINED_DUPLICATE = "quarantined_duplicate"
    HUMAN_REJECTED = "human_rejected"


class ReasonCode(str, Enum):
    OK = "OK"
    # Hygiene / Compile
    H1_COMPILE = "H1_COMPILE"
    H2_BLANK = "H2_BLANK"
    H3_BASE64_EXT = "H3_BASE64_EXT"
    H4_TEXT_CLIP = "H4_TEXT_CLIP"
    H5_TEXT_COLLIDE = "H5_TEXT_COLLIDE"
    H6_CONTRAST = "H6_CONTRAST"
    H7_SVG_GARBAGE = "H7_SVG_GARBAGE"
    H8_TOKEN_BUDGET = "H8_TOKEN_BUDGET"
    H8_LONG_CTX_RESERVE = "H8_LONG_CTX_RESERVE"
    # Dedup / Split / Leakage
    DUP_MINHASH = "DUP_MINHASH"
    DUP_PHASH = "DUP_PHASH"
    DUP_SIGLIP = "DUP_SIGLIP"
    EVAL_LEAKAGE_BLOCKED = "EVAL_LEAKAGE_BLOCKED"
    # Human review
    HUMAN_REJECT = "HUMAN_REJECT"
    # Adapter / Provenance filtering
    SYNTHETIC_DROPPED = "SYNTHETIC_DROPPED"
    HELD_OUT_TEST_SPLIT = "HELD_OUT_TEST_SPLIT"
    NO_CLEAR_WINNER = "NO_CLEAR_WINNER"
    DYNAMIC_JS_APP = "DYNAMIC_JS_APP"
    CHEMISTRY_CAP_EXCEEDED = "CHEMISTRY_CAP_EXCEEDED"
    NON_ENGLISH = "NON_ENGLISH"
    RAW_SIZE_CAP = "RAW_SIZE_CAP"
    EXCLUDED_NC_LICENSE = "EXCLUDED_NC_LICENSE"
    SCHEMA_SKIP = "SCHEMA_SKIP"
    LATEX_COMPILE_FAIL = "LATEX_COMPILE_FAIL"
    LOW_SSIM_FIDELITY = "LOW_SSIM_FIDELITY"
    LICENSE_NOT_PERMISSIVE = "LICENSE_NOT_PERMISSIVE"


def make_sample_id(source_name: str, source_item_id: str) -> str:
    """Create a deterministic, collision-resistant sample ID."""
    digest = hashlib.sha256(f"{source_name}::{source_item_id}".encode("utf-8")).hexdigest()[:16]
    return f"{source_name}_{digest}"


def utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


@dataclass
class CanonicalRecord:
    # Identity & Provenance
    sample_id: str
    source_name: str
    source_dataset_id: str
    source_item_id: str
    source_split: str
    origin_type: str  # OriginType value
    license_tier: str  # LicenseTier value
    license_note: str
    domain: str  # poster_social | ui_web | vector_cartoon | vector_illustration | vector_icon | math_diagram | vector_emblem | code_replay
    task_type: str = "create"  # create | edit | critique_repair | replay

    # Prompt & Code Payload
    prompt: str = ""
    code_format: str = "html_tailwind"  # html_tailwind | svg | code_text
    canonical_code: str = ""
    input_code: str = ""  # populated for edit / critique_repair tasks
    raw_metadata_json: str = "{}"
    token_count: int = 0

    # Artboard & Render Geometry
    width: int = 512
    height: int = 512
    letterbox_json: str = "{}"
    preview_native_path: str = ""
    preview_512_path: str = ""
    overlay_path: str = ""
    font_substitutions_json: str = "[]"
    paint_tree_json: str = ""

    # Hygiene & Audit Bucket
    bucket: str = Bucket.ACCEPTED.value
    reason_code: str = ReasonCode.OK.value
    hygiene_details_json: str = "{}"
    svg_primitive_count: int = 0
    svg_refit_used: bool = False
    svg_refit_ssim: float = -1.0

    # Dedup & Human Curation
    code_sha256: str = ""
    phash: str = ""
    duplicate_of: str = ""
    split_assigned: str = "unassigned"  # cpt_train | cpt_val | eval_60_blind | long_ctx_reserve
    is_gold_sft: bool = False
    style_tags: list[str] = field(default_factory=list)
    false_positive_flag: bool = False
    human_decision: str = ""  # "" | keep | reject | gold
    notes: str = ""
    created_at: str = field(default_factory=utc_now_iso)

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "CanonicalRecord":
        valid = {f.name for f in cls.__dataclass_fields__.values()}  # type: ignore[attr-defined]
        filtered = {k: v for k, v in data.items() if k in valid}
        if filtered.get("style_tags") is None:
            filtered["style_tags"] = []
        return cls(**filtered)


CANONICAL_PA_SCHEMA = pa.schema(
    [
        ("sample_id", pa.string()),
        ("source_name", pa.string()),
        ("source_dataset_id", pa.string()),
        ("source_item_id", pa.string()),
        ("source_split", pa.string()),
        ("origin_type", pa.string()),
        ("license_tier", pa.string()),
        ("license_note", pa.string()),
        ("domain", pa.string()),
        ("task_type", pa.string()),
        ("prompt", pa.string()),
        ("code_format", pa.string()),
        ("canonical_code", pa.string()),
        ("input_code", pa.string()),
        ("raw_metadata_json", pa.string()),
        ("token_count", pa.int32()),
        ("width", pa.int32()),
        ("height", pa.int32()),
        ("letterbox_json", pa.string()),
        ("preview_native_path", pa.string()),
        ("preview_512_path", pa.string()),
        ("overlay_path", pa.string()),
        ("font_substitutions_json", pa.string()),
        ("paint_tree_json", pa.string()),
        ("bucket", pa.string()),
        ("reason_code", pa.string()),
        ("hygiene_details_json", pa.string()),
        ("svg_primitive_count", pa.int32()),
        ("svg_refit_used", pa.bool_()),
        ("svg_refit_ssim", pa.float32()),
        ("code_sha256", pa.string()),
        ("phash", pa.string()),
        ("duplicate_of", pa.string()),
        ("split_assigned", pa.string()),
        ("is_gold_sft", pa.bool_()),
        ("style_tags", pa.list_(pa.string())),
        ("false_positive_flag", pa.bool_()),
        ("human_decision", pa.string()),
        ("notes", pa.string()),
        ("created_at", pa.string()),
    ]
)


def records_to_table(records: list[CanonicalRecord]) -> pa.Table:
    """Convert a list of CanonicalRecord objects into a strictly typed PyArrow table."""
    if not records:
        return pa.Table.from_pylist([], schema=CANONICAL_PA_SCHEMA)
    rows = [r.to_dict() for r in records]
    return pa.Table.from_pylist(rows, schema=CANONICAL_PA_SCHEMA)


def table_to_records(table: pa.Table) -> list[CanonicalRecord]:
    return [CanonicalRecord.from_dict(row) for row in table.to_pylist()]


class AuditLogger:
    """Thread-safe append-only JSONL audit logger recording every sample's fate."""

    def __init__(self, path: str | Path):
        self.path = Path(path)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._lock = threading.Lock()

    def log(
        self,
        sample_id: str,
        source_name: str,
        bucket: str | Bucket,
        reason_code: str | ReasonCode,
        stage: str,
        detail: Optional[dict[str, Any]] = None,
    ) -> None:
        entry = {
            "ts": utc_now_iso(),
            "stage": stage,
            "sample_id": sample_id,
            "source_name": source_name,
            "bucket": bucket.value if isinstance(bucket, Bucket) else str(bucket),
            "reason_code": reason_code.value if isinstance(reason_code, ReasonCode) else str(reason_code),
            "detail": detail or {},
        }
        line = json.dumps(entry, ensure_ascii=False) + "\n"
        with self._lock:
            with self.path.open("a", encoding="utf-8") as fh:
                fh.write(line)
                fh.flush()
