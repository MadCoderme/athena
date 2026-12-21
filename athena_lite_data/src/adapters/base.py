"""Base source adapter contract with mandatory 3-row streaming schema verification."""

from __future__ import annotations

import json
import re
from abc import ABC, abstractmethod
from dataclasses import dataclass, field
from typing import Any, Iterator, Optional

import numpy as np

try:
    from datasets import load_dataset
except ImportError:  # pragma: no cover
    load_dataset = None  # type: ignore[assignment]

try:
    from huggingface_hub import hf_hub_download, model_info, dataset_info
except ImportError:  # pragma: no cover
    hf_hub_download = None  # type: ignore[assignment]
    dataset_info = None  # type: ignore[assignment]

from ..schema import AuditLogger, CanonicalRecord, make_sample_id


class SchemaContractError(RuntimeError):
    """Raised loudly when a Hugging Face dataset does not satisfy an adapter's required schema."""


class GatedOrUnavailableError(RuntimeError):
    """Raised when a Hugging Face dataset requires login/approval or cannot be accessed."""


@dataclass
class SchemaProbeReport:
    source_name: str
    hf_id: str
    status: str  # ok | gated | error | skipped
    splits: list[str] = field(default_factory=list)
    columns: list[str] = field(default_factory=list)
    field_types: dict[str, str] = field(default_factory=dict)
    nested_keys: dict[str, list[str]] = field(default_factory=dict)
    license_note: str = ""
    sample_preview: list[dict[str, Any]] = field(default_factory=list)
    error: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "source_name": self.source_name,
            "hf_id": self.hf_id,
            "status": self.status,
            "splits": self.splits,
            "columns": self.columns,
            "field_types": self.field_types,
            "nested_keys": self.nested_keys,
            "license_note": self.license_note,
            "sample_preview": self.sample_preview,
            "error": self.error,
        }


def _summarize_value(val: Any) -> Any:
    if val is None:
        return None
    if isinstance(val, (bool, int, float)):
        return val
    if isinstance(val, str):
        return val[:160] + ("..." if len(val) > 160 else "")
    if isinstance(val, bytes):
        return f"<bytes len={len(val)}>"
    if isinstance(val, list):
        return f"<list len={len(val)}>"
    if isinstance(val, dict):
        return f"<dict keys={list(val.keys())[:10]}>"
    if hasattr(val, "size") and hasattr(val, "mode"):
        return f"<PIL.Image {val.mode} {val.size}>"
    return f"<{type(val).__name__}>"


def extract_dominant_color(img: Any, default: str = "#cbd5e1") -> str:
    """Compute a fast deterministic dominant hex color from a PIL Image."""
    try:
        small = img.convert("RGB").resize((16, 16))
        arr = np.asarray(small, dtype=np.uint8).reshape(-1, 3)
        med = np.median(arr, axis=0).astype(int)
        return f"#{med[0]:02x}{med[1]:02x}{med[2]:02x}"
    except Exception:
        return default


def safe_hex_color(val: Any, default: str = "#000000") -> str:
    if isinstance(val, str):
        v = val.strip()
        if re.match(r"^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$", v):
            return v
        if v.startswith("rgb"):
            return v
    if isinstance(val, dict) and {"r", "g", "b"}.issubset(val.keys()):
        r = int(round(float(val["r"]) * (255 if float(val["r"]) <= 1.0 else 1)))
        g = int(round(float(val["g"]) * (255 if float(val["g"]) <= 1.0 else 1)))
        b = int(round(float(val["b"]) * (255 if float(val["b"]) <= 1.0 else 1)))
        a = val.get("a", 1.0)
        r, g, b = max(0, min(255, r)), max(0, min(255, g)), max(0, min(255, b))
        if a is not None and float(a) < 0.99:
            return f"rgba({r},{g},{b},{round(float(a), 3)})"
        return f"#{r:02x}{g:02x}{b:02x}"
    if isinstance(val, (list, tuple)) and len(val) >= 3:
        try:
            scale = 255.0 if all(float(x) <= 1.0 for x in val[:3]) else 1.0
            r = max(0, min(255, int(round(float(val[0]) * scale))))
            g = max(0, min(255, int(round(float(val[1]) * scale))))
            b = max(0, min(255, int(round(float(val[2]) * scale))))
            return f"#{r:02x}{g:02x}{b:02x}"
        except Exception:
            pass
    return default


