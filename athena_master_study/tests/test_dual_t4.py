"""Unit tests for dual_t4 replica configuration, round-robin dispatch, and benchmark diagnostics."""

from __future__ import annotations

import threading
from pathlib import Path

import yaml
from PIL import Image, ImageDraw

from athena_master_study.src.chromium_renderer import ChromiumRenderer
from athena_master_study.src.pipeline import (
    RefImageItem,
    format_benchmark_table,
    print_hygiene_breakdown,
    run_batch_for_model,
)
from athena_master_study.src.server_manager import ChatResult, LlamaServerManager

CLEAN_HTML = """<!DOCTYPE html>
<html><head><style>
:root{--bg:#0f172a;--ink:#f8fafc;--accent:#e63946;}
html,body{margin:0;background:var(--bg);}
.artboard{width:100vw;height:100vh;padding:36px;box-sizing:border-box;color:var(--ink);font-family:'Inter',sans-serif;}
.eyebrow{font-size:12px;color:#93c5fd;margin:0 0 8px;}
h1{font-size:36px;margin:0 0 12px;}
p{font-size:16px;color:#dbeafe;margin:0 0 18px;}
.cta{display:inline-block;padding:10px 18px;background:var(--accent);color:#fff;font-size:14px;}
</style></head><body><main class="artboard"><div class="eyebrow">Edition</div><h1>Bold Design</h1><p>Dual replica benchmark card rendered cleanly.</p><span class="cta">Open</span></main></body></html>"""


def test_dual_t4_presets_loaded_cleanly() -> None:
    cfg = yaml.safe_load(
        (Path(__file__).resolve().parents[1] / "configs" / "vlm_models.yaml").read_text(encoding="utf-8")
    )
    models = cfg["models"]
    for key, repo in [("qwen35_9b", "unsloth/Qwen3.5-9B-GGUF"), ("qwen3vl_8b", "unsloth/Qwen3-VL-8B-Instruct-GGUF")]:
        assert key in models
        m = models[key]
        assert m["hf_repo"] == repo
        assert m["replica_mode"] == "dual_t4"
        assert m["parallel_per_gpu"] == 4
        assert m["ctx_size"] == 20480
        assert m["turn1_sampling"]["max_tokens"] == 4096

    srv = LlamaServerManager("qwen35_9b", models["qwen35_9b"], cfg["server"])
    cmd_single = srv._build_cmd(Path("/bin/llama-server"), Path("/tmp/m.gguf"), Path("/tmp/mm.gguf"), 8080, 4, single_gpu=True)
    assert "--split-mode" not in cmd_single
    assert "--tensor-split" not in cmd_single
    assert "--parallel" in cmd_single and "4" in cmd_single
    assert "--reasoning" in cmd_single and "off" in cmd_single


def test_round_robin_dispatch_across_two_replicas(tmp_path: Path) -> None:
    items = []
    for i in range(4):
        p = tmp_path / f"ref_{i}.png"
        im = Image.new("RGB", (640, 360), "#0f172a")
        ImageDraw.Draw(im).rectangle([20, 20, 200, 200], fill="#e63946")
        im.save(p, format="PNG")
        items.append(RefImageItem(f"ref_{i}", p, 640, 360, 640, 360, {}))

    lock = threading.Lock()
    seen_urls: list[str] = []

    def _mock_chat(base_url: str, **_: object) -> ChatResult:
        with lock:
            seen_urls.append(base_url)
        return ChatResult(
            content=f"<design_plan>\ncanvas: [640, 360]\n</design_plan>\n```html\n{CLEAN_HTML}\n```",
            finish_reason="stop",
            elapsed_s=0.1,
            prompt_tokens=200,
            completion_tokens=300,
        )

    with ChromiumRenderer() as renderer:
        recs, _, _ = run_batch_for_model(
            work_items=items,
            model_key="qwen35_9b",
            model_cfg={"turn1_sampling": {}, "turn2_sampling": {}},
            base_url="http://127.0.0.1:8080",
            base_urls=["http://127.0.0.1:8080", "http://127.0.0.1:8081"],
            renderer=renderer,
            font_families=["Inter"],
            workdir=tmp_path / "work",
            max_turns=2,
            turn2_mode="never",
            turn1_parallel=8,
            chat_fn=_mock_chat,
        )
    assert len(recs) == 4
    assert seen_urls.count("http://127.0.0.1:8080") == 2
    assert seen_urls.count("http://127.0.0.1:8081") == 2


def test_hygiene_breakdown_and_benchmark_table() -> None:
    recs = [
        {"hygiene_v1": {"issues": [{"code": "H4_TEXT_CLIP"}, {"code": "H6_CONTRAST"}]}},
        {"hygiene_v1": {"issues": [{"code": "H6_CONTRAST"}]}},
        {"hygiene_v1": {"issues": []}},
    ]
    counts = print_hygiene_breakdown("gemma4_26b:v1", recs)
    assert counts == {"H6_CONTRAST": 2, "H4_TEXT_CLIP": 1}

    table = format_benchmark_table(
        {
            "qwen35_9b": {
                "aggregate_tok_s": 182.4,
                "avg_sec_per_design": 11.2,
                "t1_complete_pct": "90.0%",
                "t1_clean_pct": "70.0%",
                "t2_complete_pct": "100.0%",
                "t2_clean_pct": "80.0%",
            }
        }
    )
    assert "qwen35_9b" in table
    assert "182.4" in table
    assert "90.0%" in table and "70.0%" in table
