"""Kaggle-notebook-friendly live progress tracker (TTY tqdm + flushed periodic lines)."""

from __future__ import annotations

import os
import sys
import time
from datetime import datetime
from typing import Any, Optional

try:
    from tqdm import tqdm
except ImportError:  # pragma: no cover
    tqdm = None  # type: ignore[assignment]


def is_kaggle() -> bool:
    return bool(os.environ.get("KAGGLE_KERNEL_RUN_TYPE") or os.environ.get("KAGGLE_URL_BASE"))


def is_interactive_tty() -> bool:
    if is_kaggle():
        return False
    return bool(getattr(sys.stdout, "isatty", lambda: False)())


def _fmt_duration(seconds: float) -> str:
    s = max(0, int(round(seconds)))
    h, rem = divmod(s, 3600)
    m, sec = divmod(rem, 60)
    if h > 0:
        return f"{h}h{m:02d}m{sec:02d}s"
    if m > 0:
        return f"{m}m{sec:02d}s"
    return f"{sec}s"


def log(msg: str) -> None:
    """Print a timestamped, immediately flushed log line."""
    ts = datetime.now().strftime("%H:%M:%S")
    print(f"[{ts}] {msg}", flush=True)


def _fmt_postfix(postfix: Optional[dict[str, Any]]) -> str:
    if not postfix:
        return ""
    parts = [f"{k}={v}" for k, v in postfix.items()]
    return " | " + " ".join(parts)


class ProgressTracker:
    """Unified progress reporter for interactive terminals AND Kaggle non-TTY logs."""

    def __init__(
        self,
        desc: str,
        total: Optional[int] = None,
        unit: str = "item",
        log_every: int = 25,
        disable: bool = False,
    ):
        self.desc = desc
        self.total = total
        self.unit = unit
        self.log_every = max(1, int(log_every))
        self.disable = disable
        self.count = 0
        self._start = time.monotonic()
        self._last_log = 0.0
        self._last_postfix: dict[str, Any] = {}
        self._closed = False
        self._use_tqdm = (not disable) and (tqdm is not None) and is_interactive_tty()
        self._pbar = None
        if self._use_tqdm:
            self._pbar = tqdm(
                total=total,
                desc=desc,
                unit=unit,
                file=sys.stdout,
                dynamic_ncols=True,
                mininterval=0.5,
            )

    def _emit_line(self, force: bool = False) -> None:
        if self.disable or self._use_tqdm:
            return
        now = time.monotonic()
        should = force or self.count == 1 or (self.count % self.log_every == 0) or (now - self._last_log >= 15.0)
        if not should:
            return
        elapsed = max(1e-6, now - self._start)
        rate = self.count / elapsed
        if self.total and self.total > 0:
            pct = 100.0 * min(self.count, self.total) / self.total
            eta = (self.total - self.count) / rate if rate > 0 and self.count < self.total else 0.0
            body = (
                f"{self.desc}: {self.count}/{self.total} ({pct:5.1f}%) | "
                f"{rate:.1f} {self.unit}/s | elapsed {_fmt_duration(elapsed)} | eta {_fmt_duration(eta)}"
            )
        else:
            body = f"{self.desc}: {self.count} {self.unit} | {rate:.1f} {self.unit}/s | elapsed {_fmt_duration(elapsed)}"
        log(body + _fmt_postfix(self._last_postfix))
        self._last_log = now

    def update(self, n: int = 1, postfix: Optional[dict[str, Any]] = None) -> None:
        self.count += n
        if postfix is not None:
            self._last_postfix = postfix
        if self.disable:
            return
        if self._use_tqdm and self._pbar is not None:
            if postfix:
                self._pbar.set_postfix(postfix, refresh=False)
            self._pbar.update(n)
        else:
            self._emit_line()

    def set_postfix(self, postfix: dict[str, Any]) -> None:
        self._last_postfix = postfix
        if self._use_tqdm and self._pbar is not None:
            self._pbar.set_postfix(postfix, refresh=False)

    def close(self, summary: Optional[str] = None) -> None:
        if self._closed:
            return
        self._closed = True
        if self._use_tqdm and self._pbar is not None:
            self._pbar.close()
        elif not self.disable and self.count > 0:
            self._emit_line(force=True)
        if summary and not self.disable:
            log(f"{self.desc} DONE — {summary}")

    def __enter__(self) -> "ProgressTracker":
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()
