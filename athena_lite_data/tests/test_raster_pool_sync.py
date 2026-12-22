"""Unit tests for multi-site gallery collection and temporary private HF staging sync."""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

import pytest
from PIL import Image, ImageDraw

from athena_lite_data.src.adapters.vlm_raster_to_code import MockVLMBackend, VLMRasterToCodeAdapter
from athena_lite_data.src.compile_and_verify import TakumiWorkerClient
from athena_lite_data.src.hf_ckpt import LocalMockHfApi
from athena_lite_data.src.schema import AuditLogger
from athena_lite_data.tools.behance_cc_fetch import classify_spdx_license, fetch_manifest
from athena_lite_data.tools.raster_pool_hf_sync import pull_raster_pool, push_raster_pool


def _make_img(path: Path, bg: str, accent: str, size: tuple[int, int] = (320, 320)) -> Path:
    im = Image.new("RGB", size, bg)
    d = ImageDraw.Draw(im)
    d.rounded_rectangle([32, 32, size[0] - 32, size[1] - 32], radius=16, fill=accent)
    path.parent.mkdir(parents=True, exist_ok=True)
    im.save(path, format="PNG")
    return path


def test_private_reference_license_opt_in() -> None:
    for lic in ["PRIVATE_REFERENCE", "ALL_RIGHTS_RESERVED", "REFERENCE_ONLY", "PROPRIETARY"]:
        ok_default, tier_default, _ = classify_spdx_license(lic, include_nc=False, include_private_ref=False)
        assert ok_default is False and tier_default == ""

        ok_optin, tier_optin, _ = classify_spdx_license(lic, include_nc=False, include_private_ref=True)
        assert ok_optin is True and tier_optin == "private_reference"

    # Empty, UNKNOWN, and NoDerivs remain strictly rejected even when include_private_ref=True
    for bad in ["", "UNKNOWN_CHECK_PAGE", "CC-BY-ND-4.0", "CC-BY-NC-ND-4.0"]:
        ok_bad, tier_bad, _ = classify_spdx_license(bad, include_nc=True, include_private_ref=True)
        assert ok_bad is False and tier_bad == ""


def test_fetch_manifest_multi_site_and_local_dir(tmp_path: Path) -> None:
    behance_img = _make_img(tmp_path / "b1.png", "#0f172a", "#38bdf8")
    dribbble_img = _make_img(tmp_path / "d1.png", "#1e1b4b", "#f43f5e")
    local_dir = tmp_path / "saved_refs"
    _make_img(local_dir / "hero_shot.png", "#111827", "#22c55e")
    # Exact duplicate of behance_img should be deduplicated by SHA-256
    _make_img(local_dir / "dup_of_b1.png", "#0f172a", "#38bdf8")

    b_jsonl = tmp_path / "discovered_behance.jsonl"
    b_jsonl.write_text(
        json.dumps(
            {
                "id": "behance_101",
                "source_platform": "behance",
                "source_url": "https://www.behance.net/gallery/101/test",
                "image_path": str(behance_img),
                "title": "Behance CC Hero",
                "license_spdx": "CC-BY-4.0",
                "domain": "ui_web",
            }
        )
        + "\n",
        encoding="utf-8",
    )
    d_jsonl = tmp_path / "discovered_dribbble.jsonl"
    d_jsonl.write_text(
        json.dumps(
            {
                "id": "dribbble_202",
                "source_platform": "dribbble",
                "source_url": "https://dribbble.com/shots/202-test",
                "image_path": str(dribbble_img),
                "title": "Dribbble Shot",
                "license_spdx": "PRIVATE_REFERENCE",
                "domain": "ui_web",
            }
        )
        + "\n",
        encoding="utf-8",
    )

    outdir = tmp_path / "pool"
    stats = fetch_manifest(
        input_jsonl=f"{b_jsonl},{d_jsonl}",
        local_dir=local_dir,
        outdir=outdir,
        include_private_ref=True,
        default_license="PRIVATE_REFERENCE",
        delay=0.0,
    )
    assert stats["total"] == 4
    assert stats["accepted"] == 3
    assert stats["dedup_skipped"] == 1

    rows = [json.loads(line) for line in (outdir / "manifest_ready.jsonl").read_text().splitlines() if line.strip()]
    assert len(rows) == 3
    tiers_by_platform = {r["source_platform"]: r["license_tier"] for r in rows}
    assert tiers_by_platform["behance"] == "permissive"
    assert tiers_by_platform["dribbble"] == "private_reference"
    assert tiers_by_platform["local_folder"] == "private_reference"
    for r in rows:
        assert r["image_rel_path"].startswith("images/")
        assert (outdir / r["image_rel_path"]).exists()


