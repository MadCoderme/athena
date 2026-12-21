"""Adapter for lmarena-ai/webdev-arena-preference-10k (human_preferred winners, object.code + static JSX->HTML)."""

from __future__ import annotations

import json
import re
from typing import Any, Iterator, Optional

from ..schema import AuditLogger, Bucket, CanonicalRecord, OriginType, ReasonCode
from .base import BaseSourceAdapter, extract_first_html_or_svg

_DYNAMIC_APP_RE = re.compile(
    r"(?:requestAnimationFrame|canvas\.getContext|new\s+THREE\.|document\.addEventListener\(['\"]keydown|"
    r"setInterval\(|WebSocket|matter-js|phaser|Snake\s+Game|Tetris|Pong\s+Game|Flappy|chessboard|arcade)",
    re.IGNORECASE,
)


def _extract_jsx_return_block(code: str) -> Optional[str]:
    """Extract the primary `return ( <...> )` static JSX tree and convert to clean HTML+Tailwind."""
    # Find the last top-level `return (` followed by `<`
    matches = list(re.finditer(r"\breturn\s*\(\s*(<[\s\S]*)", code))
    if not matches:
        return None
    tail = matches[-1].group(1)
    # Balance parentheses to find matching `)`
    depth = 1
    in_str: Optional[str] = None
    esc = False
    end_idx = -1
    for i, ch in enumerate(tail):
        if esc:
            esc = False
            continue
        if in_str:
            if ch == "\\":
                esc = True
            elif ch == in_str:
                in_str = None
            continue
        if ch in ('"', "'", "`"):
            in_str = ch
        elif ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                end_idx = i
                break
    if end_idx <= 0:
        return None
    jsx = tail[:end_idx].strip()
    if len(jsx) < 40 or "<" not in jsx:
        return None

    # Strip JSX comments
    jsx = re.sub(r"\{\s*/\*[\s\S]*?\*/\s*\}", "", jsx)
    # Strip React fragments <> ... </>
    jsx = re.sub(r"<>|</>", "", jsx)
    # Convert className=".." / className='..' -> class=".."
    jsx = re.sub(r"\bclassName\s*=\s*", "class=", jsx)
    # Strip event handlers like onClick={() => ...}
    jsx = re.sub(r"\s+on[A-Z][a-zA-Z]*\s*=\s*\{[^}]*\}", "", jsx)
    # Convert simple template/expression strings class={`...`} -> class="..."
    jsx = re.sub(r'class=\{`([^`$]*)`\}', r'class="\1"', jsx)
    # Drop remaining JS expression blocks that contain complex logic (.map(...), ternary, icon refs)
    jsx = re.sub(r"\{[^{}]*\?\s*[^{}]*:[^{}]*\}", "", jsx)
    jsx = re.sub(r"\{[^{}]*\.map\([\s\S]*?\)\s*\}", "", jsx)
    # Replace simple string interpolation {"text"} -> text
    jsx = re.sub(r'\{"([^"]*)"\}', r"\1", jsx)
    jsx = re.sub(r"\{'([^']*)'\}", r"\1", jsx)
    # Remove self-closing Lucide/React PascalCase icon component tags so they don't render as broken text
    jsx = re.sub(r"<[A-Z][A-Za-z0-9_]*\b[^>]*/\s*>", "", jsx)
    # Rename unknown PascalCase wrapper tags to <div>
    jsx = re.sub(r"<([A-Z][A-Za-z0-9_]*)\b", "<div", jsx)
    jsx = re.sub(r"</([A-Z][A-Za-z0-9_]*)\s*>", "</div>", jsx)
    # Drop leftover simple `{identifier}` expressions inside HTML
    jsx = re.sub(r"\{[a-zA-Z0-9_.]+\}", "", jsx)
    # Strip any remaining raw event/attr expressions like ref={...}, value={...}
    jsx = re.sub(r'\s+(?:ref|value|checked|disabled|style|key|class)=\{[^}]*\}', "", jsx)
    # Remove unparsed `{...}` template snippets in class="..."
    jsx = re.sub(r'\$\{[^}]*\}', "", jsx)
    jsx = re.sub(r'\s+strokeWidth=', " stroke-width=", jsx)
    jsx = re.sub(r'\s+strokeLinecap=', " stroke-linecap=", jsx)
    jsx = re.sub(r'\s+strokeLinejoin=', " stroke-linejoin=", jsx)
    jsx = jsx.strip()
    if "<div" not in jsx.lower() and "<section" not in jsx.lower() and "<main" not in jsx.lower():
        return None
    return (
        '<div tw="w-[1280px] min-h-[720px] bg-white text-slate-900 overflow-hidden" '
        'style="width:1280px;min-height:720px;background:#ffffff;font-family:Inter,sans-serif;">'
        f"{jsx}</div>"
    )


