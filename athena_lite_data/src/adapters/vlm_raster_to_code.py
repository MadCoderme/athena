"""Free VLM Raster-to-Code adapter with closed-loop Takumi rendering, SSIM verification,
and 1-shot visual self-repair.

Supports:
  - Kaggle local open VLMs (`Qwen/Qwen2.5-VL-7B-Instruct`, `Qwen/Qwen3-VL-8B-Instruct`, optional 4-bit)
  - OpenAI/Gemini-compatible free API endpoints (pure stdlib `urllib.request`, zero extra deps)
  - `MockVLMBackend` for deterministic unit tests

Strict quality & provenance guardrails:
  - Enforces SPDX license allowlist (permissive CC0/CC-BY/CC-BY-SA/MIT/Apache-2.0; optional NC; rejects ND & ARR)
  - Tags every emitted record `origin_type = "vlm_distilled_from_human"` (never disguised as `human_authored`)
  - Persists resumable per-sample JSON cache under `<workdir>/cache/vlm_raster_to_code/<sample_id>.json`
  - Runs 1-shot visual self-repair with `[Target Design, Takumi Pass-1 Render]` when Pass 1 fails or `SSIM < 0.78`
  - Copies the original human raster to `<workdir>/previews/vlm_raster_to_code/<sample_id>_source.png` for Gate A/C review
"""

from __future__ import annotations

import base64
import json
import mimetypes
import os
import shutil
import tempfile
import time
import urllib.error
import urllib.request
from abc import ABC, abstractmethod
from pathlib import Path
from typing import Any, Callable, Iterator, Optional

from PIL import Image

from ...tools.behance_cc_fetch import classify_spdx_license
from ..canonicalize import canonicalize_html, canonicalize_svg
from ..compile_and_verify import TakumiWorkerClient
from ..progress import log
from ..schema import (
    AuditLogger,
    Bucket,
    CanonicalRecord,
    OriginType,
    ReasonCode,
    make_sample_id,
)
from .base import BaseSourceAdapter, SchemaProbeReport, extract_first_html_or_svg
from .web_section_extractor import compute_ssim_parity

DEFAULT_GEMINI_OPENAI_BASE = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
DEFAULT_API_MODEL = "gemini-2.5-flash"
DEFAULT_LOCAL_MODEL = "Qwen/Qwen2.5-VL-7B-Instruct"


def compute_target_canvas(src_w: int, src_h: int) -> tuple[int, int]:
    """Compute aspect-ratio-preserving artboard `(width, height)` rounded to nearest 8px.

    - Scales so `max(w, h) <= 1024`
    - Portrait/mobile/poster width clamped to `[360, 1024]`, landscape width clamped to `[480, 1024]`
    - Height clamped to `[300, 1200]`
    """
    if src_w <= 0 or src_h <= 0:
        return (960, 640)
    scale = min(1.0, 1024.0 / float(max(src_w, src_h)))
    w = src_w * scale
    h = src_h * scale
    min_w = 360.0 if src_h > src_w else 480.0
    if w < min_w:
        factor = min_w / max(w, 1.0)
        w *= factor
        h *= factor
    if w > 1024.0:
        factor = 1024.0 / w
        w *= factor
        h *= factor
    if h < 300.0:
        factor = 300.0 / max(h, 1.0)
        h *= factor
        w = min(1024.0, w * factor)
    if h > 1200.0:
        factor = 1200.0 / h
        h *= factor
        w = max(min_w, w * factor)
    rw = max(360, min(1024, int(round(w / 8.0)) * 8))
    rh = max(300, min(1200, int(round(h / 8.0)) * 8))
    return (rw, rh)


def _normalize_tags(raw_tags: Any) -> list[str]:
    if isinstance(raw_tags, str):
        return [t.strip() for t in raw_tags.split(",") if t.strip()][:12]
    if isinstance(raw_tags, list):
        return [str(t).strip() for t in raw_tags if str(t).strip()][:12]
    return []


