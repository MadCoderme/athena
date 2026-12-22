"""Unit tests for the mandatory `ODYSSEY #E63946` vision-projector smoke test & GGUF selector."""

from __future__ import annotations

import io
import json
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

import numpy as np
import pytest
from PIL import Image

from athena_master_study.src.server_manager import (
    VisionSmokeTestError,
    make_vision_smoke_png,
    run_vision_smoke_test,
    select_gguf_and_mmproj,
)


def _start_mock_server(reply_text: str) -> tuple[HTTPServer, str]:
    class _Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:  # noqa: N802
            length = int(self.headers.get("Content-Length", "0"))
            _ = self.rfile.read(length)
            body = json.dumps(
                {
                    "choices": [{"message": {"role": "assistant", "content": reply_text}}],
                    "usage": {"prompt_tokens": 120, "completion_tokens": 16},
                    "timings": {"prompt_per_second": 410.5, "predicted_per_second": 38.2},
                }
            ).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format: str, *args: object) -> None:  # noqa: A002
            return

    srv = HTTPServer(("127.0.0.1", 0), _Handler)
    port = srv.server_address[1]
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, f"http://127.0.0.1:{port}"


def test_smoke_png_colors_and_dimensions() -> None:
    png = make_vision_smoke_png(384, 192)
    im = Image.open(io.BytesIO(png)).convert("RGB")
    assert im.size == (384, 192)
    arr = np.asarray(im)
    # Corner pixel is #1D3557 (29, 53, 87)
    assert tuple(arr[4, 4]) == (0x1D, 0x35, 0x57)
    # Bottom accent bar has #E63946 (230, 57, 70)
    assert tuple(arr[192 - 20, 192]) == (0xE6, 0x39, 0x46)


def test_vision_smoke_passes_and_fails_loudly_on_broken_mmproj() -> None:
    srv_ok, url_ok = _start_mock_server("The image displays the word ODYSSEY in red on a dark blue background.")
    try:
        rep = run_vision_smoke_test(url_ok)
        assert rep["passed"] is True
        assert rep["prefill_tok_s"] == 410.5
        assert rep["decode_tok_s"] == 38.2
    finally:
        srv_ok.shutdown()

    srv_bad, url_bad = _start_mock_server("<unused49> I cannot see any text or colors.")
    try:
        with pytest.raises(VisionSmokeTestError, match="VISION SMOKE TEST FAILED"):
            run_vision_smoke_test(url_bad)
    finally:
        srv_bad.shutdown()


def test_select_gguf_and_mmproj_dynamic() -> None:
    files = [
        "README.md",
        "gemma-4-26B-A4B-it-Q4_0.gguf",
        "gemma-4-26B-A4B-it-Q4_K_M.gguf",
        "mmproj-gemma-4-26B-A4B-it-F16.gguf",
    ]
    model_f, mmproj_f = select_gguf_and_mmproj(files, ["Q4_K_M", "Q4_0"], ["mmproj", "F16"])
    assert model_f == "gemma-4-26B-A4B-it-Q4_K_M.gguf"
    assert mmproj_f == "mmproj-gemma-4-26B-A4B-it-F16.gguf"
