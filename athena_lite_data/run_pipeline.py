#!/usr/bin/env python3
"""Odyssey AI — Athena Lite resumable data preparation pipeline CLI orchestrator."""

from __future__ import annotations

import argparse
import json
import os
import random
import sys
from pathlib import Path
from typing import Any, Optional

import numpy as np
import pyarrow.parquet as pq
import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from athena_lite_data.src.adapters.aescode import AesCodeAdapter
from athena_lite_data.src.adapters.code_replay import CodeReplayAdapter
from athena_lite_data.src.adapters.crello import CrelloAdapter
from athena_lite_data.src.adapters.datikz_human import DaTikZHumanAdapter
from athena_lite_data.src.adapters.figma2code import Figma2CodeAdapter
from athena_lite_data.src.adapters.modern_ui_repo import ModernUIRepoAdapter
from athena_lite_data.src.adapters.svg_human import SAgogeAdapter, SVGRepoAdapter, WikipediaSVGAdapter
from athena_lite_data.src.adapters.tailwind_oss import TailwindOSSAdapter
from athena_lite_data.src.adapters.vectorgym import VectorGymAdapter
from athena_lite_data.src.adapters.vlm_raster_to_code import VLMRasterToCodeAdapter
from athena_lite_data.src.adapters.web_section_extractor import WebSectionExtractorAdapter
from athena_lite_data.src.adapters.webcode_human import WebCode2MAdapter
from athena_lite_data.src.adapters.webdev_pref import WebDevPreferenceAdapter
from athena_lite_data.src.canonicalize import TokenCounter
from athena_lite_data.src.compile_and_verify import TakumiWorkerClient, compile_and_verify_records
from athena_lite_data.src.dedup_split import assign_splits_and_lock_eval, deduplicate_records
from athena_lite_data.src.hf_ckpt import HFCheckpointManager, atomic_write_parquet
from athena_lite_data.src.pack_shards import pack_final_shards
from athena_lite_data.src.progress import ProgressTracker, is_kaggle, log
from athena_lite_data.src.review_ui import (
    apply_human_decisions,
    write_gate_a_smoke_sheet,
    write_gate_b_quarantine_audit,
    write_gate_c_contact_sheets,
    write_gate_d_vis_targets_sheet,
    write_gate_e_final_audit,
)
from athena_lite_data.src.schema import AuditLogger, Bucket, CanonicalRecord, records_to_table, table_to_records
from athena_lite_data.src.synthetic_critique import generate_critique_pairs
from athena_lite_data.src.vis_targets import compute_vis_targets

PKG_DIR = Path(__file__).resolve().parent
DEFAULT_CONFIG = PKG_DIR / "configs" / "athena_lite_data.yaml"
DEFAULT_FONTS_MANIFEST = PKG_DIR / "configs" / "fonts_manifest.json"
DEFAULT_STYLE_TAXONOMY = PKG_DIR / "configs" / "style_taxonomy.yaml"


def _seed_everything(seed: int) -> None:
    random.seed(seed)
    np.random.seed(seed)


