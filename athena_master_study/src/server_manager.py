"""`llama-server` lifecycle manager for Kaggle 2x Tesla T4 (sm_75 Turing).

Responsibilities:
  1. Locate or build `llama-server` with CUDA `sm_75` (`-DGGML_CUDA=ON -DCMAKE_CUDA_ARCHITECTURES=75`).
  2. Query Hugging Face repo files dynamically via `huggingface_hub.list_repo_files()` to select
     matching quant GGUF + sibling `mmproj` GGUF files (never blind hardcoded filenames).
  3. Clean old weights in `/kaggle/tmp/models/` when switching models if free disk < 25 GB.
  4. Launch `llama-server` across both T4 GPUs (`--split-mode layer --tensor-split 1,1 -ngl 99 --no-mmap`).
  5. Wait for `/health` == 200 OK, run mandatory synthetic vision-projector smoke test
     (`"ODYSSEY"` `#E63946` on `#1D3557`), record `nvidia-smi` VRAM + `prefill_tok_s` / `decode_tok_s`.
  6. Shut down cleanly and verify VRAM is freed before switching models.
"""

from __future__ import annotations

import base64
import io
import json
import os
import shutil
import signal
import subprocess
import sys
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Optional

from PIL import Image, ImageDraw, ImageFont

try:
    from huggingface_hub import hf_hub_download, list_repo_files
except ImportError:  # pragma: no cover
    hf_hub_download = None  # type: ignore[assignment]
    list_repo_files = None  # type: ignore[assignment]


class VisionSmokeTestError(RuntimeError):
    """Raised loudly if a loaded model's `mmproj` fails the synthetic color/text test."""


def log(msg: str) -> None:
    ts = time.strftime("%H:%M:%S")
    print(f"[{ts}] {msg}", flush=True)