def build_training_prompt(
    width: int,
    height: int,
    title: str = "",
    category: str = "",
    description: str = "",
    alt_text: str = "",
    tags: Optional[list[str]] = None,
) -> str:
    """Build a grounded training prompt from collected design metadata."""
    clean_title = title.strip()
    clean_desc = description.strip()
    clean_alt = alt_text.strip()
    tag_list = _normalize_tags(tags or [])
    head = (
        f"Create a {category} design titled '{clean_title}' at {width}x{height}px."
        if clean_title
        else f"Create a {category} graphic/UI design at {width}x{height}px."
    )
    extras: list[str] = []
    if clean_desc:
        extras.append(clean_desc)
    elif clean_alt and clean_alt.lower() != clean_title.lower():
        extras.append(clean_alt)
    if tag_list:
        extras.append("Style & elements: " + ", ".join(tag_list) + ".")
    return " ".join([head, *extras]).strip()


def build_initial_prompt(
    width: int,
    height: int,
    title: str = "",
    category: str = "",
    description: str = "",
    alt_text: str = "",
    tags: Optional[list[str]] = None,
) -> str:
    ctx_parts = []
    if title:
        ctx_parts.append(f"Title: {title}")
    if category:
        ctx_parts.append(f"Category: {category}")
    if description:
        ctx_parts.append(f"Description: {description}")
    elif alt_text and alt_text.lower() != title.lower():
        ctx_parts.append(f"Alt text: {alt_text}")
    tag_list = _normalize_tags(tags or [])
    if tag_list:
        ctx_parts.append("Tags: " + ", ".join(tag_list))
    ctx_line = ("Context:\n- " + "\n- ".join(ctx_parts) + "\n") if ctx_parts else ""
    return (
        f"You are an expert front-end UI and graphic designer.\n"
        f"{ctx_line}"
        f"Recreate the attached human design faithfully as clean, self-contained, editable HTML + Tailwind CSS "
        f"at exact artboard dimensions {width}x{height}px.\n\n"
        f"Strict Takumi rendering rules:\n"
        f"- Root container must have exact explicit size (`w-[{width}px] h-[{height}px]`) and an explicit background color/gradient.\n"
        f"- Use standard Tailwind utility classes, clean flexbox/grid layout, rounded corners, borders, and accurate typography scale.\n"
        f"- Use pinned offline OFL font families where appropriate: Inter, Space Grotesk, Plus Jakarta Sans, Playfair Display, Instrument Serif, Syne, JetBrains Mono.\n"
        f"- Use crisp inline `<svg>` with explicit pixel `width` and `height` for icons, logos, or simple geometric shapes.\n"
        f"- DO NOT include `<script>`, external URLs (`http://`/`https://`), CDN imports, or base64 `data:image/` blobs.\n"
        f"- Return ONLY a single ```html ... ``` fenced code block."
    )


def build_repair_prompt(width: int, height: int, prev_code: str, feedback: str, has_render_image: bool) -> str:
    img_note = (
        "Image 1 is the target human design. Image 2 is your previous code rendered by Takumi.\n"
        if has_render_image
        else "Image 1 is the target human design. Your previous code failed to render in Takumi.\n"
    )
    return (
        f"{img_note}"
        f"Fix the HTML + Tailwind CSS so the Takumi render at {width}x{height}px matches Image 1 as closely as possible.\n\n"
        f"Feedback:\n{feedback}\n\n"
        f"Check carefully:\n"
        f"- Root background color, contrast, and full {width}x{height}px coverage.\n"
        f"- Exact proportions, alignment, padding, card/button colors, border radii, and font sizes.\n"
        f"- No `<script>`, no external URLs, no base64 images, explicit `width`/`height` on inline `<svg>`.\n\n"
        f"Previous code:\n```html\n{prev_code[:12000]}\n```\n\n"
        f"Return ONLY the complete corrected ```html ... ``` fenced code block."
    )


def _image_to_data_url(path: Path) -> str:
    mime = mimetypes.guess_type(str(path))[0] or "image/png"
    b64 = base64.b64encode(path.read_bytes()).decode("ascii")
    return f"data:{mime};base64,{b64}"