def test_hf_staging_push_pull_round_trip(tmp_path: Path) -> None:
    local_pool = tmp_path / "local_pool"
    img1 = _make_img(tmp_path / "src1.png", "#0f172a", "#f97316", (480, 320))
    img2 = _make_img(tmp_path / "src2.png", "#1e293b", "#38bdf8", (480, 320))

    in_jsonl = tmp_path / "discovered.jsonl"
    in_jsonl.write_text(
        "\n".join(
            [
                json.dumps(
                    {
                        "id": "behance_1",
                        "source_platform": "behance",
                        "image_path": str(img1),
                        "title": "Card 1",
                        "alt_text": "Dark navy hero card with orange button",
                        "description": "Minimalist SaaS hero card featuring crisp contrast and rounded CTA.",
                        "tags": ["saas", "dark mode", "hero"],
                        "license_spdx": "CC-BY-4.0",
                        "domain": "ui_web",
                    }
                ),
                json.dumps(
                    {
                        "id": "dribbble_2",
                        "source_platform": "dribbble",
                        "image_path": str(img2),
                        "title": "Shot 2",
                        "license_spdx": "PRIVATE_REFERENCE",
                        "domain": "ui_web",
                    }
                ),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    fetch_manifest(input_jsonl=in_jsonl, outdir=local_pool, include_private_ref=True, delay=0.0)

    mock_api = LocalMockHfApi(tmp_path / "mock_hf_hub")
    repo_id = "odyssey-ai/athena-staging-test"
    state = push_raster_pool(
        pool_dir=local_pool,
        repo_id=repo_id,
        remote_prefix="staging/raster_pool",
        bundle_size=1,
        api=mock_api,
    )
    assert state["row_count"] == 2
    assert state["image_count"] == 2
    assert len(state["bundles"]) == 2
    assert state["license_tier_counts"] == {"permissive": 1, "private_reference": 1}

    # Pull into a completely separate directory (simulating Kaggle)
    kaggle_pool = tmp_path / "kaggle_pool"
    pulled = pull_raster_pool(
        outdir=kaggle_pool,
        repo_id=repo_id,
        remote_prefix="staging/raster_pool",
        api=mock_api,
    )
    assert pulled["row_count"] == 2
    assert pulled["extracted_images"] == 2

    pulled_manifest = kaggle_pool / "manifest_ready.jsonl"
    pulled_rows = [json.loads(line) for line in pulled_manifest.read_text().splitlines() if line.strip()]
    assert len(pulled_rows) == 2
    for r in pulled_rows:
        p = Path(r["image_path"])
        assert p.exists()
        assert kaggle_pool.resolve() in p.parents

    # Verify VLMRasterToCodeAdapter reads the pulled manifest cleanly with include_private_ref=True
    dummy_html = """```html
<!DOCTYPE html>
<html><body class="m-0"><div class="w-[480px] h-[320px] bg-slate-900 text-white p-8"><h1>Demo</h1></div></body></html>
```"""
    cfg = {
        "hf_id": "local:pulled",
        "origin_type": "vlm_distilled_from_human",
        "license_tier": "permissive",
        "license_note": "test",
        "domain": "ui_web",
        "target_count": 10,
        "enable_self_repair": False,
        "min_ssim": 0.0,
    }
    audit = AuditLogger(tmp_path / "work" / "state" / "audit.jsonl")
    with TakumiWorkerClient() as worker:
        adapter = VLMRasterToCodeAdapter(
            cfg,
            manifest_path=pulled_manifest,
            workdir=tmp_path / "work",
            backend=MockVLMBackend(initial_response=dummy_html),
            include_private_ref=True,
            worker=worker,
        )
        rep = adapter.probe_schema(max_rows=3)
        assert rep.status == "ok"
        recs = [rec for _, rec in adapter.iter_records(max_samples=5, audit=audit)]
        assert len(recs) == 2
        assert {r.license_tier for r in recs} == {"permissive", "private_reference"}
        card_rec = next(r for r in recs if r.source_item_id == "behance_1")
        assert "Minimalist SaaS hero card" in card_rec.prompt
        assert "saas, dark mode, hero" in card_rec.prompt
        card_meta = json.loads(card_rec.raw_metadata_json)
        assert card_meta["source_tags"] == ["saas", "dark mode", "hero"]
        assert card_meta["source_alt_text"] == "Dark navy hero card with orange button"


@dataclass
class _FakeRepoInfo:
    private: bool


class _PublicRepoMockApi(LocalMockHfApi):
    def repo_info(self, repo_id: str, repo_type: str = "dataset") -> _FakeRepoInfo:
        return _FakeRepoInfo(private=False)


def test_hf_staging_refuses_public_repo_for_private_reference(tmp_path: Path) -> None:
    pool = tmp_path / "pool"
    img = _make_img(tmp_path / "d.png", "#111827", "#f43f5e")
    in_jsonl = tmp_path / "dribbble.jsonl"
    in_jsonl.write_text(
        json.dumps(
            {
                "id": "dribbble_priv_1",
                "source_platform": "dribbble",
                "image_path": str(img),
                "title": "Private Ref Shot",
                "license_spdx": "PRIVATE_REFERENCE",
                "domain": "ui_web",
            }
        )
        + "\n",
        encoding="utf-8",
    )
    fetch_manifest(input_jsonl=in_jsonl, outdir=pool, include_private_ref=True, delay=0.0)

    pub_api = _PublicRepoMockApi(tmp_path / "pub_hub")
    with pytest.raises(PermissionError, match="PUBLIC"):
        push_raster_pool(
            pool_dir=pool,
            repo_id="someone/public-repo",
            remote_prefix="staging/raster_pool",
            api=pub_api,
        )
