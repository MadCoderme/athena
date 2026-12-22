"""Unit tests for Qwen sampling/thinking lock, 1-shot compact prompt, CDN sanitizer, H1_TAILWIND_LEAK, and Turn-1 retry."""

from __future__ import annotations

from pathlib import Path

import yaml
from PIL import Image, ImageDraw

from athena_master_study.src.chromium_renderer import ChromiumRenderer
from athena_master_study.src.parse_output import parse_master_study_response, sanitize_leaked_externals
from athena_master_study.src.pipeline import RefImageItem, format_benchmark_table, run_batch_for_model
from athena_master_study.src.prompts import build_turn1_prompt, build_turn2_critique_prompt
from athena_master_study.src.server_manager import ChatResult

CLEAN_HTML = """<!DOCTYPE html>
<html><head><style>
:root{--bg:#0f172a;--ink:#f8fafc;--acc:#e63946;}
html,body{margin:0;background:var(--bg);}
.artboard{width:100vw;height:100vh;padding:36px;box-sizing:border-box;color:var(--ink);font-family:'Inter',sans-serif;}
.eyebrow{font-size:12px;color:#93c5fd;margin:0 0 8px;}
h1{font-size:36px;margin:0 0 12px;}
p{font-size:16px;color:#dbeafe;margin:0 0 18px;}
.cta{display:inline-block;padding:10px 18px;background:var(--acc);color:#fff;font-size:14px;}
</style></head><body><main class="artboard"><div class="eyebrow">Issue</div><h1>Bold Craft</h1><p>Clean compact CSS output with zero leaks.</p><span class="cta">Go</span></main></body></html>"""


def test_qwen_sampling_and_thinking_lock_config() -> None:
    cfg = yaml.safe_load(
        (Path(__file__).resolve().parents[1] / "configs" / "vlm_models.yaml").read_text(encoding="utf-8")
    )
    for key in ("qwen35_9b", "qwen3vl_8b"):
        m = cfg["models"][key]
        assert m["ctx_size"] == 20480
        assert m["enable_thinking"] is False
        t1 = m["turn1_sampling"]
        t2 = m["turn2_sampling"]
        assert t1["temperature"] == 0.65 and t1["top_p"] == 0.8 and t1["top_k"] == 20
        assert t1["presence_penalty"] == 1.2 and t1["repeat_penalty"] == 1.0 and t1["max_tokens"] == 4096
        assert t1["chat_template_kwargs"] == {"enable_thinking": False}
        assert t2["temperature"] == 0.45 and t2["max_tokens"] == 5120
        assert t2["chat_template_kwargs"] == {"enable_thinking": False}


def test_prompts_have_one_shot_anchor_and_short_critique() -> None:
    p1 = build_turn1_prompt(1280, 720, ["Inter", "Space Grotesk"])
    assert "1-SHOT FORMAT ANCHOR" in p1
    assert "35 rules / 2,000 characters" in p1
    p2 = build_turn2_critique_prompt(1280, 720, ["Inter"], CLEAN_HTML, [])
    assert "3 single-line bullets" in p2
    assert "<= 60 words total" in p2


def test_sanitize_leaked_externals_and_tailwind_leak_detection() -> None:
    leaked_html = (
        "<!DOCTYPE html><html><head>"
        "<link rel='stylesheet' href='https://fonts.googleapis.com/css2?family=Inter'>"
        "<script src='https://unpkg.com/lucide@latest'></script>"
        "<style>@import url('https://cdn.example.com/a.css'); body{margin:0;}</style>"
        "</head><body><div class='bg-slate-900 px-6 py-4 rounded-xl grid-cols-2 flex-col items-center'>Hi</div></body></html>"
    )
    cleaned, leaked, warnings = sanitize_leaked_externals(leaked_html)
    assert leaked is True
    assert "<script" not in cleaned.lower()
    assert "<link" not in cleaned.lower()
    assert "@import" not in cleaned.lower()
    assert len(warnings) == 3

    parsed = parse_master_study_response(f"<design_plan>\ncanvas: [640, 360]\n</design_plan>\n```html\n{leaked_html}\n```")
    assert parsed.leaked_cdn is True
    assert any(i["code"] == "H1_TAILWIND_LEAK" for i in parsed.static_issues)


def test_turn1_auto_retry_once_on_incomplete(tmp_path: Path) -> None:
    p = tmp_path / "ref.png"
    im = Image.new("RGB", (640, 360), "#0f172a")
    ImageDraw.Draw(im).rectangle([20, 20, 200, 200], fill="#e63946")
    im.save(p, format="PNG")
    item = RefImageItem("qwen_retry_1", p, 640, 360, 640, 360, {})

    penalties: list[float] = []

    def _mock_chat(sampling: dict[str, object], **_: object) -> ChatResult:
        penalties.append(float(sampling.get("presence_penalty", 0.0)))
        if len(penalties) == 1:
            return ChatResult(
                content="<design_plan>\ncanvas: [640, 360]\n</design_plan>\n```html\n<!DOCTYPE html><html><head><style>body{margin:0",
                finish_reason="length",
                elapsed_s=0.1,
            )
        return ChatResult(
            content=f"<design_plan>\ncanvas: [640, 360]\n</design_plan>\n```html\n{CLEAN_HTML}\n```",
            finish_reason="stop",
            elapsed_s=0.1,
        )

    with ChromiumRenderer() as renderer:
        recs, _, _ = run_batch_for_model(
            work_items=[item],
            model_key="qwen35_9b",
            model_cfg={"turn1_sampling": {"presence_penalty": 1.2}, "turn2_sampling": {}},
            base_url="http://127.0.0.1:8080",
            renderer=renderer,
            font_families=["Inter"],
            workdir=tmp_path / "work",
            max_turns=2,
            turn2_mode="never",
            turn1_parallel=1,
            chat_fn=_mock_chat,
        )

    assert len(penalties) == 2
    assert penalties[1] == 1.4  # Retried once at presence_penalty=1.4!
    assert recs[0]["status"] == "OK"
    assert recs[0]["finish_reason_v1"] == "stop"


def test_benchmark_table_columns() -> None:
    tbl = format_benchmark_table(
        {
            "qwen35_9b": {
                "aggregate_tok_s": 210.5,
                "avg_sec_per_design": 14.2,
                "t1_complete_pct": "90.0%",
                "t1_clean_pct": "70.0%",
                "t2_complete_pct": "100.0%",
                "t2_clean_pct": "80.0%",
            }
        }
    )
    assert "T1_complete%" in tbl
    assert "T1_clean%" in tbl
    assert "T2_complete%" in tbl
    assert "T2_clean%" in tbl
    assert "90.0%" in tbl and "80.0%" in tbl