def escape_html(text: str) -> str:
    return (
        str(text)
        .replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace('"', "&quot;")
    )


def extract_first_html_or_svg(text: str) -> Optional[tuple[str, str]]:
    """Extract the first fenced or raw HTML/SVG document from an LLM response."""
    if not text:
        return None
    # Prefer fenced ```html / ```svg blocks
    fenced = re.findall(r"```(?:html|xml|svg)?\s*\n([\s\S]*?)```", text, flags=re.IGNORECASE)
    for block in fenced:
        s = block.strip()
        if "<svg" in s.lower() and "</html>" not in s.lower() and "<body" not in s.lower() and "<div" not in s.lower():
            m = re.search(r"(<svg[\s\S]*?</svg>)", s, flags=re.IGNORECASE)
            if m:
                return ("svg", m.group(1))
        if any(tok in s.lower() for tok in ["<!doctype html", "<html", "<div", "<section", "<main", "<header"]):
            return ("html_tailwind", s)
    # Fallback: raw HTML/SVG
    m_html = re.search(r"(<!DOCTYPE html[\s\S]*?</html>|<html[\s\S]*?</html>)", text, flags=re.IGNORECASE)
    if m_html:
        return ("html_tailwind", m_html.group(1))
    m_svg = re.search(r"(<svg[\s\S]*?</svg>)", text, flags=re.IGNORECASE)
    if m_svg:
        return ("svg", m_svg.group(1))
    return None


def make_probe_error_report(source_name: str, hf_id: str, exc: Exception) -> SchemaProbeReport:
    msg = str(exc)
    lower = msg.lower()
    is_gated = any(k in lower for k in ["gated", "401", "403", "unauthorized", "access", "token"])
    return SchemaProbeReport(
        source_name=source_name,
        hf_id=hf_id,
        status="gated" if is_gated else "error",
        error=msg,
    )


