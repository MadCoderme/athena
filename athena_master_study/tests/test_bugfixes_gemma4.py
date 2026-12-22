"""Unit tests for the 6 critical Gemma 4 pipeline bug fixes."""

from __future__ import annotations

import json
from pathlib import Path

from PIL import Image, ImageDraw

from athena_master_study.src.chromium_renderer import ChromiumRenderer
from athena_master_study.src.parse_output import parse_master_study_response, strip_thinking
from athena_master_study.src.pipeline import RefImageItem, run_single_design
from athena_master_study.src.prompts import build_turn2_critique_prompt
from athena_master_study.src.server_manager import ChatResult, select_gguf_and_mmproj

SAMPLE_HTML = """<!DOCTYPE html>
<html><head><style>
:root { --bg:#1d3557; --ink:#f1faee; --accent:#e63946; }
html,body{margin:0;background:var(--bg);}
.artboard{width:640px;height:360px;padding:40px;box-sizing:border-box;color:var(--ink);font-family:'Inter',sans-serif;}
.eyebrow{font-size:12px;letter-spacing:.12em;text-transform:uppercase;margin:0 0 8px;color:#93c5fd;}
h1{font-size:40px;margin:0 0 16px;}
p{font-size:16px;color:#dbeafe;margin:0 0 18px;}
.cta{display:inline-block;padding:10px 18px;border-radius:999px;background:var(--accent);color:#fff;font-size:14px;font-weight:600;}
</style></head><body><main class="artboard"><div class="eyebrow">Issue 04</div><h1>Kindness Flows</h1><p>Original copy from Hope Coll.</p><span class="cta">Explore</span></main></body></html>"""


def test_strip_gemma_channel_thought_tags() -> None:
    raw = (
        "<|channel>thought\nLet's carefully analyze the layout and palette.\n<channel|>\n"
        "<design_plan>\ncanvas: [640, 360]\n</design_plan>\n"
        f"```html\n{SAMPLE_HTML}\n```"
    )
    cleaned, thought = strip_thinking(raw)
    assert "Let's carefully analyze" in thought
    assert "<|channel>" not in cleaned
    parsed = parse_master_study_response(raw)
    assert parsed.parse_ok is True
    assert "Kindness Flows" in parsed.html


def test_unclosed_html_fence_extracted_and_flagged_truncated() -> None:
    raw = (
        "<design_plan>\ncanvas: [640, 360]\n</design_plan>\n"
        "```html\n<!DOCTYPE html><html><head><style>body{margin:0;background:#111;color:#fff;}</style></head>"
        "<body><main class='artboard'><h1>Half written"
    )
    parsed = parse_master_study_response(raw)
    assert parsed.html.startswith("<!DOCTYPE html>")
    assert parsed.truncated is True
    assert any("truncated" in i["message"].lower() for i in parsed.static_issues)


def test_mmproj_avoids_bf16_on_turing_t4() -> None:
    files = [
        "gemma-4-26B-A4B-it-Q4_K_M.gguf",
        "mmproj-BF16.gguf",
        "mmproj-F16.gguf",
    ]
    model_f, mmproj_f = select_gguf_and_mmproj(files, ["Q4_K_M"], ["mmproj-F16", "F16", "Q8_0", "mmproj"])
    assert model_f == "gemma-4-26B-A4B-it-Q4_K_M.gguf"
    assert mmproj_f == "mmproj-F16.gguf"


def test_turn2_prompt_locks_original_copy() -> None:
    p = build_turn2_critique_prompt(640, 360, ["Inter"], SAMPLE_HTML, [])
    assert "do NOT revert to the reference image's brand names" in p
    assert "Keep Turn 1's original placeholder/brand copy" in p


