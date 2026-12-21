"""Adapter for nllg/DaTikZ-V4 (STRICTLY source != 'synthetic'!) -> SVG via pdflatex + pdf2svg/dvisvgm."""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, ReasonCode
from .base import BaseSourceAdapter


def detect_tex_toolchain() -> dict[str, Optional[str]]:
    return {
        "pdflatex": shutil.which("pdflatex"),
        "pdf2svg": shutil.which("pdf2svg"),
        "dvisvgm": shutil.which("dvisvgm"),
        "inkscape": shutil.which("inkscape"),
    }


def compile_tikz_to_svg(tikz_code: str, timeout_s: int = 10, cache_dir: Optional[Path] = None, cache_key: str = "") -> tuple[Optional[str], str]:
    """Compile TikZ code safely with `-no-shell-escape` into standalone SVG."""
    if cache_dir and cache_key:
        cached = cache_dir / f"{cache_key}.svg"
        if cached.exists():
            return cached.read_text(encoding="utf-8", errors="ignore"), ""

    tools = detect_tex_toolchain()
    if not tools["pdflatex"]:
        return None, "pdflatex not installed"
    if not (tools["pdf2svg"] or tools["dvisvgm"] or tools["inkscape"]):
        return None, "no pdf->svg converter (pdf2svg/dvisvgm/inkscape) installed"

    doc = tikz_code
    if "\\begin{document}" not in doc:
        doc = (
            "\\documentclass[tikz,border=4pt]{standalone}\n"
            "\\usepackage{amsmath,amssymb}\n"
            "\\begin{document}\n"
            f"{tikz_code}\n"
            "\\end{document}\n"
        )

    with tempfile.TemporaryDirectory(prefix="athena_tikz_") as td:
        tdir = Path(td)
        tex_path = tdir / "fig.tex"
        pdf_path = tdir / "fig.pdf"
        svg_path = tdir / "fig.svg"
        tex_path.write_text(doc, encoding="utf-8")

        try:
            proc = subprocess.run(
                [
                    tools["pdflatex"],
                    "-no-shell-escape",
                    "-interaction=nonstopmode",
                    "-halt-on-error",
                    f"-output-directory={tdir}",
                    str(tex_path),
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout_s,
                check=False,
            )
            if proc.returncode != 0 or not pdf_path.exists():
                return None, "pdflatex failed"
        except subprocess.TimeoutExpired:
            return None, "pdflatex timeout"

        try:
            if tools["pdf2svg"]:
                cmd = [tools["pdf2svg"], str(pdf_path), str(svg_path)]
            elif tools["dvisvgm"]:
                cmd = [tools["dvisvgm"], "--pdf", "--no-fonts", "-o", str(svg_path), str(pdf_path)]
            else:
                cmd = [tools["inkscape"], str(pdf_path), "--export-type=svg", f"--export-filename={svg_path}"]
            conv = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout_s, check=False)
            if conv.returncode != 0 or not svg_path.exists():
                return None, f"{Path(cmd[0]).name} failed"
            svg = svg_path.read_text(encoding="utf-8", errors="ignore")
            if "<svg" not in svg.lower():
                return None, "converter emitted invalid svg"
            if cache_dir and cache_key:
                cache_dir.mkdir(parents=True, exist_ok=True)
                (cache_dir / f"{cache_key}.svg").write_text(svg, encoding="utf-8")
            return svg, ""
        except subprocess.TimeoutExpired:
            return None, "svg converter timeout"


class DaTikZHumanAdapter(BaseSourceAdapter):
    source_name = "datikz"
    required_any_keys = [("tikz_code", "code"), ("source",)]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        tools = detect_tex_toolchain()
        if not tools["pdflatex"]:
            print(f"[WARN] {self.source_name}: pdflatex not installed — skipping adapter gracefully.")
            return
        chosen_split, ds = self._open_stream(self.split)
        drop_sources = {str(s).lower() for s in self.cfg.get("drop_sources", ["synthetic"])}
        timeout_s = int(self.cfg.get("latex_timeout_seconds", 10))
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("file_id") or f"datikz_{row_idx}")
            sample_id = self.make_id(item_id)
            row_source = str(row.get("source") or "").strip().lower()

            # STRICT non-negotiable rule: NEVER keep synthetic DaTikZ rows!
            if row_source in drop_sources or "synthetic" in row_source:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.SYNTHETIC_DROPPED, "ingest", {"source": row_source})
                continue

            tikz = str(row.get("tikz_code") or row.get("code") or "").strip()
            caption = str(row.get("caption") or "").strip()
            vlm_desc = str(row.get("vlm_description") or "").strip()
            prompt = vlm_desc or caption or "Draw a clean scientific/mathematical TikZ diagram."

            svg, err = compile_tikz_to_svg(tikz, timeout_s=timeout_s)
            if not svg:
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=chosen_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=f"{self.license_note}; tikz_source={row_source}",
                    domain=self.domain,
                    task_type="create",
                    prompt=prompt[:500],
                    code_format="svg",
                    canonical_code="",
                    raw_metadata_json=json.dumps({"tikz_source": row_source, "compile_err": err}, ensure_ascii=False),
                    bucket=Bucket.QUARANTINED_COMPILE_ERROR.value,
                    reason_code=ReasonCode.LATEX_COMPILE_FAIL.value,
                    notes=err,
                )
                if audit:
                    audit.log(sample_id, self.source_name, rec.bucket, rec.reason_code, "ingest", {"err": err})
            else:
                rec = CanonicalRecord(
                    sample_id=sample_id,
                    source_name=self.source_name,
                    source_dataset_id=self.hf_id,
                    source_item_id=item_id,
                    source_split=chosen_split,
                    origin_type=self.origin_type,
                    license_tier=self.license_tier,
                    license_note=f"{self.license_note}; tikz_source={row_source}",
                    domain=self.domain,
                    task_type="create",
                    prompt=prompt[:500],
                    code_format="svg",
                    canonical_code=svg,
                    raw_metadata_json=json.dumps({"tikz_source": row_source, "has_caption": bool(caption)}, ensure_ascii=False),
                    width=512,
                    height=512,
                )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