class BaseSourceAdapter(ABC):
    """Contract shared by all Athena Lite dataset adapters."""

    source_name: str = ""
    required_any_keys: list[tuple[str, ...]] = []  # each tuple: at least one key must exist

    def __init__(self, cfg: dict[str, Any], seed: int = 42, token: Optional[str] = None):
        self.cfg = cfg
        self.hf_id: str = cfg["hf_id"]
        self.origin_type: str = cfg["origin_type"]
        self.license_tier: str = cfg["license_tier"]
        self.license_note: str = cfg.get("license_note", "")
        self.domain: str = cfg["domain"]
        self.target_count: int = int(cfg.get("target_count", 1000))
        self.split: str = cfg.get("split", "train")
        self.seed = seed
        self.token = token or None
        self.probe_report: Optional[SchemaProbeReport] = None

    def _open_stream(self, split: Optional[str] = None) -> tuple[str, Any]:
        if load_dataset is None:
            raise ImportError("datasets library is not installed.")
        preferred = split or self.split
        candidates = [preferred, "train", "validation", "rest", "default"]
        seen: set[str] = set()
        last_err: Optional[Exception] = None
        for sp in candidates:
            if not sp or sp in seen:
                continue
            seen.add(sp)
            try:
                ds = load_dataset(
                    self.hf_id,
                    split=sp,
                    streaming=True,
                    token=self.token,
                )
                return sp, ds
            except Exception as exc:
                last_err = exc
                msg = str(exc).lower()
                if any(k in msg for k in ["gated", "401", "403", "unauthorized"]):
                    raise GatedOrUnavailableError(f"{self.hf_id} requires HF auth/access: {exc}") from exc
                if "doesn't exist" in msg or "not found" in msg or "bad split" in msg or "unknown split" in msg:
                    continue
        # Fallback: load without split and pick first available non-test split
        try:
            ds_dict = load_dataset(self.hf_id, streaming=True, token=self.token)
            if hasattr(ds_dict, "keys"):
                keys = list(ds_dict.keys())
                non_test = [k for k in keys if "test" not in k.lower()]
                chosen = non_test[0] if non_test else keys[0]
                return chosen, ds_dict[chosen]
            return "default", ds_dict
        except Exception as exc:
            raise GatedOrUnavailableError(f"Could not stream {self.hf_id}: {last_err or exc}") from exc

    def probe_schema(self, max_rows: int = 3) -> SchemaProbeReport:
        """Stream up to `max_rows` rows, print schema/keys/license note, and validate contract."""
        hf_license = self.license_note
        if dataset_info is not None:
            try:
                info = dataset_info(self.hf_id, token=self.token)
                card = getattr(info, "card_data", None) or {}
                if isinstance(card, dict) and card.get("license"):
                    hf_license = f"{card['license']} ({self.license_note})"
                elif getattr(card, "license", None):
                    hf_license = f"{card.license} ({self.license_note})"
            except Exception:
                pass

        try:
            chosen_split, ds = self._open_stream()
            rows: list[dict[str, Any]] = []
            for idx, row in enumerate(ds):
                if idx >= max_rows:
                    break
                rows.append(dict(row))
        except Exception as exc:
            report = make_probe_error_report(self.source_name, self.hf_id, exc)
            report.license_note = hf_license
            self.probe_report = report
            return report

        if not rows:
            report = SchemaProbeReport(
                source_name=self.source_name,
                hf_id=self.hf_id,
                status="error",
                splits=[chosen_split],
                license_note=hf_license,
                error="Dataset stream yielded 0 rows.",
            )
            self.probe_report = report
            return report

        columns = sorted(rows[0].keys())
        field_types = {k: type(rows[0][k]).__name__ for k in columns}
        nested_keys: dict[str, list[str]] = {}
        for k in columns:
            v = rows[0][k]
            if isinstance(v, dict):
                nested_keys[k] = sorted(v.keys())[:25]
            elif isinstance(v, str) and v.strip().startswith("{") and len(v) < 200_000:
                try:
                    parsed = json.loads(v)
                    if isinstance(parsed, dict):
                        nested_keys[k] = sorted(parsed.keys())[:25]
                except Exception:
                    pass

        # Validate required contract fields
        col_set = set(columns)
        for key_group in self.required_any_keys:
            if not col_set.intersection(key_group):
                report = SchemaProbeReport(
                    source_name=self.source_name,
                    hf_id=self.hf_id,
                    status="error",
                    splits=[chosen_split],
                    columns=columns,
                    field_types=field_types,
                    nested_keys=nested_keys,
                    license_note=hf_license,
                    error=f"Schema contract violation: missing any of {key_group} in columns {columns}",
                )
                self.probe_report = report
                raise SchemaContractError(report.error)

        previews = [{k: _summarize_value(r.get(k)) for k in columns[:12]} for r in rows[:3]]
        report = SchemaProbeReport(
            source_name=self.source_name,
            hf_id=self.hf_id,
            status="ok",
            splits=[chosen_split],
            columns=columns,
            field_types=field_types,
            nested_keys=nested_keys,
            license_note=hf_license,
            sample_preview=previews,
        )
        self.probe_report = report
        print(
            f"[SCHEMA PROBE] {self.source_name} ({self.hf_id}) split={chosen_split} "
            f"cols={columns} license={hf_license}"
        )
        if nested_keys:
            print(f"  nested_keys={nested_keys}")
        return report

    def make_id(self, source_item_id: str) -> str:
        return make_sample_id(self.source_name, source_item_id)

    @abstractmethod
    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        """Yield `(row_idx, CanonicalRecord)` tuples. Every skipped/rejected row is logged or yielded with bucket."""