def _atomic_write_json(path: Path, data: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    tmp.replace(path)


# ---------------------------------------------------------------------------
# Pluggable Free VLM Backends
# ---------------------------------------------------------------------------

class BaseVLMBackend(ABC):
    backend_name: str = "base"
    model_id: str = ""

    @abstractmethod
    def generate_initial(self, image_path: Path, prompt: str, width: int, height: int) -> str:
        """Convert a target design raster image into HTML+Tailwind (or SVG)."""

    @abstractmethod
    def generate_repair(
        self,
        target_image_path: Path,
        rendered_image_path: Optional[Path],
        prev_code: str,
        feedback: str,
        width: int,
        height: int,
    ) -> str:
        """Run 1-shot visual self-repair comparing target vs current Takumi render."""


class MockVLMBackend(BaseVLMBackend):
    """Deterministic scripted/callable backend for unit tests."""

    backend_name = "mock"

    def __init__(
        self,
        initial_response: str | Callable[..., str] = "",
        repair_response: str | Callable[..., str] = "",
        model_id: str = "mock-vlm",
    ):
        self.model_id = model_id
        self._initial = initial_response
        self._repair = repair_response
        self.calls: list[dict[str, Any]] = []

    def generate_initial(self, image_path: Path, prompt: str, width: int, height: int) -> str:
        self.calls.append(
            {
                "kind": "initial",
                "image_path": str(image_path),
                "prompt": prompt,
                "width": width,
                "height": height,
            }
        )
        if callable(self._initial):
            return str(self._initial(image_path=image_path, prompt=prompt, width=width, height=height))
        return str(self._initial)

    def generate_repair(
        self,
        target_image_path: Path,
        rendered_image_path: Optional[Path],
        prev_code: str,
        feedback: str,
        width: int,
        height: int,
    ) -> str:
        self.calls.append(
            {
                "kind": "repair",
                "target_image_path": str(target_image_path),
                "rendered_image_path": str(rendered_image_path) if rendered_image_path else None,
                "prev_code": prev_code,
                "feedback": feedback,
                "width": width,
                "height": height,
            }
        )
        if callable(self._repair):
            return str(
                self._repair(
                    target_image_path=target_image_path,
                    rendered_image_path=rendered_image_path,
                    prev_code=prev_code,
                    feedback=feedback,
                    width=width,
                    height=height,
                )
            )
        return str(self._repair)


class OpenAICompatibleVLMBackend(BaseVLMBackend):
    """Pure-stdlib OpenAI/Gemini-compatible vision chat completions client."""

    backend_name = "api"

    def __init__(
        self,
        api_base: Optional[str] = None,
        api_key: Optional[str] = None,
        model_id: Optional[str] = None,
        max_new_tokens: int = 2400,
        timeout: int = 90,
        max_retries: int = 4,
    ):
        self.api_base = (api_base or os.environ.get("VLM_API_BASE") or DEFAULT_GEMINI_OPENAI_BASE).strip()
        self.api_key = (
            api_key
            or os.environ.get("VLM_API_KEY")
            or os.environ.get("GEMINI_API_KEY")
            or os.environ.get("OPENAI_API_KEY")
            or ""
        ).strip()
        self.model_id = (model_id or os.environ.get("VLM_API_MODEL") or DEFAULT_API_MODEL).strip()
        self.max_new_tokens = int(max_new_tokens)
        self.timeout = int(timeout)
        self.max_retries = int(max_retries)
        if not self.api_key:
            raise ValueError(
                "OpenAICompatibleVLMBackend requires VLM_API_KEY (or GEMINI_API_KEY / OPENAI_API_KEY) env var."
            )

    def _call(self, content: list[dict[str, Any]]) -> str:
        payload = {
            "model": self.model_id,
            "messages": [{"role": "user", "content": content}],
            "temperature": 0.1,
            "max_tokens": self.max_new_tokens,
        }
        body = json.dumps(payload).encode("utf-8")
        headers = {
            "Content-Type": "application/json",
            "Authorization": f"Bearer {self.api_key}",
        }
        last_err: Optional[Exception] = None
        for attempt in range(1, self.max_retries + 1):
            req = urllib.request.Request(self.api_base, data=body, headers=headers, method="POST")
            try:
                with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                choices = data.get("choices") or []
                if not choices:
                    raise RuntimeError(f"Empty choices in VLM API response: {str(data)[:240]}")
                msg = choices[0].get("message") or {}
                out = msg.get("content", "")
                if isinstance(out, list):
                    return "\n".join(str(part.get("text", "")) for part in out if isinstance(part, dict))
                return str(out)
            except urllib.error.HTTPError as exc:
                last_err = exc
                if exc.code in {429, 500, 502, 503} and attempt < self.max_retries:
                    time.sleep(2.0 ** attempt)
                    continue
                err_body = ""
                try:
                    err_body = exc.read().decode("utf-8", errors="ignore")[:300]
                except Exception:
                    pass
                raise RuntimeError(f"VLM API HTTP {exc.code}: {err_body}") from exc
            except Exception as exc:
                last_err = exc
                if attempt < self.max_retries:
                    time.sleep(2.0 ** attempt)
                    continue
                raise RuntimeError(f"VLM API request failed: {exc}") from exc
        raise RuntimeError(f"VLM API request failed after {self.max_retries} attempts: {last_err}")

    def generate_initial(self, image_path: Path, prompt: str, width: int, height: int) -> str:
        content = [
            {"type": "image_url", "image_url": {"url": _image_to_data_url(image_path)}},
            {"type": "text", "text": prompt},
        ]
        return self._call(content)

    def generate_repair(
        self,
        target_image_path: Path,
        rendered_image_path: Optional[Path],
        prev_code: str,
        feedback: str,
        width: int,
        height: int,
    ) -> str:
        prompt = build_repair_prompt(width, height, prev_code, feedback, has_render_image=rendered_image_path is not None)
        content: list[dict[str, Any]] = [
            {"type": "image_url", "image_url": {"url": _image_to_data_url(target_image_path)}},
        ]
        if rendered_image_path is not None and rendered_image_path.exists():
            content.append({"type": "image_url", "image_url": {"url": _image_to_data_url(rendered_image_path)}})
        content.append({"type": "text", "text": prompt})
        return self._call(content)


class LocalTransformersVLMBackend(BaseVLMBackend):
    """Kaggle-ready local Hugging Face Transformers VLM backend (Qwen2.5-VL / Qwen3-VL).

    All heavy ML imports (`torch`, `transformers`, `bitsandbytes`) happen lazily in `_load()`.
    """

    backend_name = "local"

    def __init__(
        self,
        model_id: str = DEFAULT_LOCAL_MODEL,
        load_in_4bit: bool = True,
        max_new_tokens: int = 2400,
    ):
        self.model_id = model_id
        self.load_in_4bit = bool(load_in_4bit)
        self.max_new_tokens = int(max_new_tokens)
        self._processor: Any = None
        self._model: Any = None

    def _load(self) -> None:
        if self._model is not None and self._processor is not None:
            return
        import torch  # noqa: PLC0415
        import transformers  # noqa: PLC0415

        log(f"[vlm_local] Loading {self.model_id} (load_in_4bit={self.load_in_4bit})...")
        self._processor = transformers.AutoProcessor.from_pretrained(self.model_id)
        kwargs: dict[str, Any] = {
            "device_map": "auto",
            "torch_dtype": torch.float16,
        }
        if self.load_in_4bit:
            try:
                kwargs["quantization_config"] = transformers.BitsAndBytesConfig(
                    load_in_4bit=True,
                    bnb_4bit_compute_dtype=torch.float16,
                    bnb_4bit_quant_type="nf4",
                )
            except Exception as exc:
                log(f"[vlm_local] 4-bit BitsAndBytes unavailable ({exc}); falling back to FP16.")

        model_cls = getattr(transformers, "AutoModelForImageTextToText", None)
        try:
            if model_cls is not None:
                self._model = model_cls.from_pretrained(self.model_id, **kwargs)
            else:
                raise AttributeError("AutoModelForImageTextToText not available")
        except Exception:
            fallback_cls = getattr(transformers, "Qwen2_5_VLForConditionalGeneration", None)
            if fallback_cls is None:
                raise
            self._model = fallback_cls.from_pretrained(self.model_id, **kwargs)
        self._model.eval()

    def _run_chat(self, images: list[Image.Image], text: str) -> str:
        self._load()
        import torch  # noqa: PLC0415

        content: list[dict[str, Any]] = [{"type": "image", "image": im} for im in images]
        content.append({"type": "text", "text": text})
        messages = [{"role": "user", "content": content}]

        prompt_text = self._processor.apply_chat_template(
            messages, tokenize=False, add_generation_prompt=True
        )
        inputs = self._processor(
            text=[prompt_text],
            images=images,
            padding=True,
            return_tensors="pt",
        )
        device = next(self._model.parameters()).device
        inputs = {k: (v.to(device) if hasattr(v, "to") else v) for k, v in inputs.items()}
        with torch.no_grad():
            generated_ids = self._model.generate(
                **inputs,
                max_new_tokens=self.max_new_tokens,
                do_sample=False,
            )
        prompt_len = inputs["input_ids"].shape[1]
        trimmed = generated_ids[:, prompt_len:]
        out = self._processor.batch_decode(trimmed, skip_special_tokens=True)
        return str(out[0]) if out else ""

    def generate_initial(self, image_path: Path, prompt: str, width: int, height: int) -> str:
        with Image.open(image_path) as im:
            rgb = im.convert("RGB")
        return self._run_chat([rgb], prompt)

    def generate_repair(
        self,
        target_image_path: Path,
        rendered_image_path: Optional[Path],
        prev_code: str,
        feedback: str,
        width: int,
        height: int,
    ) -> str:
        images: list[Image.Image] = []
        with Image.open(target_image_path) as im:
            images.append(im.convert("RGB"))
        has_render = rendered_image_path is not None and rendered_image_path.exists()
        if has_render and rendered_image_path is not None:
            with Image.open(rendered_image_path) as im:
                images.append(im.convert("RGB"))
        prompt = build_repair_prompt(width, height, prev_code, feedback, has_render_image=has_render)
        return self._run_chat(images, prompt)


def build_vlm_backend(
    cfg: dict[str, Any],
    backend_override: Optional[str] = None,
    model_override: Optional[str] = None,
) -> BaseVLMBackend:
    """Resolve and instantiate the configured VLM backend (`auto` | `local` | `api`)."""
    choice = (backend_override or cfg.get("backend") or "auto").strip().lower()
    api_base_env = str(cfg.get("api_base_env") or "VLM_API_BASE")
    api_key_env = str(cfg.get("api_key_env") or "VLM_API_KEY")
    api_model_env = str(cfg.get("api_model_env") or "VLM_API_MODEL")
    default_api_model = str(cfg.get("default_api_model") or DEFAULT_API_MODEL)
    local_model_id = str(cfg.get("local_model_id") or DEFAULT_LOCAL_MODEL)
    max_new_tokens = int(cfg.get("max_new_tokens", 2400))
    load_in_4bit = bool(cfg.get("load_in_4bit", True))

    api_key = os.environ.get(api_key_env) or os.environ.get("GEMINI_API_KEY") or os.environ.get("OPENAI_API_KEY")
    if choice == "auto":
        choice = "api" if api_key else "local"

    if choice == "api":
        return OpenAICompatibleVLMBackend(
            api_base=os.environ.get(api_base_env) or DEFAULT_GEMINI_OPENAI_BASE,
            api_key=api_key,
            model_id=model_override or os.environ.get(api_model_env) or default_api_model,
            max_new_tokens=max_new_tokens,
        )
    if choice == "local":
        return LocalTransformersVLMBackend(
            model_id=model_override or local_model_id,
            load_in_4bit=load_in_4bit,
            max_new_tokens=max_new_tokens,
        )
    raise ValueError(f"Unsupported VLM backend '{choice}'. Expected 'auto', 'local', or 'api'.")


# ---------------------------------------------------------------------------
# Closed-Loop Adapter
# ---------------------------------------------------------------------------

class VLMRasterToCodeAdapter(BaseSourceAdapter):
    """Converts verified Creative Commons human design rasters into Takumi-verified HTML+Tailwind/SVG."""

    source_name = "vlm_raster_to_code"
    required_any_keys = [("image_path", "image_url"), ("license_spdx",)]

    def __init__(
        self,
        cfg: dict[str, Any],
        seed: int = 42,
        token: Optional[str] = None,
        manifest_path: Optional[str | Path] = None,
        workdir: Optional[Path] = None,
        backend: Optional[BaseVLMBackend] = None,
        backend_override: Optional[str] = None,
        model_override: Optional[str] = None,
        enable_self_repair: Optional[bool] = None,
        repair_if_ssim_below: Optional[float] = None,
        min_ssim: Optional[float] = None,
        include_nc: bool = False,
        include_private_ref: Optional[bool] = None,
        worker: Optional[TakumiWorkerClient] = None,
    ):
        super().__init__(cfg, seed=seed, token=token)
        self.origin_type = OriginType.VLM_DISTILLED_FROM_HUMAN.value
        self.manifest_path = Path(manifest_path or cfg.get("manifest_path") or "work/raster_pool/manifest_ready.jsonl")
        self.workdir = Path(workdir) if workdir else Path("work")
        self._backend = backend
        self.backend_override = backend_override
        self.model_override = model_override
        self.enable_self_repair = (
            bool(cfg.get("enable_self_repair", True))
            if enable_self_repair is None
            else bool(enable_self_repair)
        )
        self.repair_if_ssim_below = float(
            cfg.get("repair_if_ssim_below", 0.78)
            if repair_if_ssim_below is None
            else repair_if_ssim_below
        )
        self.min_ssim = float(cfg.get("min_ssim", 0.72) if min_ssim is None else min_ssim)
        self.include_nc = bool(include_nc)
        self.include_private_ref = (
            bool(cfg.get("include_private_ref", False))
            if include_private_ref is None
            else bool(include_private_ref)
        )
        self._external_worker = worker

    def _get_backend(self) -> BaseVLMBackend:
        if self._backend is None:
            self._backend = build_vlm_backend(
                self.cfg,
                backend_override=self.backend_override,
                model_override=self.model_override,
            )
        return self._backend

    def _read_manifest_rows(self) -> list[dict[str, Any]]:
        rows: list[dict[str, Any]] = []
        for line in self.manifest_path.read_text(encoding="utf-8", errors="ignore").splitlines():
            s = line.strip()
            if not s:
                continue
            rows.append(json.loads(s))
        return rows

    def probe_schema(self, max_rows: int = 3) -> SchemaProbeReport:
        if not self.manifest_path.exists():
            rep = SchemaProbeReport(
                source_name=self.source_name,
                hf_id=str(self.manifest_path),
                status="error",
                license_note=self.license_note,
                error=f"Manifest JSONL not found: {self.manifest_path}",
            )
            self.probe_report = rep
            return rep

        try:
            all_rows = self._read_manifest_rows()
        except Exception as exc:
            rep = SchemaProbeReport(
                source_name=self.source_name,
                hf_id=str(self.manifest_path),
                status="error",
                license_note=self.license_note,
                error=f"Failed to parse manifest JSONL: {exc}",
            )
            self.probe_report = rep
            return rep

        if not all_rows:
            rep = SchemaProbeReport(
                source_name=self.source_name,
                hf_id=str(self.manifest_path),
                status="error",
                license_note=self.license_note,
                error=f"Manifest JSONL is empty: {self.manifest_path}",
            )
            self.probe_report = rep
            return rep

        sample = all_rows[:max_rows]
        cols = sorted({k for r in sample for k in r.keys()})
        missing: list[str] = []
        for group in self.required_any_keys:
            if not any(k in cols for k in group):
                missing.append("/".join(group))
        if missing:
            rep = SchemaProbeReport(
                source_name=self.source_name,
                hf_id=str(self.manifest_path),
                status="error",
                columns=cols,
                license_note=self.license_note,
                error=f"Missing required manifest fields: {missing}",
            )
            self.probe_report = rep
            return rep

        rep = SchemaProbeReport(
            source_name=self.source_name,
            hf_id=str(self.manifest_path),
            status="ok",
            splits=["manifest"],
            columns=cols,
            field_types={k: type(sample[0].get(k)).__name__ for k in cols},
            license_note=self.license_note,
            sample_preview=[
                {k: (str(v)[:100] if v is not None else None) for k, v in r.items()} for r in sample
            ],
        )
        self.probe_report = rep
        return rep

    def _render_candidate(
        self,
        worker: TakumiWorkerClient,
        raw_response: str,
        width: int,
        height: int,
        source_png: Path,
        out_png: Path,
    ) -> tuple[bool, str, str, float, str]:
        """Extract HTML/SVG, canonicalize, render via Takumi, and compute SSIM against source raster.

        Returns `(ok, code_format, canonical_code, ssim, error_msg)`.
        """
        extracted = extract_first_html_or_svg(raw_response)
        if not extracted:
            return (False, "html_tailwind", "", -1.0, "No HTML or SVG code block found in VLM response")
        code_format, raw_code = extracted
        if code_format == "svg":
            canon = canonicalize_svg(raw_code, svgo_fn=worker.svgo)
        else:
            canon = canonicalize_html(raw_code, width=width, height=height)
        resp = worker.render(
            html=canon.code,
            width=width,
            height=height,
            output_png_path=out_png,
            want_paint_tree=False,
            asset_root=self.workdir / "assets",
            auto_height=False,
        )
        if not resp.get("ok") or not out_png.exists():
            return (False, code_format, canon.code, -1.0, str(resp.get("error") or "Takumi render failed"))
        ssim = compute_ssim_parity(source_png, out_png)
        return (True, code_format, canon.code, ssim, "")

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        limit = max_samples if max_samples is not None else self.target_count
        rows = self._read_manifest_rows()
        cache_dir = self.workdir / "cache" / self.source_name
        previews_dir = self.workdir / "previews" / self.source_name
        cache_dir.mkdir(parents=True, exist_ok=True)
        previews_dir.mkdir(parents=True, exist_ok=True)

        owns_worker = self._external_worker is None
        worker = self._external_worker or TakumiWorkerClient()
        emitted = 0

        try:
            with tempfile.TemporaryDirectory(prefix="athena_vlm_") as tmp_dir_str:
                tmp_dir = Path(tmp_dir_str)
                for row_idx, row in enumerate(rows):
                    if row_idx < skip_rows:
                        continue
                    if emitted >= limit:
                        break

                    item_id = str(row.get("id") or f"raster_{row_idx:05d}")
                    sample_id = make_sample_id(self.source_name, item_id)
                    raw_license = str(row.get("license_spdx") or "")
                    source_url = str(row.get("source_url") or "")
                    author = str(row.get("author") or "")
                    title = str(row.get("title") or "").strip()
                    alt_text = str(row.get("alt_text") or "").strip()
                    description = str(row.get("description") or "").strip()
                    tags = _normalize_tags(row.get("tags") or [])
                    category = str(row.get("category") or "behance_cc").strip()
                    domain = str(row.get("domain") or self.domain or "ui_web").strip()

                    allowed, license_tier, norm_spdx = classify_spdx_license(
                        raw_license,
                        include_nc=self.include_nc,
                        include_private_ref=self.include_private_ref,
                    )
                    if not allowed:
                        if audit:
                            audit.log(
                                sample_id,
                                self.source_name,
                                Bucket.QUARANTINED_HYGIENE,
                                ReasonCode.LICENSE_NOT_PERMISSIVE,
                                "ingest",
                                {"license_spdx": raw_license, "source_url": source_url},
                            )
                        continue

                    img_path_str = str(row.get("image_path") or "").strip()
                    img_rel_str = str(row.get("image_rel_path") or "").strip()
                    src_img_path: Optional[Path] = None
                    candidates: list[Path] = []
                    if img_path_str:
                        p_raw = Path(img_path_str)
                        candidates.append(p_raw)
                        if not p_raw.is_absolute():
                            candidates.append(self.manifest_path.parent / p_raw)
                    if img_rel_str:
                        candidates.append(self.manifest_path.parent / img_rel_str)
                    for cand in candidates:
                        if cand.exists() and cand.is_file():
                            src_img_path = cand
                            break
                    if src_img_path is None:
                        if audit:
                            audit.log(
                                sample_id,
                                self.source_name,
                                Bucket.QUARANTINED_HYGIENE,
                                ReasonCode.SCHEMA_SKIP,
                                "ingest",
                                {"error": f"Missing local image_path: {img_path_str or img_rel_str}"},
                            )
                        continue

                    # Copy source raster into workdir previews so Gate A/C HTML embeds it cleanly
                    source_copy = previews_dir / f"{sample_id}_source.png"
                    if not source_copy.exists():
                        with Image.open(src_img_path) as im:
                            im.convert("RGB").save(source_copy, format="PNG")
                            src_w, src_h = im.size
                    else:
                        with Image.open(source_copy) as im:
                            src_w, src_h = im.size

                    target_w, target_h = compute_target_canvas(src_w, src_h)
                    cache_file = cache_dir / f"{sample_id}.json"

                    if cache_file.exists():
                        cached = json.loads(cache_file.read_text(encoding="utf-8"))
                    else:
                        backend = self._get_backend()
                        init_prompt = build_initial_prompt(
                            target_w,
                            target_h,
                            title=title,
                            category=category,
                            description=description,
                            alt_text=alt_text,
                            tags=tags,
                        )
                        pass1_raw = backend.generate_initial(source_copy, init_prompt, target_w, target_h)
                        p1_png = tmp_dir / f"{sample_id}_p1.png"
                        p1_ok, p1_fmt, p1_code, p1_ssim, p1_err = self._render_candidate(
                            worker, pass1_raw, target_w, target_h, source_copy, p1_png
                        )

                        repaired = False
                        p2_ssim = -1.0
                        best_ok, best_fmt, best_code, best_ssim, best_err = p1_ok, p1_fmt, p1_code, p1_ssim, p1_err

                        should_repair = self.enable_self_repair and (
                            (not p1_ok) or (p1_ssim < self.repair_if_ssim_below)
                        )
                        if should_repair:
                            repaired = True
                            feedback = (
                                f"Pass 1 compiled with SSIM={p1_ssim:.4f} (target >= {self.repair_if_ssim_below:.2f})."
                                if p1_ok
                                else f"Pass 1 failed to render in Takumi: {p1_err}"
                            )
                            pass2_raw = backend.generate_repair(
                                target_image_path=source_copy,
                                rendered_image_path=(p1_png if p1_ok and p1_png.exists() else None),
                                prev_code=(p1_code or pass1_raw),
                                feedback=feedback,
                                width=target_w,
                                height=target_h,
                            )
                            p2_png = tmp_dir / f"{sample_id}_p2.png"
                            p2_ok, p2_fmt, p2_code, p2_ssim, p2_err = self._render_candidate(
                                worker, pass2_raw, target_w, target_h, source_copy, p2_png
                            )
                            # Keep best candidate (prefer compiled, then higher SSIM)
                            if (p2_ok and not best_ok) or (p2_ok and best_ok and p2_ssim >= best_ssim):
                                best_ok, best_fmt, best_code, best_ssim, best_err = (
                                    p2_ok,
                                    p2_fmt,
                                    p2_code,
                                    p2_ssim,
                                    p2_err,
                                )

                        cached = {
                            "sample_id": sample_id,
                            "item_id": item_id,
                            "code_format": best_fmt,
                            "canonical_code": best_code,
                            "width": target_w,
                            "height": target_h,
                            "vlm_backend": backend.backend_name,
                            "vlm_model": backend.model_id,
                            "pass1_ok": p1_ok,
                            "pass1_ssim": round(float(p1_ssim), 4),
                            "pass2_ssim": round(float(p2_ssim), 4),
                            "best_ok": best_ok,
                            "best_ssim": round(float(best_ssim), 4),
                            "best_error": best_err,
                            "repaired": repaired,
                        }
                        _atomic_write_json(cache_file, cached)

                    source_rel = str(source_copy.relative_to(self.workdir))
                    prompt_text = build_training_prompt(
                        target_w,
                        target_h,
                        title=title,
                        category=category,
                        description=description,
                        alt_text=alt_text,
                        tags=tags,
                    )
                    raw_meta = {
                        "source_raster_path": source_rel,
                        "source_url": source_url,
                        "author": author,
                        "license_spdx": norm_spdx,
                        "source_title": title,
                        "source_alt_text": alt_text,
                        "source_description": description,
                        "source_tags": tags,
                        "vlm_backend": cached.get("vlm_backend", ""),
                        "vlm_model": cached.get("vlm_model", ""),
                        "pass1_ssim": cached.get("pass1_ssim", -1.0),
                        "pass2_ssim": cached.get("pass2_ssim", -1.0),
                        "best_ssim": cached.get("best_ssim", -1.0),
                        "repaired": bool(cached.get("repaired", False)),
                        "min_ssim": self.min_ssim,
                        "is_full_page": None,
                    }
                    rec = CanonicalRecord(
                        sample_id=sample_id,
                        source_name=self.source_name,
                        source_dataset_id=str(self.manifest_path),
                        source_item_id=item_id,
                        source_split="manifest",
                        origin_type=OriginType.VLM_DISTILLED_FROM_HUMAN.value,
                        license_tier=license_tier,
                        license_note=f"{norm_spdx} | {author} | {source_url}".strip(" |"),
                        domain=domain,
                        task_type="create",
                        prompt=prompt_text,
                        code_format=str(cached.get("code_format") or "html_tailwind"),
                        canonical_code=str(cached.get("canonical_code") or ""),
                        raw_metadata_json=json.dumps(raw_meta, ensure_ascii=False),
                        width=int(cached.get("width") or target_w),
                        height=int(cached.get("height") or target_h),
                        bucket=Bucket.ACCEPTED.value if cached.get("canonical_code") else Bucket.QUARANTINED_COMPILE_ERROR.value,
                        reason_code=ReasonCode.OK.value if cached.get("canonical_code") else ReasonCode.H1_COMPILE.value,
                    )
                    emitted += 1
                    yield row_idx, rec
        finally:
            if owns_worker:
                worker.close()
