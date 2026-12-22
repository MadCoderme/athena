"""Unit tests for Behance CC license filtering and VLM raster-to-code closed-loop adapter."""

from __future__ import annotations

import json
from pathlib import Path

from PIL import Image, ImageDraw

from athena_lite_data.src.adapters.vlm_raster_to_code import (
    MockVLMBackend,
    VLMRasterToCodeAdapter,
)
from athena_lite_data.src.canonicalize import TokenCounter
from athena_lite_data.src.compile_and_verify import TakumiWorkerClient, compile_and_verify_records
from athena_lite_data.src.schema import AuditLogger, Bucket, CanonicalRecord, OriginType, ReasonCode
from athena_lite_data.tools.behance_cc_fetch import classify_spdx_license, fetch_manifest


def _make_target_png(path: Path, width: int = 480, height: int = 320) -> Path:
    """Create a crisp synthetic target design: deep navy #0f172a card, bold white heading, orange #f97316 button."""
    im = Image.new("RGB", (width, height), "#0f172a")
    draw = ImageDraw.Draw(im)
    # Centered card region matching Pass 2 layout
    draw.rounded_rectangle([32, 32, width - 32, height - 32], radius=16, fill="#1e293b")
    # Crisp white heading bar + subtitle bar
    draw.rounded_rectangle([64, 72, 300, 104], radius=6, fill="#ffffff")
    draw.rounded_rectangle([64, 124, 380, 140], radius=4, fill="#94a3b8")
    # Bright orange CTA button
    draw.rounded_rectangle([64, 192, 224, 240], radius=10, fill="#f97316")
    path.parent.mkdir(parents=True, exist_ok=True)
    im.save(path, format="PNG")
    return path


PASS1_BAD_HTML = """```html
<!DOCTYPE html>
<html>
<body class="m-0 p-0">
  <div class="w-[480px] h-[320px] bg-gray-200 flex items-center justify-center p-6">
    <div class="w-[220px] h-[120px] bg-white rounded-md p-4">
      <div class="text-sm text-gray-800">Wrong light gray card</div>
    </div>
  </div>
</body>
</html>
```"""

PASS2_GOOD_HTML = """```html
<!DOCTYPE html>
<html>
<body class="m-0 p-0">
  <div class="w-[480px] h-[320px] relative" style="background:#0f172a;">
    <div class="absolute rounded-[16px]" style="left:32px;top:32px;width:416px;height:256px;background:#1e293b;"></div>
    <div class="absolute rounded-[6px]" style="left:64px;top:72px;width:236px;height:32px;background:#ffffff;"></div>
    <div class="absolute rounded-[4px]" style="left:64px;top:124px;width:316px;height:16px;background:#94a3b8;"></div>
    <div class="absolute rounded-[10px]" style="left:64px;top:192px;width:160px;height:48px;background:#f97316;"></div>
  </div>
</body>
</html>
```"""

BASE_CFG = {
    "hf_id": "local:test_manifest",
    "origin_type": "vlm_distilled_from_human",
    "license_tier": "permissive",
    "license_note": "test",
    "domain": "ui_web",
    "target_count": 10,
    "enable_self_repair": True,
    "repair_if_ssim_below": 0.78,
    "min_ssim": 0.72,
}


def test_spdx_license_classifier() -> None:
    for spdx in ["CC0-1.0", "CC-BY-4.0", "CC-BY-SA-4.0", "MIT", "Apache-2.0"]:
        allowed, tier, _ = classify_spdx_license(spdx, include_nc=False)
        assert allowed is True, f"Expected {spdx} to be allowed"
        assert tier == "permissive"

    # NC rejected by default, allowed as research_nc when include_nc=True
    allowed_nc, tier_nc, _ = classify_spdx_license("CC-BY-NC-4.0", include_nc=False)
    assert allowed_nc is False and tier_nc == ""
    allowed_nc2, tier_nc2, _ = classify_spdx_license("CC-BY-NC-4.0", include_nc=True)
    assert allowed_nc2 is True and tier_nc2 == "research_nc"

    # All Rights Reserved, NoDerivs, and empty must always be rejected
    for bad in ["ALL_RIGHTS_RESERVED", "CC-BY-ND-4.0", "CC-BY-NC-ND-4.0", "", "UNKNOWN_CHECK_PAGE"]:
        for inc in (False, True):
            allowed_bad, tier_bad, _ = classify_spdx_license(bad, include_nc=inc)
            assert allowed_bad is False and tier_bad == "", f"Expected {bad} (include_nc={inc}) to be rejected"