def _build_adapter(
    name: str,
    cfg_sources: dict[str, Any],
    seed: int,
    token: Optional[str],
    include_nc: bool,
    workdir: Optional[Path] = None,
    modern_ui_dirs: Optional[list[str]] = None,
    tailwind_oss_dirs: Optional[list[str]] = None,
    clone_tailwind_oss: bool = False,
    seed_urls_path: Optional[str] = None,
    raster_manifest_path: Optional[str] = None,
    vlm_backend: Optional[str] = None,
    vlm_model: Optional[str] = None,
    vlm_no_repair: bool = False,
    vlm_min_ssim: Optional[float] = None,
    include_private_ref: bool = False,
):
    sc = cfg_sources[name]
    cls_map = {
        "figma2code": Figma2CodeAdapter,
        "vectorgym": VectorGymAdapter,
        "sagoge": SAgogeAdapter,
        "svgrepo": SVGRepoAdapter,
        "datikz": DaTikZHumanAdapter,
        "webcode2m": WebCode2MAdapter,
        "webdev_pref": WebDevPreferenceAdapter,
        "aescode": AesCodeAdapter,
        "code_replay": CodeReplayAdapter,
    }
    if name == "crello":
        return CrelloAdapter(sc, seed=seed, token=token, assets_dir=(workdir / "assets" / "crello") if workdir else None)
    if name == "modern_ui_repo":
        return ModernUIRepoAdapter(sc, seed=seed, token=token, local_dirs=modern_ui_dirs or None)
    if name == "tailwind_oss":
        return TailwindOSSAdapter(
            sc,
            seed=seed,
            token=token,
            local_dirs=tailwind_oss_dirs or None,
            repos_root=(workdir / "repos") if workdir else None,
            auto_clone=clone_tailwind_oss or bool(sc.get("auto_clone", False)),
        )
    if name == "web_section_extractor":
        return WebSectionExtractorAdapter(sc, seed=seed, token=token, seed_urls_path=seed_urls_path or None, workdir=workdir)
    if name == "vlm_raster_to_code":
        return VLMRasterToCodeAdapter(
            sc,
            seed=seed,
            token=token,
            manifest_path=raster_manifest_path or None,
            workdir=workdir,
            backend_override=vlm_backend or None,
            model_override=vlm_model or None,
            enable_self_repair=(False if vlm_no_repair else None),
            min_ssim=vlm_min_ssim,
            include_nc=include_nc,
            include_private_ref=include_private_ref or None,
        )
    if name == "wikipedia_svg":
        return WikipediaSVGAdapter(sc, seed=seed, token=token, include_nc=include_nc)
    if name not in cls_map:
        raise ValueError(f"Unknown source adapter: {name}")
    return cls_map[name](sc, seed=seed, token=token)


def _load_styles() -> Optional[list[dict[str, Any]]]:
    if not DEFAULT_STYLE_TAXONOMY.exists():
        return None
    data = yaml.safe_load(DEFAULT_STYLE_TAXONOMY.read_text(encoding="utf-8"))
    out = []
    for s in data.get("styles") or []:
        if s.get("shortcut"):
            out.append({"id": s["id"], "label": s["label"], "shortcut": str(s["shortcut"])})
    return out or None


def _save_records_parquet(path: Path, records: list[CanonicalRecord]) -> None:
    atomic_write_parquet(path, records_to_table(records))


def _load_records_parquet(path: Path) -> list[CanonicalRecord]:
    if not path.exists():
        return []
    return table_to_records(pq.read_table(path))


