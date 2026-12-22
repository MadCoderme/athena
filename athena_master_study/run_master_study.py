#!/usr/bin/env python3
"""CLI entry point for the Kaggle 2x T4 Open-Weight VLM Master Study Pipeline."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from athena_master_study.src.pipeline import run_master_study_pipeline

PKG_DIR = Path(__file__).resolve().parent
DEFAULT_MODELS_CFG = PKG_DIR / "configs" / "vlm_models.yaml"
DEFAULT_STUDY_CFG = PKG_DIR / "configs" / "study_config.yaml"


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Odyssey AI — Athena Lite Kaggle 2xT4 Open-Weight VLM Master Study Pipeline"
    )
    ap.add_argument("--input-dir", type=str, default="", help="Folder of reference images (or auto-pull from HF)")
    ap.add_argument("--workdir", type=str, default="", help="Output workdir for renders, shards, reviews")
    ap.add_argument("--model", type=str, default="", help="Single model preset (e.g. gemma4_26b)")
    ap.add_argument(
        "--compare-models",
        type=str,
        default="",
        help="Comma-separated presets for bake-off (e.g. gemma4_26b,qwen38_27b,gemma4_31b)",
    )
    ap.add_argument("--limit", type=int, default=0, help="Limit number of reference images")
    ap.add_argument("--max-turns", type=int, default=2, choices=[1, 2, 3], help="Max VLM turns per design")
    ap.add_argument(
        "--turn2-mode",
        type=str,
        default="auto",
        choices=["auto", "always", "never"],
        help="Turn-2 execution mode: auto (only on v1 hygiene defects), always, or never",
    )
    ap.add_argument(
        "--parallel",
        type=int,
        default=0,
        help="Override llama-server --parallel slots & Turn-1 worker concurrency (0 = config default)",
    )
    ap.add_argument("--resume", action="store_true", help="Resume from HF/local cursor.json")
    ap.add_argument("--no-upload", action="store_true", help="Disable HF Hub uploads")
    ap.add_argument(
        "--no-split-multi",
        action="store_true",
        help="Disable automatic multi-design collage detection & cropping",
    )
    ap.add_argument(
        "--pull-from-hf",
        action="store_true",
        help="Fetch staged reference design images from private HF Dataset repo first",
    )
    ap.add_argument("--hf-repo-id", type=str, default="", help="Override HF_DATASET_REPO")
    ap.add_argument(
        "--hf-raster-prefix",
        type=str,
        default="",
        help="Remote prefix for staged raster pool (default: staging/raster_pool)",
    )
    ap.add_argument("--models-config", type=str, default=str(DEFAULT_MODELS_CFG))
    ap.add_argument("--study-config", type=str, default=str(DEFAULT_STUDY_CFG))
    args = ap.parse_args()

    models_cfg = yaml.safe_load(Path(args.models_config).read_text(encoding="utf-8"))
    study_cfg = yaml.safe_load(Path(args.study_config).read_text(encoding="utf-8"))

    if args.compare_models:
        model_keys = [m.strip() for m in args.compare_models.split(",") if m.strip()]
    elif args.model:
        model_keys = [args.model.strip()]
    else:
        model_keys = [str(models_cfg.get("default_model", "gemma4_26b"))]

    input_dir = Path(args.input_dir or study_cfg.get("input_dir", "work/raster_pool/images"))
    workdir = Path(args.workdir or study_cfg.get("workdir", "work/master_study"))

    result = run_master_study_pipeline(
        input_dir=input_dir,
        model_keys=model_keys,
        models_cfg=models_cfg,
        study_cfg=study_cfg,
        workdir=workdir,
        limit=args.limit,
        max_turns=args.max_turns,
        turn2_mode=args.turn2_mode,
        parallel_override=(args.parallel if args.parallel > 0 else None),
        resume=args.resume,
        no_upload=args.no_upload,
        pull_from_hf=args.pull_from_hf,
        hf_repo_id=args.hf_repo_id,
        hf_raster_prefix=args.hf_raster_prefix,
        split_multi=(False if args.no_split_multi else None),
    )
    print(json.dumps(result, indent=2), flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
