"""Unit tests for Mode B mockup unwrapping, dynamic inner canvas, parallel Turn 1, and conditional Turn 2."""

from __future__ import annotations

import threading
from pathlib import Path

from PIL import Image, ImageDraw

from athena_master_study.src.chromium_renderer import ChromiumRenderer
from athena_master_study.src.parse_output import extract_plan_canvas
from athena_master_study.src.pipeline import (
    RefImageItem,
    _select_cleaner_version,
    run_batch_for_model,
)
from athena_master_study.src.prompts import build_turn1_prompt
from athena_master_study.src.server_manager import ChatResult

CLEAN_CARD_HTML = """<!DOCTYPE html>
<html><head><style>
:root{--bg:#0f172a;--ink:#f8fafc;--accent:#e63946;}
html,body{margin:0;background:var(--bg);}
.artboard{width:100vw;height:100vh;padding:36px;box-sizing:border-box;color:var(--ink);font-family:'Inter',sans-serif;}
.eyebrow{font-size:12px;letter-spacing:.12em;text-transform:uppercase;color:#93c5fd;margin:0 0 8px;}
h1{font-size:36px;margin:0 0 12px;}
p{font-size:16px;color:#dbeafe;margin:0 0 18px;}
.cta{display:inline-block;padding:10px 18px;border-radius:999px;background:var(--accent);color:#fff;font-size:14px;font-weight:600;}
</style></head><body><main class="artboard"><div class="eyebrow">Banner Edition</div><h1>Summer Launch</h1><p>Edge-to-edge original design without mockup chrome.</p><span class="cta">View More</span></main></body></html>"""

LOW_CONTRAST_HTML = """<!DOCTYPE html>
<html><head><style>
html,body{margin:0;background:#ffffff;}
.artboard{width:100vw;height:100vh;padding:36px;box-sizing:border-box;font-family:'Inter',sans-serif;}
.eyebrow{font-size:12px;color:#e5e7eb;margin:0 0 8px;}
h1{font-size:36px;color:#0f172a;margin:0 0 12px;}
p{font-size:16px;color:#e5e7eb;margin:0 0 18px;}
.cta{display:inline-block;padding:10px 18px;background:#0f172a;color:#fff;font-size:14px;}
</style></head><body><main class="artboard"><div class="eyebrow">Low contrast tag</div><h1>Header Text</h1><p>Barely visible body copy.</p><span class="cta">Go</span></main></body></html>"""


def test_extract_plan_canvas_clamps_and_preserves_inner_aspect() -> None:
    # 2.6:1 banner inside 1440x1080 mockup wrapper
    w, h = extract_plan_canvas({"canvas": [1200, 460]}, 1440, 1080)
    assert w >= 480 and h >= 480 and max(w, h) <= 1440
    assert abs((w / h) - (1200 / 460)) < 0.08

    # Valid square 1080x1080 preserved
    assert extract_plan_canvas({"canvas": [1080, 1080]}, 1440, 1080) == (1080, 1080)

    # Degenerate aspect falls back safely
    assert extract_plan_canvas({"canvas": [2000, 100]}, 1440, 1080) == (1440, 1080)
    assert extract_plan_canvas({}, 1280, 720) == (1280, 720)


def test_turn1_prompt_has_mode_a_and_mode_b_mockup_unwrapping() -> None:
    p = build_turn1_prompt(1440, 1080, ["Inter", "Space Grotesk"])
    assert "Mode A" in p
    assert "Mode B" in p
    assert "Like/Comment/Share" in p
    assert "COMPLETELY IGNORE all outer mockup chrome" in p
    assert "true inner artwork aspect ratio" in p


def test_select_cleaner_version_prevents_v2_regression() -> None:
    # v1 has 1 issue, v2 regressed to 14 issues -> keep v1!
    sel, _, _, _ = _select_cleaner_version(
        CLEAN_CARD_HTML, True, {"issues": [{"code": "H6_CONTRAST"}]},
        CLEAN_CARD_HTML, True, {"issues": [{"code": "H6_CONTRAST"}] * 14},
    )
    assert sel == "v1"

    # v1 has 1 issue, v2 has 0 issues -> keep v2!
    sel2, _, _, _ = _select_cleaner_version(
        CLEAN_CARD_HTML, True, {"issues": [{"code": "H6_CONTRAST"}]},
        CLEAN_CARD_HTML, True, {"issues": []},
    )
    assert sel2 == "v2"


def test_run_batch_parallel_turn1_and_conditional_turn2_auto(tmp_path: Path) -> None:
    ref_a = tmp_path / "clean_shot.png"
    ref_b = tmp_path / "mockup_shot.png"
    for p in (ref_a, ref_b):
        im = Image.new("RGB", (800, 600), "#0f172a")
        ImageDraw.Draw(im).rectangle([40, 40, 300, 300], fill="#e63946")
        im.save(p, format="PNG")

    items = [
        RefImageItem("clean_a", ref_a, 800, 600, 800, 600, {}),
        RefImageItem("defect_b", ref_b, 800, 600, 800, 600, {}),
    ]

    lock = threading.Lock()
    counts = {"t1": 0, "t2": 0, "restarts": []}

    def _mock_chat(messages: list[dict[str, object]], **_: object) -> ChatResult:
        is_t2 = len(messages[0]["content"]) == 3  # type: ignore[index]
        with lock:
            if is_t2:
                counts["t2"] += 1
                html = CLEAN_CARD_HTML
                body = (
                    "<critique>Fixed low contrast copy.</critique>\n"
                    "<design_plan>\nmode: B\ncanvas: [1080, 1080]\n</design_plan>\n"
                    f"```html\n{html}\n```"
                )
            else:
                counts["t1"] += 1
                # First call clean, second call low contrast to trigger Turn 2 ONLY for defect_b
                if counts["t1"] == 1:
                    body = (
                        "<design_plan>\nmode: B\ncanvas: [1200, 480]\n</design_plan>\n"
                        f"```html\n{CLEAN_CARD_HTML}\n```"
                    )
                else:
                    body = (
                        "<design_plan>\nmode: B\ncanvas: [1080, 1080]\n</design_plan>\n"
                        f"```html\n{LOW_CONTRAST_HTML}\n```"
                    )
        return ChatResult(content=body, finish_reason="stop", elapsed_s=0.1, prompt_tokens=200, completion_tokens=300)

    def _mock_restart(new_par: int) -> str:
        counts["restarts"].append(new_par)
        return "http://127.0.0.1:0"

    with ChromiumRenderer() as renderer:
        recs, _, amort = run_batch_for_model(
            work_items=items,
            model_key="gemma4_26b",
            model_cfg={"turn1_sampling": {}, "turn2_sampling": {}},
            base_url="http://127.0.0.1:0",
            renderer=renderer,
            font_families=["Inter"],
            workdir=tmp_path / "work",
            max_turns=2,
            turn2_mode="auto",
            turn1_parallel=4,
            turn2_parallel=2,
            chat_fn=_mock_chat,
            restart_server_fn=_mock_restart,
        )

    assert len(recs) == 2
    assert counts["t1"] == 2
    assert counts["t2"] == 1  # ONLY the defective v1 triggered Turn 2!
    assert counts["restarts"] == [2]
    assert amort >= 0.0
    assert {r["status"] for r in recs} == {"OK"}
    assert {r["selected_version"] for r in recs} == {"v1", "v2"}
    # Dynamic inner canvas applied (neither stayed 800x600!)
    assert {tuple(r["target_size"]) for r in recs} == {(1200, 480), (1080, 1080)}