def main() -> int:
    ap = argparse.ArgumentParser(description="Odyssey AI — Athena Lite data preparation pipeline")
    ap.add_argument("--config", type=str, default=str(DEFAULT_CONFIG))
    ap.add_argument("--workdir", type=str, default=str(REPO_ROOT / "work"))
    ap.add_argument(
        "--stage",
        type=str,
        default="smoke",
        choices=["smoke", "ingest_compile", "dedup", "vis_targets", "pack", "status"],
    )
    ap.add_argument("--sources", type=str, default="", help="Comma-separated subset of source names")
    ap.add_argument("--modern-ui-dir", type=str, default="", help="Comma-separated local MIT/Apache-2.0 HTML+Tailwind UI directories")
    ap.add_argument("--tailwind-oss-dir", type=str, default="", help="Comma-separated local Tailwind OSS repo/component directories")
    ap.add_argument("--clone-tailwind-oss", action="store_true", help="Shallow-clone hyperui/tailblocks/flowbite/play-tailwind into <workdir>/repos")
    ap.add_argument("--seed-urls", type=str, default="", help="Path to seed_urls.txt for Playwright web_section_extractor")
    ap.add_argument("--raster-manifest", type=str, default="", help="Path to manifest_ready.jsonl for vlm_raster_to_code")
    ap.add_argument("--vlm-backend", type=str, default="", choices=["", "auto", "local", "api"], help="VLM backend override for vlm_raster_to_code")
    ap.add_argument("--vlm-model", type=str, default="", help="Optional VLM model ID override (local HF ID or API model)")
    ap.add_argument("--vlm-no-repair", action="store_true", help="Disable 1-shot visual self-repair in vlm_raster_to_code")
    ap.add_argument("--vlm-min-ssim", type=float, default=None, help="Override SSIM acceptance floor for vlm_raster_to_code")
    ap.add_argument("--samples-per-source", type=int, default=0, help="Override cap per source")
    ap.add_argument("--log-every", type=int, default=0, help="Progress log cadence (non-TTY/Kaggle mode)")
    ap.add_argument("--max-scan-multiplier", type=int, default=25, help="Max rows scanned per requested sample before stopping a sparse stream")
    ap.add_argument("--include-nc", action="store_true", help="Enable cc-by-nc-4.0 research-only datasets")
    ap.add_argument(
        "--include-private-ref",
        action="store_true",
        help="Allow private_reference raster designs (e.g., Dribbble/Awwwards) in vlm_raster_to_code — kept strictly segregated as license_tier=private_reference",
    )
    ap.add_argument("--compile-odyssey-gfx", action="store_true", help="Enable optional Catmull-Rom spline refit")
    ap.add_argument("--dry-run", action="store_true", help="Run small live smoke pass without full ingest")
    ap.add_argument("--no-upload", action="store_true", help="Disable Hugging Face Hub uploads (local state only)")
    ap.add_argument("--resume", action="store_true", help="Resume from remote/local manifest + cursor")
    ap.add_argument("--approve-gate", type=str, default="", choices=["", "A", "B", "C", "D", "E"])
    ap.add_argument("--decisions", type=str, default="", help="Path to exported human_decisions_<GATE>.json")
    ap.add_argument("--push-final", action="store_true", help="Upload final/ shards after Gate E approval")
    ap.add_argument("--prune-uploaded-raw", action="store_true", help="Remove raw_parsed shards after verified commit")
    ap.add_argument("--force", action="store_true", help="Allow overwriting approved gates or final/ shards")
    args = ap.parse_args()

    cfg = yaml.safe_load(Path(args.config).read_text(encoding="utf-8"))
    seed = int(cfg.get("seed", 42))
    _seed_everything(seed)

    workdir = Path(args.workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    reviews_dir = workdir / "reviews"
    reviews_dir.mkdir(parents=True, exist_ok=True)
    audit = AuditLogger(workdir / "state" / "audit.jsonl")

    ckpt = HFCheckpointManager(
        workdir=workdir,
        config=cfg,
        fonts_manifest_path=DEFAULT_FONTS_MANIFEST,
        no_upload=args.no_upload,
        force=args.force,
    )

    if args.resume:
        ckpt.resume_from_remote()

    # Handle explicit human gate approval
    if args.approve_gate:
        ckpt.approve_gate(args.approve_gate, decisions_path=args.decisions or None)
        log(f"[GATE APPROVED] Gate {args.approve_gate} marked approved.")
        # Apply decisions onto compiled records if present
        compiled_path = workdir / "compiled" / "all_compiled.parquet"
        if args.decisions and compiled_path.exists():
            recs = _load_records_parquet(compiled_path)
            recs, counts = apply_human_decisions(recs, args.decisions)
            _save_records_parquet(compiled_path, recs)
            log(f"[DECISIONS APPLIED] {counts}")
        if args.stage == "smoke" and args.approve_gate == "A" and not args.resume:
            sys.stdout.flush()
            sys.stderr.flush()
            return 0

    if args.stage == "status":
        print(json.dumps(ckpt.manifest, indent=2), flush=True)
        return 0

    # Resolve enabled sources
    cfg_sources = cfg["sources"]
    if args.sources:
        selected = [s.strip() for s in args.sources.split(",") if s.strip()]
    else:
        selected = [k for k, v in cfg_sources.items() if v.get("enabled", False) or (k == "wikipedia_svg" and args.include_nc)]
    if args.include_nc and "wikipedia_svg" not in selected:
        selected.append("wikipedia_svg")

    log_every = args.log_every or (10 if args.stage == "smoke" else 100)
    log(
        f"=== Athena Lite Data Pipeline | stage={args.stage} | sources={selected} | "
        f"workdir={workdir} | repo={ckpt.repo_id or 'local-only'} | seed={seed} | "
        f"fonts_sha256={ckpt.font_pack_sha256[:12]} | kaggle={is_kaggle()} ==="
    )

    token = os.environ.get(cfg.get("hf_token_env", "HF_TOKEN")) or None
    modern_ui_dirs = [p.strip() for p in args.modern_ui_dir.split(",") if p.strip()]
    tailwind_oss_dirs = [p.strip() for p in args.tailwind_oss_dir.split(",") if p.strip()]
    styles = _load_styles()
    tok_counter = TokenCounter(cfg.get("tokenizer_id", "Qwen/Qwen3-VL-2B-Instruct"), allow_fallback=True)
    log(f"[tokenizer] id={tok_counter.tokenizer_id} fallback={tok_counter.using_fallback}")
    compiled_path = workdir / "compiled" / "all_compiled.parquet"

    # ------------------------------------------------------------------
    # Stage: smoke (Gate A)
    # ------------------------------------------------------------------
    if args.stage == "smoke":
        per_src = args.samples_per_source or (10 if args.dry_run else int(cfg.get("smoke_samples_per_source", 20)))
        all_recs: list[CanonicalRecord] = []
        probe_reports: list[dict[str, Any]] = []
        with TakumiWorkerClient(
            recycle_every=int(cfg.get("worker_recycle_every", 2000)),
            timeout_ms=int(cfg.get("worker_timeout_ms", 5000)),
        ) as worker:
            for src_i, src_name in enumerate(selected, start=1):
                log(f"\n[SOURCE {src_i}/{len(selected)}] {src_name} — probing schema (target={per_src} samples)...")
                adapter = _build_adapter(
                    src_name, cfg_sources, seed, token, args.include_nc,
                    workdir=workdir, modern_ui_dirs=modern_ui_dirs,
                    tailwind_oss_dirs=tailwind_oss_dirs, clone_tailwind_oss=args.clone_tailwind_oss,
                    seed_urls_path=args.seed_urls or None,
                    raster_manifest_path=args.raster_manifest or None,
                    vlm_backend=args.vlm_backend or None,
                    vlm_model=args.vlm_model or None,
                    vlm_no_repair=args.vlm_no_repair,
                    vlm_min_ssim=args.vlm_min_ssim,
                    include_private_ref=args.include_private_ref,
                )
                rep = adapter.probe_schema(max_rows=3)
                probe_reports.append(rep.to_dict())
                if rep.status != "ok":
                    log(f"[SKIP SOURCE] {src_name} ({adapter.hf_id}): status={rep.status} error={rep.error[:180]}")
                    continue
                batch: list[CanonicalRecord] = []
                max_scan = max(per_src * args.max_scan_multiplier, per_src + 50)
                stream = adapter.iter_records(max_samples=per_src, audit=audit)
                with ProgressTracker(f"[ingest:{src_name}]", total=per_src, unit="sample", log_every=max(1, min(log_every, per_src))) as pbar:
                    try:
                        for row_idx, rec in stream:
                            batch.append(rec)
                            pbar.update(1, {"scanned": row_idx + 1, "collected": len(batch)})
                            if len(batch) >= per_src or (row_idx + 1) >= max_scan:
                                break
                    finally:
                        if hasattr(stream, "close"):
                            stream.close()
                    pbar.close(f"collected {len(batch)}/{per_src} samples")
                verified = compile_and_verify_records(
                    batch,
                    workdir=workdir,
                    cfg=cfg,
                    worker=worker,
                    token_counter=tok_counter,
                    audit=audit,
                    compile_odyssey_gfx=args.compile_odyssey_gfx,
                    make_paint_overlay=True,
                    progress_desc=f"[compile:{src_name}]",
                    log_every=max(1, min(log_every, max(1, len(batch)))),
                )
                all_recs.extend(verified)

        _save_records_parquet(compiled_path, all_recs)
        (workdir / "state" / "schema_probes.json").write_text(json.dumps(probe_reports, indent=2), encoding="utf-8")
        sheet = write_gate_a_smoke_sheet(all_recs, workdir, reviews_dir / "gate_A_smoke_sheet.html", styles=styles)
        ckpt.record_gate_ready("A", [sheet])
        log(f"\n[STOP_FOR_HUMAN] Gate A smoke sheet written: {sheet}")
        log(f"  Total compiled: {len(all_recs)} | Accepted: {sum(1 for r in all_recs if r.bucket == Bucket.ACCEPTED.value)}")
        log("  Unlock with: python athena_lite_data/run_pipeline.py --approve-gate A --stage ingest_compile --resume")
        sys.stdout.flush()
        sys.stderr.flush()
        return 0

    # ------------------------------------------------------------------
    # Stage: ingest_compile (requires Gate A -> emits Gate B)
    # ------------------------------------------------------------------
    if args.stage == "ingest_compile":
        ckpt.require_gate_approved("A")
        all_recs = []
        with TakumiWorkerClient(
            recycle_every=int(cfg.get("worker_recycle_every", 2000)),
            timeout_ms=int(cfg.get("worker_timeout_ms", 5000)),
        ) as worker:
            for src_i, src_name in enumerate(selected, start=1):
                adapter = _build_adapter(
                    src_name, cfg_sources, seed, token, args.include_nc,
                    workdir=workdir, modern_ui_dirs=modern_ui_dirs,
                    tailwind_oss_dirs=tailwind_oss_dirs, clone_tailwind_oss=args.clone_tailwind_oss,
                    seed_urls_path=args.seed_urls or None,
                    raster_manifest_path=args.raster_manifest or None,
                    vlm_backend=args.vlm_backend or None,
                    vlm_model=args.vlm_model or None,
                    vlm_no_repair=args.vlm_no_repair,
                    vlm_min_ssim=args.vlm_min_ssim,
                    include_private_ref=args.include_private_ref,
                )
                cur = ckpt.get_source_cursor(src_name) if args.resume else {"row_idx": -1, "shard_idx": 0, "total_processed": 0}
                skip = int(cur.get("row_idx", -1)) + 1
                cap = args.samples_per_source or int(cfg_sources[src_name].get("target_count", 1000))
                log(f"\n[SOURCE {src_i}/{len(selected)}] {src_name} — skip={skip} target={cap}...")
                rep = adapter.probe_schema(max_rows=3)
                if rep.status != "ok":
                    log(f"[SKIP SOURCE] {src_name}: {rep.status}")
                    continue

                shard_buf: list[CanonicalRecord] = []
                shard_idx = int(cur.get("shard_idx", 0))
                total_proc = int(cur.get("total_processed", 0))
                last_row_idx = skip - 1
                stream = adapter.iter_records(max_samples=cap, skip_rows=skip, audit=audit)
                with ProgressTracker(f"[ingest:{src_name}]", total=cap, unit="sample", log_every=log_every) as pbar:
                    try:
                        for row_idx, rec in stream:
                            shard_buf.append(rec)
                            last_row_idx = row_idx
                            total_proc += 1
                            pbar.update(1, {"row": row_idx, "shard": shard_idx, "buf": len(shard_buf)})
                            if ckpt.should_checkpoint(len(shard_buf)):
                                verified = compile_and_verify_records(
                                    shard_buf, workdir, cfg, worker, tok_counter, audit,
                                    compile_odyssey_gfx=args.compile_odyssey_gfx,
                                    progress_desc=f"[compile:{src_name}#s{shard_idx:04d}]",
                                    log_every=log_every,
                                )
                                rel = f"compiled/shards/{src_name}_{shard_idx:04d}.parquet"
                                lp = workdir / rel
                                _save_records_parquet(lp, verified)
                                ckpt.commit_shard("ingest_compile", rel, lp, len(verified), (src_name, shard_idx + 1, last_row_idx, total_proc))
                                all_recs.extend(verified)
                                shard_buf = []
                                shard_idx += 1
                    finally:
                        if hasattr(stream, "close"):
                            stream.close()
                    pbar.close(f"total_processed={total_proc} shards={shard_idx + (1 if shard_buf else 0)}")
                if shard_buf:
                    verified = compile_and_verify_records(
                        shard_buf, workdir, cfg, worker, tok_counter, audit,
                        compile_odyssey_gfx=args.compile_odyssey_gfx,
                        progress_desc=f"[compile:{src_name}#s{shard_idx:04d}]",
                        log_every=log_every,
                    )
                    rel = f"compiled/shards/{src_name}_{shard_idx:04d}.parquet"
                    lp = workdir / rel
                    _save_records_parquet(lp, verified)
                    ckpt.commit_shard("ingest_compile", rel, lp, len(verified), (src_name, shard_idx + 1, last_row_idx, total_proc))
                    all_recs.extend(verified)

        _save_records_parquet(compiled_path, all_recs)
        if args.prune_uploaded_raw:
            removed = ckpt.prune_uploaded_raw()
            log(f"[prune] removed {removed} verified local raw_parsed shard(s)")
        quarantined = [r for r in all_recs if r.bucket != Bucket.ACCEPTED.value]
        sheet_b = write_gate_b_quarantine_audit(
            quarantined, workdir, reviews_dir / "gate_B_quarantine_audit.html",
            samples_per_reason=int(cfg.get("gate_b_samples_per_reason", 100)),
            styles=styles,
        )
        ckpt.record_gate_ready("B", [sheet_b])
        log(f"\n[STOP_FOR_HUMAN] Gate B quarantine audit written: {sheet_b} (quarantined={len(quarantined)})")
        sys.stdout.flush()
        sys.stderr.flush()
        return 0

    # ------------------------------------------------------------------
    # Stage: dedup (requires Gate B -> emits Gate C)
    # ------------------------------------------------------------------
    if args.stage == "dedup":
        ckpt.require_gate_approved("B")
        recs = _load_records_parquet(compiled_path)
        log(f"[dedup] loaded {len(recs)} compiled records")
        recs = deduplicate_records(recs, workdir, cfg.get("dedup", {}), audit=audit, log_every=log_every)
        recs, split_rep = assign_splits_and_lock_eval(
            recs,
            eval_blind_count=int(cfg.get("eval_blind_count", 60)),
            seed=seed,
            phash_max_hamming=int(cfg.get("dedup", {}).get("phash_max_hamming", 4)),
        )
        _save_records_parquet(compiled_path, recs)
        (workdir / "state" / "split_report.json").write_text(json.dumps(split_rep, indent=2), encoding="utf-8")
        sheets = write_gate_c_contact_sheets(
            recs, workdir, reviews_dir,
            per_page=int(cfg.get("gate_c_samples_per_page", 100)),
            styles=styles,
        )
        ckpt.record_gate_ready("C", sheets)
        log(f"\n[STOP_FOR_HUMAN] Gate C contact sheets written ({len(sheets)} files).")
        sys.stdout.flush()
        sys.stderr.flush()
        return 0

    # ------------------------------------------------------------------
    # Stage: vis_targets (requires Gate C -> emits Gate D)
    # ------------------------------------------------------------------
    if args.stage == "vis_targets":
        ckpt.require_gate_approved("C")
        recs = _load_records_parquet(compiled_path)
        log(f"[vis_targets] loaded {len(recs)} records")
        summary, vis_cards = compute_vis_targets(recs, workdir, cfg, use_vision_tower=True)
        (workdir / "state" / "vis_targets_summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
        sheet_d = write_gate_d_vis_targets_sheet(vis_cards, reviews_dir / "gate_D_vis_targets.html", styles=styles)
        ckpt.record_gate_ready("D", [sheet_d])
        log(f"\n[STOP_FOR_HUMAN] Gate D vis-target audit written: {sheet_d}")
        sys.stdout.flush()
        sys.stderr.flush()
        return 0

    # ------------------------------------------------------------------
    # Stage: pack (requires Gate D -> emits Gate E; pushes final/ if Gate E approved + --push-final)
    # ------------------------------------------------------------------
    if args.stage == "pack":
        ckpt.require_gate_approved("D")
        recs = _load_records_parquet(compiled_path)
        log(f"[pack] loaded {len(recs)} records")
        critique_pairs = generate_critique_pairs(
            recs,
            target_count=int(cfg.get("critique", {}).get("target_count", 1500)),
            seed=seed,
        )
        paths, stats, stats_md = pack_final_shards(recs, critique_pairs, workdir)
        sheet_e = write_gate_e_final_audit(
            [r for r in recs if r.split_assigned == "eval_60_blind"] or recs[:60],
            stats_md,
            workdir,
            reviews_dir / "gate_E_final_audit.html",
            styles=styles,
        )
        if not ckpt.is_gate_approved("E"):
            ckpt.record_gate_ready("E", [sheet_e, paths["stats_report"]])
            log(f"\n[STOP_FOR_HUMAN] Gate E final audit written: {sheet_e}")
            sys.stdout.flush()
            sys.stderr.flush()
            return 0
        if args.push_final:
            for name, lp in paths.items():
                rel = str(lp.relative_to(workdir))
                ckpt.commit_shard("final", rel, lp, stats["accepted_records"])
            log("[PUSHED] Verified final/ shards committed to Hugging Face Hub.")
        sys.stdout.flush()
        sys.stderr.flush()
        return 0

    sys.stdout.flush()
    sys.stderr.flush()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
