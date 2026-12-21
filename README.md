# Odyssey AI — Athena Lite

Deterministic, editable graphic design model workspace organized into three modular packages:

- **`athena_lite_data/`**: Resumable, crash-safe Python + Node.js data preparation pipeline that ingests strictly high-quality human-generated (and human-preferred) design data, compiles deterministically through Takumi (`takumi-js` + `takumi-paint` + `@takumi-rs/core`), filters only measurably broken craft (no scalar aesthetic scores), enforces 5 mandatory manual human verification gates (`A`–`E`), precomputes offline `8×8` `<vis_plan>` spatial targets, and checkpoints atomically to a private Hugging Face Dataset repo.
- **`athena_lite_model/`**: Model architecture placeholder (next phase).
- **`athena_lite_train/`**: Training & Kaggle 2×T4 execution placeholder (next phase).

## Quickstart (Data Pipeline)

```bash
source env/bin/activate
export HF_DATASET_REPO="odyssey-ai/athena-lite-data-v1"
export HF_TOKEN="hf_..."

# 1. Self-tests
pytest -v athena_lite_data/tests/test_hygiene.py
node athena_lite_data/render_worker/worker.mjs --selftest
pytest -v athena_lite_data/tests/test_worker_memory.py
pytest -v athena_lite_data/tests/test_hf_resume.py

# 2. Gate A smoke test (first 20 samples/source)
python athena_lite_data/run_pipeline.py --stage smoke --sources crello,figma2code,vectorgym,svgrepo,datikz
```