def test_vlm_adapter_one_shot_self_repair_improves_ssim(tmp_path: Path) -> None:
    workdir = tmp_path / "work"
    target_png = _make_target_png(tmp_path / "target_card.png")
    manifest = tmp_path / "manifest_ready.jsonl"
    manifest.write_text(
        json.dumps(
            {
                "id": "behance_1001",
                "image_path": str(target_png),
                "source_url": "https://www.behance.net/gallery/1001/test-card",
                "author": "Test Designer",
                "title": "Navy Orange Card",
                "category": "ui_card",
                "domain": "ui_web",
                "license_spdx": "CC-BY-4.0",
            }
        )
        + "\n",
        encoding="utf-8",
    )

    audit = AuditLogger(workdir / "state" / "audit.jsonl")
    repair_render_existed: list[bool] = []

    def _repair_fn(*, target_image_path: Path, rendered_image_path: Path | None, **_: object) -> str:
        repair_render_existed.append(
            rendered_image_path is not None and rendered_image_path.exists() and target_image_path.exists()
        )
        return PASS2_GOOD_HTML

    mock = MockVLMBackend(initial_response=PASS1_BAD_HTML, repair_response=_repair_fn)

    with TakumiWorkerClient() as worker:
        adapter = VLMRasterToCodeAdapter(
            BASE_CFG,
            manifest_path=manifest,
            workdir=workdir,
            backend=mock,
            worker=worker,
        )
        rep = adapter.probe_schema(max_rows=3)
        assert rep.status == "ok", rep.error

        recs = [rec for _, rec in adapter.iter_records(max_samples=5, audit=audit)]
        assert len(recs) == 1
        rec = recs[0]
        meta = json.loads(rec.raw_metadata_json)

        # Pass 2 self-repair MUST have fired with both images existing at call time
        assert len(mock.calls) == 2
        assert mock.calls[0]["kind"] == "initial"
        assert mock.calls[1]["kind"] == "repair"
        assert Path(mock.calls[1]["target_image_path"]).exists()
        assert mock.calls[1]["rendered_image_path"] is not None
        assert repair_render_existed == [True]

        assert meta["repaired"] is True
        assert meta["pass2_ssim"] > meta["pass1_ssim"]
        assert meta["best_ssim"] >= 0.78, f"Expected best_ssim >= 0.78, got {meta}"
        assert rec.origin_type == OriginType.VLM_DISTILLED_FROM_HUMAN.value
        assert rec.license_tier == "permissive"

        # Second run MUST hit disk cache cleanly (0 backend calls)
        mock2 = MockVLMBackend(initial_response="SHOULD_NOT_CALL", repair_response="SHOULD_NOT_CALL")
        adapter2 = VLMRasterToCodeAdapter(
            BASE_CFG,
            manifest_path=manifest,
            workdir=workdir,
            backend=mock2,
            worker=worker,
        )
        recs2 = [r for _, r in adapter2.iter_records(max_samples=5, audit=audit)]
        assert len(recs2) == 1
        assert len(mock2.calls) == 0


