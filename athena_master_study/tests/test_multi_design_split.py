"""Unit tests for multi-design collage detection, NMS deduplication, cropping, and caching."""

from __future__ import annotations

import json
from pathlib import Path

from PIL import Image, ImageDraw

from athena_master_study.src.parse_output import parse_multi_design_detection
from athena_master_study.src.pipeline import (
    RefImageItem,
    crop_detected_designs,
    detect_and_expand_multi_designs,
)
from athena_master_study.src.server_manager import ChatResult


def _make_3panel_collage(path: Path) -> Path:
    im = Image.new("RGB", (1200, 600), "#f1f5f9")
    draw = ImageDraw.Draw(im)
    # 3 distinct posters side-by-side
    draw.rectangle([20, 40, 380, 560], fill="#0f172a")
    draw.rectangle([420, 40, 780, 560], fill="#e63946")
    draw.rectangle([820, 40, 1180, 560], fill="#1d3557")
    path.parent.mkdir(parents=True, exist_ok=True)
    im.save(path, format="PNG")
    return path


def test_parse_multi_design_detection_dedups_and_sorts() -> None:
    raw = """<think>I see three distinct posters side by side plus a duplicate box.</think>
```json
{
  "is_multi_design": true,
  "designs": [
    {"id": "p3", "label": "Blue Poster", "domain": "poster", "bbox": [65, 680, 935, 985]},
    {"id": "p1", "label": "Dark Poster", "domain": "poster", "bbox": [65, 16, 935, 316]},
    {"id": "p1_dup", "label": "Duplicate Dark", "domain": "poster", "bbox": [70, 20, 930, 310]},
    {"id": "tiny", "label": "Noise", "domain": "icon", "bbox": [10, 10, 40, 40]},
    {"id": "p2", "label": "Red Poster", "domain": "poster", "bbox": [65, 350, 935, 650]}
  ]
}
```"""
    parsed = parse_multi_design_detection(raw, max_designs=8, dedup_iou=0.70)
    assert len(parsed) == 3, parsed
    # Restored to left-to-right reading order
    assert [d["label"] for d in parsed] == ["Dark Poster", "Red Poster", "Blue Poster"]


def test_parse_multi_design_detection_falls_back_on_bad_json() -> None:
    parsed = parse_multi_design_detection("Sorry, I cannot output JSON right now.")
    assert len(parsed) == 1
    assert parsed[0]["bbox"] == [0, 0, 1000, 1000]


def test_detect_crop_and_cache_expands_three_separate_designs(tmp_path: Path) -> None:
    collage = _make_3panel_collage(tmp_path / "collage_01.png")
    parent = RefImageItem(
        ref_id="collage_01",
        path=collage,
        orig_w=1200,
        orig_h=600,
        target_w=1200,
        target_h=600,
        meta={"title": "3 Poster Showcase"},
    )
    study_cfg = {
        "max_designs_per_image": 8,
        "min_crop_px": 128,
        "crop_pad_frac": 0.01,
        "detect_bbox_dedup_iou": 0.70,
        "canvas_max_side_min": 720,
        "canvas_max_side_max": 1440,
    }
    calls = 0

    def _mock_chat(**_: object) -> ChatResult:
        nonlocal calls
        calls += 1
        return ChatResult(
            content=json.dumps(
                {
                    "is_multi_design": True,
                    "designs": [
                        {"id": "d1", "label": "Dark Poster", "domain": "poster", "bbox": [66, 16, 933, 316]},
                        {"id": "d2", "label": "Red Poster", "domain": "poster", "bbox": [66, 350, 933, 650]},
                        {"id": "d3", "label": "Blue Poster", "domain": "poster", "bbox": [66, 683, 933, 983]},
                    ],
                }
            )
        )

    workdir = tmp_path / "work"
    expanded = detect_and_expand_multi_designs(
        parent_item=parent,
        base_url="http://127.0.0.1:0",
        workdir=workdir,
        study_cfg=study_cfg,
        chat_fn=_mock_chat,
    )
    assert calls == 1
    assert len(expanded) == 3
    assert [e.ref_id for e in expanded] == ["collage_01__d01", "collage_01__d02", "collage_01__d03"]
    for e in expanded:
        assert e.path.exists()
        assert e.meta["parent_ref_id"] == "collage_01"
        assert e.meta["crop_total"] == 3
        # Portrait crop ~384x544 scaled up to max_side >= 720 preserving aspect ratio
        assert max(e.target_w, e.target_h) >= 720

    # Verify disk cache hits cleanly (0 extra VLM calls)
    expanded_cached = detect_and_expand_multi_designs(
        parent_item=parent,
        base_url="http://127.0.0.1:0",
        workdir=workdir,
        study_cfg=study_cfg,
        chat_fn=_mock_chat,
    )
    assert calls == 1
    assert len(expanded_cached) == 3


def test_single_design_returns_parent_unchanged(tmp_path: Path) -> None:
    single = _make_3panel_collage(tmp_path / "single.png")
    parent = RefImageItem("single", single, 1200, 600, 1200, 600, {})
    out = crop_detected_designs(
        parent,
        [{"id": "d1", "label": "Full", "domain": "ui_hero", "bbox": [0, 0, 1000, 1000]}],
        tmp_path / "crops",
        {},
    )
    assert len(out) == 1
    assert out[0].ref_id == "single"