def test_run_single_design_saves_raw_json_pngs_and_parse_fail_status(tmp_path: Path) -> None:
    ref_path = tmp_path / "ref.png"
    im = Image.new("RGB", (640, 360), "#1d3557")
    ImageDraw.Draw(im).rectangle([40, 40, 200, 200], fill="#e63946")
    im.save(ref_path, format="PNG")

    item = RefImageItem("dribbble_test_1", ref_path, 640, 360, 640, 360, {})
    workdir = tmp_path / "work"

    turn_idx = 0

    def _mock_ok(**_: object) -> ChatResult:
        nonlocal turn_idx
        turn_idx += 1
        body = (
            "<design_plan>\ncanvas: [640, 360]\n</design_plan>\n"
            + ("<critique>Improved spacing.</critique>\n" if turn_idx == 2 else "")
            + f"```html\n{SAMPLE_HTML}\n```"
        )
        return ChatResult(
            content=body,
            reasoning_content="brief thought",
            finish_reason="stop",
            elapsed_s=1.25,
            prompt_tokens=300,
            completion_tokens=420,
            reasoning_tokens=45,
            raw_response={"choices": [{"finish_reason": "stop", "message": {"content": body}}]},
        )

    with ChromiumRenderer() as renderer:
        rec, _ = run_single_design(
            item=item,
            model_key="gemma4_26b",
            model_cfg={"turn1_sampling": {}, "turn2_sampling": {}},
            base_url="http://127.0.0.1:0",
            renderer=renderer,
            font_families=["Inter"],
            workdir=workdir,
            max_turns=2,
            turn2_mode="always",
            chat_fn=_mock_ok,
        )

    assert rec["status"] == "OK"
    assert rec["finish_reason_v1"] == "stop"
    assert rec["finish_reason_v2"] == "stop"
    assert rec["token_count_v1"] > 0
    assert rec["token_count_v2"] > 0
    assert Path(rec["v1_png"]).exists() and Path(rec["v1_png"]).stat().st_size > 1024
    assert Path(rec["v2_png"]).exists() and Path(rec["v2_png"]).stat().st_size > 1024
    assert (workdir / "raw_responses" / "gemma4_26b" / "dribbble_test_1_t1.json").exists()
    assert (workdir / "raw_responses" / "gemma4_26b" / "dribbble_test_1_t2.json").exists()

    # Now verify PARSE_FAIL is explicitly flagged (never disguised as OK)
    item_bad = RefImageItem("dribbble_bad_2", ref_path, 640, 360, 640, 360, {})

    def _mock_empty(**_: object) -> ChatResult:
        return ChatResult(content="No HTML here at all.", finish_reason="length", elapsed_s=2.0)

    with ChromiumRenderer() as renderer:
        rec_bad, _ = run_single_design(
            item=item_bad,
            model_key="gemma4_26b",
            model_cfg={"turn1_sampling": {}, "turn2_sampling": {}},
            base_url="http://127.0.0.1:0",
            renderer=renderer,
            font_families=["Inter"],
            workdir=workdir,
            max_turns=2,
            chat_fn=_mock_empty,
        )
    assert rec_bad["status"] == "PARSE_FAIL"
    assert rec_bad["v1_png"] == ""
    assert rec_bad["v2_png"] == ""
    assert (workdir / "raw_responses" / "gemma4_26b" / "dribbble_bad_2_t1.json").exists()


def test_h1_incomplete_catches_truncated_css_and_empty_body(tmp_path: Path) -> None:
    truncated_css_html = (
        "<!DOCTYPE html><html><head><style>"
        "html,body{margin:0;background:#0077b6;} .hero-footer-info{z-index:4;"
    )
    with ChromiumRenderer() as renderer:
        res = renderer.render_and_verify(
            truncated_css_html, 400, 240, tmp_path / "trunc.png", finish_reason="length"
        )
    codes = {i["code"] for i in res.issues}
    assert "H1_INCOMPLETE" in codes
    msgs = " ".join(i["message"] for i in res.issues)
    assert "finish_reason=length" in msgs
    assert "</body>" in msgs
    assert "</html>" in msgs
    assert "RENDER_FAIL" in codes or "Visible body text too short" in msgs