def test_compile_and_verify_enforces_min_ssim_floor(tmp_path: Path) -> None:
    workdir = tmp_path / "work"
    previews = workdir / "previews" / "vlm_raster_to_code"
    previews.mkdir(parents=True, exist_ok=True)
    target_png = _make_target_png(previews / "sample_src.png")
    src_rel = str(target_png.relative_to(workdir))

    good_html = PASS2_GOOD_HTML.replace("```html", "").replace("```", "").strip()
    bad_html = PASS1_BAD_HTML.replace("```html", "").replace("```", "").strip()

    rec_good = CanonicalRecord(
        sample_id="vlm_good_1",
        source_name="vlm_raster_to_code",
        source_dataset_id="local:test",
        source_item_id="good_1",
        source_split="manifest",
        origin_type=OriginType.VLM_DISTILLED_FROM_HUMAN.value,
        license_tier="permissive",
        license_note="CC-BY-4.0",
        domain="ui_web",
        prompt="Recreate navy orange card",
        code_format="html_tailwind",
        canonical_code=good_html,
        raw_metadata_json=json.dumps({"source_raster_path": src_rel, "min_ssim": 0.72, "is_full_page": None}),
        width=480,
        height=320,
    )
    rec_bad = CanonicalRecord(
        sample_id="vlm_bad_1",
        source_name="vlm_raster_to_code",
        source_dataset_id="local:test",
        source_item_id="bad_1",
        source_split="manifest",
        origin_type=OriginType.VLM_DISTILLED_FROM_HUMAN.value,
        license_tier="permissive",
        license_note="CC-BY-4.0",
        domain="ui_web",
        prompt="Recreate navy orange card",
        code_format="html_tailwind",
        canonical_code=bad_html,
        raw_metadata_json=json.dumps({"source_raster_path": src_rel, "min_ssim": 0.72, "is_full_page": None}),
        width=480,
        height=320,
    )

    cfg = {"hygiene": {"H2_min_pixel_stddev": 1.0, "H2_max_single_color_fraction": 0.99}}
    tok = TokenCounter("Qwen/Qwen3-VL-2B-Instruct", allow_fallback=True)
    with TakumiWorkerClient() as worker:
        out = compile_and_verify_records([rec_good, rec_bad], workdir, cfg, worker, tok)

    by_id = {r.sample_id: r for r in out}
    g = by_id["vlm_good_1"]
    b = by_id["vlm_bad_1"]

    g_det = json.loads(g.hygiene_details_json)
    b_det = json.loads(b.hygiene_details_json)

    assert g.bucket == Bucket.ACCEPTED.value, f"Good record failed: {g.reason_code} {g_det}"
    assert g_det["source_ssim"] >= 0.72
    assert g.preview_native_path == src_rel
    assert (workdir / g.overlay_path).exists()

    assert b.bucket == Bucket.QUARANTINED_HYGIENE.value
    assert b.reason_code == ReasonCode.LOW_SSIM_FIDELITY.value
    assert b_det["source_ssim"] < 0.72
    assert b.preview_native_path == src_rel
    assert (workdir / b.overlay_path).exists()


def test_behance_cc_fetch_manifest_filtering(tmp_path: Path) -> None:
    img_ok = _make_target_png(tmp_path / "src_ok.png", 320, 320)
    img_arr = _make_target_png(tmp_path / "src_arr.png", 320, 320)
    img_nc = _make_target_png(tmp_path / "src_nc.png", 320, 320)

    in_jsonl = tmp_path / "discovered_designs.jsonl"
    rows = [
        {
            "id": "behance_cc_by",
            "source_platform": "behance",
            "source_url": "https://www.behance.net/gallery/1/ok",
            "image_path": str(img_ok),
            "title": "OK CC-BY",
            "author": "Alice",
            "license_spdx": "CC-BY-4.0",
            "domain": "ui_web",
        },
        {
            "id": "behance_arr",
            "source_platform": "behance",
            "source_url": "https://www.behance.net/gallery/2/arr",
            "image_path": str(img_arr),
            "title": "ARR",
            "author": "Bob",
            "license_spdx": "ALL_RIGHTS_RESERVED",
            "domain": "ui_web",
        },
        {
            "id": "behance_nc",
            "source_platform": "behance",
            "source_url": "https://www.behance.net/gallery/3/nc",
            "image_path": str(img_nc),
            "title": "NC",
            "author": "Carol",
            "license_spdx": "CC-BY-NC-4.0",
            "domain": "poster_social",
        },
    ]
    in_jsonl.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")

    outdir = tmp_path / "raster_pool"
    stats = fetch_manifest(in_jsonl, outdir, include_nc=False, delay=0.0)
    assert stats["total"] == 3
    assert stats["accepted"] == 1
    assert stats["rejected_license"] == 2

    ready_rows = [json.loads(line) for line in (outdir / "manifest_ready.jsonl").read_text().splitlines() if line.strip()]
    rej_rows = [json.loads(line) for line in (outdir / "rejected_licenses.jsonl").read_text().splitlines() if line.strip()]
    assert len(ready_rows) == 1
    assert ready_rows[0]["id"] == "behance_cc_by"
    assert ready_rows[0]["license_tier"] == "permissive"
    assert len(rej_rows) == 2
    assert {r["reason_code"] for r in rej_rows} == {ReasonCode.LICENSE_NOT_PERMISSIVE.value}