def make_vision_smoke_png(width: int = 384, height: int = 192) -> bytes:
    """Create crisp synthetic PNG: bold `#E63946` (red) text `"ODYSSEY"` on `#1D3557` (blue) background."""
    im = Image.new("RGB", (width, height), "#1D3557")
    draw = ImageDraw.Draw(im)
    # Try bundled bold font first, fallback to PIL default
    font_candidates = [
        Path(__file__).resolve().parents[1] / "assets" / "fonts" / "inter-latin-700-normal.woff2",
        Path("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"),
        Path("/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf"),
    ]
    font: Any = None
    for fc in font_candidates:
        if fc.exists() and fc.suffix.lower() in {".ttf", ".otf"}:
            try:
                font = ImageFont.truetype(str(fc), 56)
                break
            except Exception:
                pass
    if font is None:
        try:
            font = ImageFont.load_default(size=56)
        except Exception:
            font = ImageFont.load_default()
    text = "ODYSSEY"
    bbox = draw.textbbox((0, 0), text, font=font)
    tw, th = bbox[2] - bbox[0], bbox[3] - bbox[1]
    x = max(8, (width - tw) // 2)
    y = max(8, (height - th) // 2 - bbox[1])
    draw.text((x, y), text, fill="#E63946", font=font)
    # Thick red bottom accent bar so color perception is unmistakable even at low res
    draw.rectangle([24, height - 28, width - 24, height - 16], fill="#E63946")
    buf = io.BytesIO()
    im.save(buf, format="PNG")
    return buf.getvalue()


def select_gguf_and_mmproj(
    repo_files: list[str],
    quant_prefs: list[str],
    mmproj_prefs: list[str],
) -> tuple[str, str]:
    """Dynamically pick best single-file quant GGUF + matching `mmproj` GGUF from repo file listing."""
    ggufs = [f for f in repo_files if f.lower().endswith(".gguf")]
    mmprojs = [f for f in ggufs if "mmproj" in f.lower()]
    # Exclude sharded part-00002+ for primary matching; prefer standalone single GGUF first
    model_ggufs = [f for f in ggufs if "mmproj" not in f.lower()]
    if not model_ggufs:
        raise FileNotFoundError(f"No model .gguf files found in repo files: {repo_files[:15]}")
    if not mmprojs:
        raise FileNotFoundError(f"No mmproj .gguf files found in repo files: {repo_files[:15]}")

    def _pick(candidates: list[str], prefs: list[str], avoid: tuple[str, ...] = ()) -> str:
        # Prefer non-split single files first when possible
        singles = [c for c in candidates if "-00001-of-" not in c and "-00002-of-" not in c]
        pool = singles if singles else [c for c in candidates if "-00002-of-" not in c and "-00003-of-" not in c]
        if not pool:
            pool = candidates
        if avoid:
            non_avoid = [c for c in pool if not any(a.lower() in Path(c).name.lower() for a in avoid)]
            if non_avoid:
                pool = non_avoid
        for pref in prefs:
            matches = [c for c in pool if pref.lower() in Path(c).name.lower()]
            if matches:
                return sorted(matches)[0]
        return sorted(pool)[0]

    # Prefer F16/Q8_0 mmproj over BF16 on Turing T4 (no BF16 Tensor Cores)
    return _pick(model_ggufs, quant_prefs), _pick(mmprojs, mmproj_prefs, avoid=("bf16",))


def resolve_repo_and_files(
    model_cfg: dict[str, Any],
    token: Optional[str] = None,
) -> tuple[str, str, str]:
    """Query HF Hub dynamically (with fallback repos) to find `(repo_id, model_file, mmproj_file)`."""
    if list_repo_files is None:
        raise ImportError("huggingface_hub is required to inspect HF GGUF repositories.")
    repos = [model_cfg["hf_repo"], *(model_cfg.get("fallback_repos") or [])]
    last_err: Optional[Exception] = None
    for repo in repos:
        try:
            files = list_repo_files(repo, repo_type="model", token=token or None)
            model_file, mmproj_file = select_gguf_and_mmproj(
                files,
                list(model_cfg.get("quant_preferences") or ["Q4_K_M", "Q4_0"]),
                list(model_cfg.get("mmproj_preferences") or ["mmproj", "F16"]),
            )
            log(f"[hf_gguf] Selected repo={repo} | model={model_file} | mmproj={mmproj_file}")
            return repo, model_file, mmproj_file
        except Exception as exc:
            last_err = exc
            log(f"[hf_gguf] Repo {repo} check failed: {exc}")
    raise RuntimeError(f"Could not resolve GGUF + mmproj across repos {repos}: {last_err}")


def get_free_disk_gb(path: Path) -> float:
    path.mkdir(parents=True, exist_ok=True)
    usage = shutil.disk_usage(str(path))
    return usage.free / (1024 ** 3)


def query_nvidia_smi_vram() -> list[dict[str, Any]]:
    """Return per-GPU VRAM usage from `nvidia-smi`, or empty list if no NVIDIA GPU present."""
    if shutil.which("nvidia-smi") is None:
        return []
    try:
        out = subprocess.check_output(
            [
                "nvidia-smi",
                "--query-gpu=index,name,memory.used,memory.total",
                "--format=csv,noheader,nounits",
            ],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=10,
        )
        gpus: list[dict[str, Any]] = []
        for line in out.strip().splitlines():
            parts = [p.strip() for p in line.split(",")]
            if len(parts) >= 4:
                gpus.append(
                    {
                        "index": int(parts[0]),
                        "name": parts[1],
                        "used_mb": int(parts[2]),
                        "total_mb": int(parts[3]),
                    }
                )
        return gpus
    except Exception:
        return []


def maybe_prune_models_dir(models_dir: Path, keep_repo_slug: str, min_free_gb: float = 25.0) -> None:
    free_gb = get_free_disk_gb(models_dir)
    if free_gb >= min_free_gb:
        return
    log(f"[disk] Free disk {free_gb:.1f} GB < {min_free_gb:.1f} GB — pruning old model weights in {models_dir}")
    for child in sorted(models_dir.iterdir()):
        if child.name == keep_repo_slug:
            continue
        if child.is_dir():
            shutil.rmtree(child, ignore_errors=True)
        else:
            child.unlink(missing_ok=True)
    log(f"[disk] Free disk after prune: {get_free_disk_gb(models_dir):.1f} GB")


def download_model_pair(
    repo_id: str,
    model_file: str,
    mmproj_file: str,
    models_dir: Path,
    token: Optional[str] = None,
    min_free_disk_gb: float = 25.0,
) -> tuple[Path, Path]:
    if hf_hub_download is None:
        raise ImportError("huggingface_hub is required to download GGUF files.")
    slug = repo_id.replace("/", "__")
    maybe_prune_models_dir(models_dir, keep_repo_slug=slug, min_free_gb=min_free_disk_gb)
    local_dir = models_dir / slug
    local_dir.mkdir(parents=True, exist_ok=True)

    log(f"[download] Fetching {repo_id} :: {model_file} -> {local_dir}")
    model_path = Path(
        hf_hub_download(
            repo_id=repo_id,
            filename=model_file,
            local_dir=str(local_dir),
            token=token or None,
        )
    )
    log(f"[download] Fetching {repo_id} :: {mmproj_file} -> {local_dir}")
    mmproj_path = Path(
        hf_hub_download(
            repo_id=repo_id,
            filename=mmproj_file,
            local_dir=str(local_dir),
            token=token or None,
        )
    )
    return model_path, mmproj_path


def find_or_build_llama_server(
    build_root: Path = Path("/kaggle/tmp/llama.cpp"),
    repo_url: str = "https://github.com/ggml-org/llama.cpp.git",
    cache_env: str = "LLAMA_SERVER_BIN",
) -> Path:
    """Locate an existing CUDA `llama-server` binary or compile `llama.cpp` targeting Turing `sm_75`."""
    env_bin = os.environ.get(cache_env, "").strip()
    if env_bin and Path(env_bin).exists():
        log(f"[llama-server] Using cached binary from ${cache_env}: {env_bin}")
        return Path(env_bin)

    built_bin = build_root / "build" / "bin" / "llama-server"
    if built_bin.exists():
        log(f"[llama-server] Found existing binary: {built_bin}")
        return built_bin

    sys_bin = shutil.which("llama-server")
    if sys_bin:
        log(f"[llama-server] Found on PATH: {sys_bin}")
        return Path(sys_bin)

    log(f"[llama-server] Cloning and compiling {repo_url} for CUDA sm_75 (Turing T4)...")
    if not build_root.exists():
        build_root.parent.mkdir(parents=True, exist_ok=True)
        subprocess.check_call(["git", "clone", "--depth", "1", repo_url, str(build_root)])
    nproc = str(os.cpu_count() or 4)
    subprocess.check_call(
        [
            "cmake",
            "-B",
            "build",
            "-DGGML_CUDA=ON",
            "-DCMAKE_CUDA_ARCHITECTURES=75",
            "-DCMAKE_BUILD_TYPE=Release",
        ],
        cwd=str(build_root),
    )
    subprocess.check_call(
        ["cmake", "--build", "build", "--config", "Release", "-j", nproc, "--target", "llama-server"],
        cwd=str(build_root),
    )
    if not built_bin.exists():
        raise FileNotFoundError(f"Build succeeded but binary not found at {built_bin}")
    return built_bin


@dataclass
class ChatResult:
    content: str
    reasoning_content: str = ""
    finish_reason: str = ""
    elapsed_s: float = 0.0
    prompt_tokens: int = 0
    completion_tokens: int = 0
    reasoning_tokens: int = 0
    prefill_tok_s: float = 0.0
    decode_tok_s: float = 0.0
    raw_response: dict[str, Any] = field(default_factory=dict)


def chat_completion(
    base_url: str,
    messages: list[dict[str, Any]],
    sampling: dict[str, Any],
    timeout_s: int = 300,
    max_retries: int = 3,
) -> ChatResult:
    """Call OpenAI-compatible `llama-server` `/v1/chat/completions` and extract text + timings."""
    url = base_url.rstrip("/") + "/v1/chat/completions"
    payload: dict[str, Any] = {
        "messages": messages,
        "temperature": float(sampling.get("temperature", 0.7)),
        "top_p": float(sampling.get("top_p", 0.95)),
        "max_tokens": int(sampling.get("max_tokens", 4096)),
    }
    if "top_k" in sampling:
        payload["top_k"] = int(sampling["top_k"])
    if "repeat_penalty" in sampling:
        payload["repeat_penalty"] = float(sampling["repeat_penalty"])
    if "presence_penalty" in sampling:
        payload["presence_penalty"] = float(sampling["presence_penalty"])
    if "chat_template_kwargs" in sampling and isinstance(sampling["chat_template_kwargs"], dict):
        payload["chat_template_kwargs"] = dict(sampling["chat_template_kwargs"])
    body = json.dumps(payload).encode("utf-8")
    headers = {"Content-Type": "application/json"}

    last_err: Optional[Exception] = None
    for attempt in range(1, max_retries + 1):
        t0 = time.monotonic()
        req = urllib.request.Request(url, data=body, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=timeout_s) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            elapsed = time.monotonic() - t0
            choices = data.get("choices") or []
            if not choices:
                raise RuntimeError(f"Empty choices in llama-server response: {str(data)[:240]}")
            choice0 = choices[0]
            msg = choice0.get("message") or {}
            finish_reason = str(choice0.get("finish_reason") or "")
            content = msg.get("content") or ""
            if isinstance(content, list):
                content = "\n".join(str(p.get("text", "")) for p in content if isinstance(p, dict))
            reasoning = str(msg.get("reasoning_content") or "")
            usage = data.get("usage") or {}
            timings = data.get("timings") or {}
            details = usage.get("completion_tokens_details") or {}
            reasoning_tok = int(details.get("reasoning_tokens") or 0)
            if reasoning_tok == 0 and reasoning:
                # Approximate when llama-server omits completion_tokens_details.reasoning_tokens
                reasoning_tok = max(1, len(reasoning) // 4)
            return ChatResult(
                content=str(content),
                reasoning_content=reasoning,
                finish_reason=finish_reason,
                elapsed_s=round(elapsed, 3),
                prompt_tokens=int(usage.get("prompt_tokens") or timings.get("prompt_n") or 0),
                completion_tokens=int(usage.get("completion_tokens") or timings.get("predicted_n") or 0),
                reasoning_tokens=reasoning_tok,
                prefill_tok_s=round(float(timings.get("prompt_per_second") or 0.0), 2),
                decode_tok_s=round(float(timings.get("predicted_per_second") or 0.0), 2),
                raw_response=data,
            )
        except Exception as exc:
            last_err = exc
            if attempt < max_retries:
                time.sleep(2.0 * attempt)
    raise RuntimeError(f"llama-server chat_completion failed after {max_retries} attempts: {last_err}")


def run_vision_smoke_test(base_url: str, timeout_s: int = 90) -> dict[str, Any]:
    """Mandatory vision-projector (`mmproj`) verification on `"ODYSSEY"` `#E63946` on `#1D3557` PNG."""
    png_bytes = make_vision_smoke_png(384, 192)
    b64 = base64.b64encode(png_bytes).decode("ascii")
    messages = [
        {
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": f"data:image/png;base64,{b64}"}},
                {
                    "type": "text",
                    "text": (
                        "Read the exact word shown in this image and state both the text color "
                        "and background color. Be concise."
                    ),
                },
            ],
        }
    ]
    res = chat_completion(
        base_url=base_url,
        messages=messages,
        sampling={"temperature": 0.0, "top_p": 1.0, "max_tokens": 128},
        timeout_s=timeout_s,
    )
    combined = (res.content + " " + res.reasoning_content).lower()
    has_word = "odyssey" in combined
    has_red = any(tok in combined for tok in ["red", "crimson", "coral", "e63946", "scarlet"])
    has_blue = any(tok in combined for tok in ["blue", "navy", "1d3557", "indigo", "slate"])
    passed = has_word and has_red and has_blue
    report = {
        "passed": passed,
        "has_word_odyssey": has_word,
        "has_red": has_red,
        "has_blue": has_blue,
        "response_preview": res.content.strip()[:240],
        "prefill_tok_s": res.prefill_tok_s,
        "decode_tok_s": res.decode_tok_s,
        "elapsed_s": res.elapsed_s,
    }
    if not passed:
        raise VisionSmokeTestError(
            f"VISION SMOKE TEST FAILED (broken mmproj?): {json.dumps(report, ensure_ascii=False)}"
        )
    log(
        f"[vision_smoke] PASS | text='ODYSSEY' red+blue verified | "
        f"prefill={res.prefill_tok_s} tok/s decode={res.decode_tok_s} tok/s"
    )
    return report


class LlamaServerManager:
    """Manages either 1 tensor-split `llama-server` OR 2 independent `dual_t4` replicas (`:8080` + `:8081`)."""

    def __init__(
        self,
        model_key: str,
        model_cfg: dict[str, Any],
        server_cfg: dict[str, Any],
        hf_token: Optional[str] = None,
        parallel_override: Optional[int] = None,
    ):
        self.model_key = model_key
        self.model_cfg = model_cfg
        self.server_cfg = dict(server_cfg)
        self.replica_mode = str(model_cfg.get("replica_mode") or server_cfg.get("replica_mode") or "split_2t4").strip().lower()
        if parallel_override is not None and parallel_override > 0:
            self.server_cfg["parallel"] = int(parallel_override)
            self.server_cfg["parallel_per_gpu"] = int(parallel_override)
        self.hf_token = hf_token or os.environ.get("HF_TOKEN") or None
        self.host = str(server_cfg.get("host", "127.0.0.1"))
        self.port = int(server_cfg.get("port", 8080))
        self.base_url = f"http://{self.host}:{self.port}"
        self.base_urls: list[str] = [self.base_url]
        self._procs: list[subprocess.Popen[str]] = []
        self.repo_id = ""
        self.model_file = ""
        self.mmproj_file = ""
        self.smoke_report: dict[str, Any] = {}
        self.smoke_reports: list[dict[str, Any]] = []
        self.vram_after_load: list[dict[str, Any]] = []

    @property
    def total_parallel_slots(self) -> int:
        if self.replica_mode == "dual_t4":
            per_gpu = int(self.model_cfg.get("parallel_per_gpu") or self.server_cfg.get("parallel_per_gpu") or 4)
            return max(1, len(self.base_urls)) * per_gpu
        return int(self.server_cfg.get("parallel", 4))

    def _wait_health(self, base_url: str, proc: subprocess.Popen[str], timeout_s: int = 240) -> None:
        deadline = time.monotonic() + timeout_s
        health_url = f"{base_url}/health"
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                stderr_tail = ""
                if proc.stderr is not None:
                    stderr_tail = proc.stderr.read()[-1500:]
                raise RuntimeError(f"llama-server exited early at {base_url} (code={proc.returncode}):\n{stderr_tail}")
            try:
                with urllib.request.urlopen(health_url, timeout=3) as resp:
                    if resp.status == 200:
                        return
            except Exception:
                pass
            time.sleep(2.0)
        raise TimeoutError(f"llama-server did not become healthy within {timeout_s}s at {health_url}")

    def _build_cmd(
        self,
        llama_bin: Path,
        model_path: Path,
        mmproj_path: Path,
        port: int,
        parallel: int,
        single_gpu: bool,
    ) -> list[str]:
        ctx_size = int(self.model_cfg.get("ctx_size") or self.server_cfg.get("context_size", 16384))
        cmd = [
            str(llama_bin),
            "-m", str(model_path),
            "--mmproj", str(mmproj_path),
            "--host", self.host,
            "--port", str(port),
            "--jinja",
            "-c", str(ctx_size),
            "-b", str(int(self.model_cfg.get("batch_size") or self.server_cfg.get("batch_size", 2048))),
            "-ub", str(int(self.model_cfg.get("ubatch_size") or self.server_cfg.get("ubatch_size", 2048))),
            "-ngl", str(int(self.server_cfg.get("n_gpu_layers", 99))),
            "--no-mmap",
            "--parallel", str(parallel),
            "--cache-type-k", str(self.model_cfg.get("cache_type_k") or self.server_cfg.get("cache_type_k", "f16")),
            "--cache-type-v", str(self.model_cfg.get("cache_type_v") or self.server_cfg.get("cache_type_v", "f16")),
            "--image-min-tokens", str(int(self.server_cfg.get("image_min_tokens", 280))),
            "--image-max-tokens", str(int(self.server_cfg.get("image_max_tokens", 512))),
        ]
        if not single_gpu:
            cmd.extend([
                "--split-mode", str(self.server_cfg.get("split_mode", "layer")),
                "--tensor-split", str(self.server_cfg.get("tensor_split", "1,1")),
            ])
        reasoning_mode = str(
            self.model_cfg.get("reasoning_mode")
            or self.server_cfg.get("reasoning_mode")
            or ""
        ).strip().lower()
        if reasoning_mode in {"off", "none", "0"}:
            cmd.extend(["--reasoning", "off"])
        elif self.server_cfg.get("reasoning_budget"):
            cmd.extend(["--reasoning-budget", str(int(self.server_cfg["reasoning_budget"]))])
        return cmd

    def start(self) -> dict[str, Any]:
        self.stop()
        models_dir = Path(str(self.server_cfg.get("models_dir", "/kaggle/tmp/models")))
        self.repo_id, self.model_file, self.mmproj_file = resolve_repo_and_files(
            self.model_cfg, token=self.hf_token
        )
        model_path, mmproj_path = download_model_pair(
            repo_id=self.repo_id,
            model_file=self.model_file,
            mmproj_file=self.mmproj_file,
            models_dir=models_dir,
            token=self.hf_token,
            min_free_disk_gb=float(self.server_cfg.get("min_free_disk_gb_before_switch", 25)),
        )
        llama_bin = find_or_build_llama_server(
            repo_url=str(self.server_cfg.get("llama_cpp_repo", "https://github.com/ggml-org/llama.cpp.git")),
            cache_env=str(self.server_cfg.get("llama_server_cache_env", "LLAMA_SERVER_BIN")),
        )
        health_timeout = int(self.server_cfg.get("health_timeout_s", 240))

        self._procs = []
        self.base_urls = []
        self.smoke_reports = []

        if self.replica_mode == "dual_t4":
            per_gpu = int(self.model_cfg.get("parallel_per_gpu") or self.server_cfg.get("parallel_per_gpu") or 4)
            specs = [(0, self.port), (1, self.port + 1)]
            for gpu_idx, port in specs:
                cmd = self._build_cmd(llama_bin, model_path, mmproj_path, port=port, parallel=per_gpu, single_gpu=True)
                env = dict(os.environ)
                env["CUDA_VISIBLE_DEVICES"] = str(gpu_idx)
                url = f"http://{self.host}:{port}"
                log(f"[llama-server dual_t4] Launching replica GPU{gpu_idx} on {url}: {' '.join(cmd)}")
                proc = subprocess.Popen(
                    cmd,
                    env=env,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.PIPE,
                    text=True,
                    preexec_fn=os.setsid if hasattr(os, "setsid") else None,
                )
                self._procs.append(proc)
                self.base_urls.append(url)
            self.base_url = self.base_urls[0]
            for proc, url in zip(self._procs, self.base_urls):
                self._wait_health(url, proc, timeout_s=health_timeout)
        else:
            par = int(self.server_cfg.get("parallel", 4))
            cmd = self._build_cmd(llama_bin, model_path, mmproj_path, port=self.port, parallel=par, single_gpu=False)
            log(f"[llama-server] Launching {self.model_key}: {' '.join(cmd)}")
            proc = subprocess.Popen(
                cmd,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                text=True,
                preexec_fn=os.setsid if hasattr(os, "setsid") else None,
            )
            self._procs.append(proc)
            self.base_urls = [self.base_url]
            self._wait_health(self.base_url, proc, timeout_s=health_timeout)

        self.vram_after_load = query_nvidia_smi_vram()
        if self.vram_after_load:
            vram_str = ", ".join(f"GPU{g['index']}:{g['used_mb']}/{g['total_mb']}MB" for g in self.vram_after_load)
            log(f"[nvidia-smi] Loaded VRAM: {vram_str}")

        # Mandatory vision-projector smoke test on EVERY replica port!
        for url in self.base_urls:
            log(f"[vision_smoke] Testing {self.model_key} on {url}...")
            self.smoke_reports.append(run_vision_smoke_test(url))
        self.smoke_report = self.smoke_reports[0] if self.smoke_reports else {}
        return {
            "model_key": self.model_key,
            "replica_mode": self.replica_mode,
            "base_urls": self.base_urls,
            "repo_id": self.repo_id,
            "model_file": self.model_file,
            "mmproj_file": self.mmproj_file,
            "vram": self.vram_after_load,
            "smoke": self.smoke_report,
            "smoke_reports": self.smoke_reports,
        }

    def stop(self) -> None:
        if not self._procs:
            return
        log(f"[llama-server] Stopping {len(self._procs)} process(es) for {self.model_key}...")
        for proc in self._procs:
            try:
                if hasattr(os, "killpg"):
                    os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
                else:
                    proc.terminate()
                proc.wait(timeout=15)
            except Exception:
                try:
                    if hasattr(os, "killpg"):
                        os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                    else:
                        proc.kill()
                except Exception:
                    pass
        self._procs = []
        time.sleep(2.0)
        gpus = query_nvidia_smi_vram()
        if gpus:
            vram_str = ", ".join(f"GPU{g['index']}:{g['used_mb']}/{g['total_mb']}MB" for g in gpus)
            log(f"[nvidia-smi] After shutdown: {vram_str}")

    def __enter__(self) -> "LlamaServerManager":
        self.start()
        return self

    def __exit__(self, *_: Any) -> None:
        self.stop()
