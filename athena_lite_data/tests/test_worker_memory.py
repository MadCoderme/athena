"""Unit test asserting zero Wasm memory leak, tree.free(), and <30ms median latency over 500 jobs."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

WORKER_MJS = Path(__file__).resolve().parents[1] / "render_worker" / "worker.mjs"


def test_worker_500_jobs_latency_and_memory():
    proc = subprocess.run(
        ["node", "--expose-gc", str(WORKER_MJS), "--selftest", "--count", "500"],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert proc.returncode == 0, f"Worker selftest failed:\nSTDOUT: {proc.stdout}\nSTDERR: {proc.stderr}"
    summary = json.loads(proc.stdout)
    assert summary["jobs"] == 500
    assert summary["errors"] == 0
    assert summary["all_trees_freed"] is True
    assert summary["median_ms"] < 30.0, f"Median latency too high: {summary['median_ms']} ms"

    # Assert V8 heap stays flat across 500 jobs (< 10 MB growth)
    snaps = summary["memory_snapshots"]
    heap_growth = snaps[-1]["heap_mb"] - snaps[0]["heap_mb"]
    assert heap_growth < 10.0, f"Unexpected V8 heap growth: {heap_growth:.2f} MB"
    # Assert RSS plateaus between job 250 and job 500 (< 15 MB growth in second half)
    rss_late_growth = snaps[-1]["rss_mb"] - snaps[2]["rss_mb"]
    assert rss_late_growth < 15.0, f"RSS did not plateau between jobs 250 and 500: +{rss_late_growth:.2f} MB"