def _text_from_content(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts = []
        for b in content:
            if isinstance(b, dict) and b.get("text"):
                parts.append(str(b["text"]))
            elif isinstance(b, str):
                parts.append(b)
        return "\n".join(parts)
    return ""


def _parse_winner_turn(conv: Any) -> tuple[str, str, Optional[str], str, dict[str, Any]]:
    """Return (prompt, code_format, code, title, meta) from a WebDev Arena winning conversation."""
    prompt = ""
    code_fmt = "html_tailwind"
    code: Optional[str] = None
    title = ""
    meta: dict[str, Any] = {}

    if not isinstance(conv, list):
        return prompt, code_fmt, code, title, meta

    for turn in conv:
        if not isinstance(turn, dict):
            continue
        role = str(turn.get("role") or turn.get("from") or "").lower()
        if role in {"user", "human"} and not prompt:
            prompt = _text_from_content(turn.get("content") or turn.get("value")).strip()
        elif role in {"assistant", "gpt", "model"}:
            obj = turn.get("object")
            if isinstance(obj, dict) and obj.get("code"):
                raw_code = str(obj["code"])
                title = str(obj.get("title") or "").strip()
                desc = str(obj.get("description") or "").strip()
                tmpl = str(obj.get("template") or "").strip()
                fpath = str(obj.get("file_path") or "").strip()
                meta = {"template": tmpl, "title": title, "description": desc, "file_path": fpath}
                # Check if pure HTML document or React/TSX component
                lower = raw_code.lower()
                if "<!doctype html" in lower or ("<html" in lower and "<body" in lower):
                    code_fmt = "html_tailwind"
                    code = raw_code
                elif "import " in lower or "export default" in lower or "classname=" in lower:
                    converted = _extract_jsx_return_block(raw_code)
                    if converted:
                        code_fmt = "html_tailwind"
                        code = converted
                else:
                    extracted = extract_first_html_or_svg(raw_code)
                    if extracted:
                        code_fmt, code = extracted
            else:
                txt = _text_from_content(turn.get("content") or turn.get("value"))
                extracted = extract_first_html_or_svg(txt)
                if extracted:
                    code_fmt, code = extracted
    return prompt, code_fmt, code, title, meta


class WebDevPreferenceAdapter(BaseSourceAdapter):
    source_name = "webdev_pref"
    required_any_keys = [("winner", "pref"), ("conversation_a", "output_a", "response_a")]

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        chosen_split, ds = self._open_stream(self.split)
        emitted = 0

        for row_idx, row in enumerate(ds):
            if row_idx < skip_rows:
                continue
            item_id = str(row.get("question_id") or row.get("prompt_id") or row.get("conv_id") or f"webdev_{row_idx}")
            sample_id = self.make_id(item_id)

            winner = str(row.get("winner") or row.get("pref") or "").strip().lower()
            if winner not in {"model_a", "model_b", "a", "b"}:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.NO_CLEAR_WINNER, "ingest", {"winner": winner})
                continue

            is_a = winner in {"model_a", "a"}
            if "conversation_a" in row:
                prompt, code_fmt, code, title, obj_meta = _parse_winner_turn(
                    row.get("conversation_a") if is_a else row.get("conversation_b")
                )
            else:
                prompt = str(row.get("prompt") or "").strip()
                winning_resp = str((row.get("output_a") or row.get("response_a")) if is_a else (row.get("output_b") or row.get("response_b")) or "")
                extracted = extract_first_html_or_svg(winning_resp)
                code_fmt, code = extracted if extracted else ("html_tailwind", None)
                title, obj_meta = "", {}

            if not code:
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest", {"reason": "no_static_html_or_jsx"})
                continue

            # Reject interactive JS-heavy games/apps or unrendered JSX template expressions
            if _DYNAMIC_APP_RE.search(prompt + "\n" + code[:2000]):
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.DYNAMIC_JS_APP, "ingest")
                continue
            # Reject leftover raw JSX expressions or leaked map/template fragments
            if re.search(r"`\}|\)\)\}|\{[a-zA-Z0-9_]+\s*(?:\.|\[|\(|\+|-|\?|&&|\|\|)", code):
                if audit:
                    audit.log(sample_id, self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.DYNAMIC_JS_APP, "ingest", {"reason": "unrendered_jsx_expr"})
                continue

            full_prompt = f"{title}: {prompt}" if title and title.lower() not in prompt.lower() else prompt
            obj_meta.update({"winner": winner, "model_a": row.get("model_a"), "model_b": row.get("model_b")})
            rec = CanonicalRecord(
                sample_id=sample_id,
                source_name=self.source_name,
                source_dataset_id=self.hf_id,
                source_item_id=item_id,
                source_split=chosen_split,
                origin_type=OriginType.HUMAN_PREFERRED.value,
                license_tier=self.license_tier,
                license_note=self.license_note,
                domain=self.domain,
                task_type="create",
                prompt=(full_prompt[:500] or "Design a modern, clean web UI page."),
                code_format=code_fmt,
                canonical_code=code,
                raw_metadata_json=json.dumps(obj_meta, ensure_ascii=False),
                width=1280,
                height=800,
            )
            yield row_idx, rec
            emitted += 1
            if max_samples is not None and emitted >= max_samples:
                break
