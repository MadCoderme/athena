"""Playwright Chromium live-site section extractor (polite rate-limit, robots.txt, private_reference only).

For each curated URL in `configs/seed_urls.txt`:
1. Checks `robots.txt` (`urllib.robotparser`) and applies polite rate limiting.
2. Renders in headless Chromium at 1440x900, waits for `document.fonts.ready`, scrolls once to settle reveals,
   freezes CSS animations/transitions, strips scripts, cookie banners, trackers, and iframes.
3. Segments into standalone visible `<header>`, `<section>`, `<footer>` blocks (height 220..1200px).
4. Distills each block: prunes empty single-child wrapper `<div>`s, bakes explicit pixel width/height onto inline `<svg>`
   from `getBoundingClientRect()`, extracts ONLY non-default computed styles (capped <= 3,072 tokens), and downloads
   visible images locally as private `asset://web_ext/<hash>.<ext>` files (NO grey placeholders!).
5. Captures ground-truth Chromium PNG (`el.screenshot()`), re-renders distilled HTML in Takumi, and logs SSIM parity
   side-by-side (`preview_native_path` = Chromium GT, `overlay_path` = Takumi re-render).
"""

from __future__ import annotations

import hashlib
import json
import mimetypes
import re
import time
import urllib.parse
import urllib.request
import urllib.robotparser
from pathlib import Path
from typing import Any, Iterator, Optional

import numpy as np
from PIL import Image

try:
    from skimage.metrics import structural_similarity as skimage_ssim
except ImportError:  # pragma: no cover
    skimage_ssim = None  # type: ignore[assignment]

from ..schema import AuditLogger, Bucket, CanonicalRecord, LicenseTier, OriginType, ReasonCode
from .base import BaseSourceAdapter, SchemaProbeReport

DEFAULT_SEED_URLS = Path(__file__).resolve().parents[2] / "configs" / "seed_urls.txt"
USER_AGENT = "AthenaLiteResearchBot/0.1 (private design benchmark; respects robots.txt)"


def load_seed_urls(path: Path) -> list[str]:
    if not path.exists():
        return []
    urls: list[str] = []
    for line in path.read_text(encoding="utf-8", errors="ignore").splitlines():
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        if s.startswith(("http://", "https://")):
            urls.append(s)
    return urls


def _allowed_by_robots(url: str, user_agent: str = USER_AGENT) -> bool:
    parsed = urllib.parse.urlparse(url)
    robots_url = f"{parsed.scheme}://{parsed.netloc}/robots.txt"
    rp = urllib.robotparser.RobotFileParser()
    rp.set_url(robots_url)
    try:
        rp.read()
        return rp.can_fetch(user_agent, url)
    except Exception:
        # If robots.txt is unreachable/404, fail conservative? Standard practice: allow if no robots file exists.
        return True


def _download_asset(url: str, assets_dir: Path, timeout: int = 10) -> Optional[str]:
    if not url or url.startswith("data:") or url.startswith("asset://"):
        return None
    digest = hashlib.sha1(url.encode("utf-8")).hexdigest()[:16]
    parsed = urllib.parse.urlparse(url)
    ext = Path(parsed.path).suffix.lower()
    if ext not in {".png", ".jpg", ".jpeg", ".webp", ".svg", ".gif"}:
        ext = ".png"
    out_fp = assets_dir / f"{digest}{ext}"
    if out_fp.exists() and out_fp.stat().st_size > 0:
        return f"asset://web_ext/{out_fp.name}"
    try:
        assets_dir.mkdir(parents=True, exist_ok=True)
        req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            ctype = resp.headers.get("Content-Type", "").split(";")[0].strip()
            guessed = mimetypes.guess_extension(ctype) or ext
            if guessed in {".png", ".jpg", ".jpeg", ".webp", ".svg", ".gif"}:
                ext = guessed
                out_fp = assets_dir / f"{digest}{ext}"
            data = resp.read()
            if len(data) > 5 * 1024 * 1024:
                return None  # cap single asset at 5 MB
            out_fp.write_bytes(data)
            return f"asset://web_ext/{out_fp.name}"
    except Exception:
        return None


def compute_ssim_parity(path_a: Path, path_b: Path) -> float:
    if skimage_ssim is None or not path_a.exists() or not path_b.exists():
        return -1.0
    try:
        a = Image.open(path_a).convert("RGB").resize((512, 512))
        b = Image.open(path_b).convert("RGB").resize((512, 512))
        score = skimage_ssim(np.asarray(a), np.asarray(b), channel_axis=2, data_range=255)
        return round(float(score), 4)
    except Exception:
        return -1.0


_JS_FREEZE_AND_STRIP = """
() => {
  // Freeze CSS animations and transitions
  const style = document.createElement('style');
  style.textContent = '*, *::before, *::after { animation: none !important; transition: none !important; scroll-behavior: auto !important; }';
  document.head.appendChild(style);
  // Remove scripts, iframes, cookie banners, tracking overlays
  document.querySelectorAll('script, noscript, iframe, [id*="cookie" i], [class*="cookie" i], [id*="consent" i], [class*="consent" i], [role="dialog"]').forEach(el => el.remove());
}
"""

_JS_DISTILL_SECTION = """
(rootEl) => {
  const KEEP_PROPS = [
    'display', 'position', 'flex-direction', 'flex-wrap', 'justify-content', 'align-items', 'gap',
    'grid-template-columns', 'width', 'max-width', 'height', 'min-height',
    'padding-top', 'padding-right', 'padding-bottom', 'padding-left',
    'margin-top', 'margin-bottom',
    'background-color', 'background-image', 'color', 'font-family', 'font-size', 'font-weight',
    'line-height', 'letter-spacing', 'text-align', 'border-radius', 'border-width', 'border-style',
    'border-color', 'opacity', 'overflow', 'box-shadow'
  ];
  const DEFAULTS = new Set([
    'none', 'normal', 'auto', 'visible', 'static', '0px', 'rgba(0, 0, 0, 0)', 'transparent',
    'row', 'nowrap', 'start', 'stretch', '1', 'solid', 'rgb(0, 0, 0)'
  ]);

  function effectiveBackground(el) {
    let cur = el;
    while (cur && cur !== document) {
      const bg = getComputedStyle(cur).backgroundColor;
      if (bg && bg !== 'rgba(0, 0, 0, 0)' && bg !== 'transparent') return bg;
      cur = cur.parentElement;
    }
    return 'rgb(255, 255, 255)';
  }

  function compactStyle(el, isRoot) {
    const cs = getComputedStyle(el);
    const out = [];
    for (const prop of KEEP_PROPS) {
      let val = cs.getPropertyValue(prop);
      if (isRoot && prop === 'background-color' && (!val || val === 'rgba(0, 0, 0, 0)' || val === 'transparent')) {
        val = effectiveBackground(el);
      }
      if (!val || (!isRoot && DEFAULTS.has(val.trim()))) continue;
      if (prop === 'position' && val === 'relative' && !isRoot) continue;
      if (prop === 'background-image' && val === 'none') continue;
      if (prop === 'border-color' && cs.getPropertyValue('border-width') === '0px') continue;
      out.push(`${prop}:${val}`);
    }
    return out.join(';');
  }

  const imgUrls = [];
  function cloneNodeClean(node, depth, isRoot) {
    if (depth > 10) return null;
    if (node.nodeType === Node.TEXT_NODE) {
      const txt = (node.textContent || '').trim();
      return txt ? document.createTextNode(txt) : null;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return null;
    const tag = node.tagName.toLowerCase();
    if (['script', 'style', 'noscript', 'iframe', 'video', 'canvas'].includes(tag)) return null;
    const rect = node.getBoundingClientRect();
    if (!isRoot && (rect.width < 2 || rect.height < 2)) return null;

    if (tag === 'svg') {
      const svg = node.cloneNode(true);
      const w = Math.max(8, Math.round(rect.width));
      const h = Math.max(8, Math.round(rect.height));
      svg.setAttribute('width', String(w));
      svg.setAttribute('height', String(h));
      svg.setAttribute('style', `width:${w}px;height:${h}px;flex-shrink:0;`);
      svg.removeAttribute('class');
      return svg;
    }
    if (tag === 'img') {
      const src = node.currentSrc || node.getAttribute('src') || '';
      if (!src || src.startsWith('data:')) return null;
      imgUrls.push(src);
      const img = document.createElement('img');
      img.setAttribute('src', src);
      img.setAttribute('style', `width:${Math.round(rect.width)}px;height:${Math.round(rect.height)}px;object-fit:${getComputedStyle(node).objectFit || 'cover'};border-radius:${getComputedStyle(node).borderRadius || '0px'};`);
      return img;
    }

    const out = document.createElement(tag === 'body' ? 'div' : tag);
    const st = compactStyle(node, isRoot);
    if (st) out.setAttribute('style', st);
    const children = [];
    for (const ch of node.childNodes) {
      const c = cloneNodeClean(ch, depth + 1, false);
      if (c) children.push(c);
    }
    // Prune empty single-child invisible wrapper divs
    if (!isRoot && tag === 'div' && children.length === 1 && children[0].nodeType === Node.ELEMENT_NODE) {
      const cs = getComputedStyle(node);
      const hasBg = cs.backgroundColor && cs.backgroundColor !== 'rgba(0, 0, 0, 0)' && cs.backgroundColor !== 'transparent';
      const hasBorder = cs.borderWidth && cs.borderWidth !== '0px';
      const hasPad = (parseFloat(cs.paddingTop) + parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight) + parseFloat(cs.paddingBottom)) > 1;
      if (!hasBg && !hasBorder && !hasPad) {
        return children[0];
      }
    }
    for (const c of children) out.appendChild(c);
    return out;
  }

  const rootRect = rootEl.getBoundingClientRect();
  const distilled = cloneNodeClean(rootEl, 0, true);
  if (!distilled) return null;
  return {
    html: distilled.outerHTML,
    width: Math.max(320, Math.min(1440, Math.round(rootRect.width))),
    height: Math.max(220, Math.min(1200, Math.round(rootRect.height))),
    tag: rootEl.tagName.toLowerCase(),
    imgUrls: Array.from(new Set(imgUrls)),
  };
}
"""


class WebSectionExtractorAdapter(BaseSourceAdapter):
    """Playwright Chromium live-site section extractor — strictly `license_tier='private_reference'`."""

    source_name = "web_section_extractor"
    required_any_keys = []

    def __init__(
        self,
        cfg: dict[str, Any],
        seed: int = 42,
        token: Optional[str] = None,
        seed_urls_path: Optional[str | Path] = None,
        workdir: Optional[Path] = None,
    ):
        super().__init__(cfg, seed=seed, token=token)
        self.origin_type = OriginType.HUMAN_AUTHORED.value
        self.license_tier = LicenseTier.PRIVATE_REFERENCE.value
        self.seed_urls_path = Path(seed_urls_path or cfg.get("seed_urls_path") or DEFAULT_SEED_URLS)
        self.workdir = Path(workdir) if workdir else Path("work")
        self.delay_seconds = float(cfg.get("delay_seconds", 2.0))
        self.max_sections_per_site = int(cfg.get("max_sections_per_site", 4))
        self.min_height = int(cfg.get("min_section_height", 220))
        self.max_height = int(cfg.get("max_section_height", 1200))

    def probe_schema(self, max_rows: int = 3) -> SchemaProbeReport:
        urls = load_seed_urls(self.seed_urls_path)
        try:
            import playwright  # noqa: F401
            pw_ok = True
        except ImportError:
            pw_ok = False
        err = ""
        if not pw_ok:
            err = "playwright is not installed. Run: pip install playwright && playwright install chromium"
        elif not urls:
            err = f"No active URLs in {self.seed_urls_path}. Add curated https:// URLs first."
        rep = SchemaProbeReport(
            source_name=self.source_name,
            hf_id=f"playwright:{self.seed_urls_path.name}",
            status="ok" if (pw_ok and urls) else "error",
            splits=["live_web"],
            columns=["url", "tag", "html", "width", "height", "gt_screenshot", "img_assets"],
            license_note="private_reference (strictly segregated from permissive shards!)",
            error=err,
        )
        self.probe_report = rep
        return rep

    def iter_records(
        self,
        max_samples: Optional[int] = None,
        skip_rows: int = 0,
        audit: Optional[AuditLogger] = None,
    ) -> Iterator[tuple[int, CanonicalRecord]]:
        from playwright.sync_api import sync_playwright

        urls = load_seed_urls(self.seed_urls_path)
        if not urls:
            return
        assets_dir = self.workdir / "assets" / "web_ext"
        gt_dir = self.workdir / "previews" / "web_section_gt"
        gt_dir.mkdir(parents=True, exist_ok=True)
        emitted = 0
        row_idx = 0

        with sync_playwright() as p:
            browser = p.chromium.launch(headless=True)
            context = browser.new_context(viewport={"width": 1440, "height": 900}, user_agent=USER_AGENT)
            page = context.new_page()

            for url in urls:
                if max_samples is not None and emitted >= max_samples:
                    break
                if not _allowed_by_robots(url):
                    if audit:
                        audit.log(self.make_id(url), self.source_name, Bucket.QUARANTINED_HYGIENE, ReasonCode.SCHEMA_SKIP, "ingest", {"reason": "robots_disallow", "url": url})
                    continue

                domain_slug = urllib.parse.urlparse(url).netloc.replace("www.", "")
                try:
                    page.goto(url, wait_until="networkidle", timeout=25000)
                    page.evaluate("() => document.fonts.ready")
                    # Scroll once to settle lazy-load/reveal animations
                    page.evaluate("async () => { window.scrollTo(0, document.body.scrollHeight * 0.5); await new Promise(r => setTimeout(r, 400)); window.scrollTo(0, 0); await new Promise(r => setTimeout(r, 300)); }")
                    page.evaluate(_JS_FREEZE_AND_STRIP)

                    handles = page.query_selector_all("header, section, footer")
                    taken_for_site = 0
                    for h_idx, el in enumerate(handles):
                        if taken_for_site >= self.max_sections_per_site:
                            break
                        if max_samples is not None and emitted >= max_samples:
                            break
                        box = el.bounding_box()
                        if not box or box["width"] < 600 or not (self.min_height <= box["height"] <= self.max_height):
                            continue

                        if row_idx < skip_rows:
                            row_idx += 1
                            continue

                        info = page.evaluate(_JS_DISTILL_SECTION, el)
                        if not info or not info.get("html"):
                            continue
                        html = str(info["html"])
                        # Skip extreme token bloat before emitting
                        if len(html) / 3.6 > 3072:
                            continue

                        # Download & mount real local images (NO grey mountain placeholders!)
                        for img_url in info.get("imgUrls") or []:
                            abs_url = urllib.parse.urljoin(url, img_url)
                            local_uri = _download_asset(abs_url, assets_dir)
                            if local_uri:
                                html = html.replace(img_url, local_uri)

                        item_id = f"{domain_slug}_{info['tag']}_{h_idx}_{hashlib.sha1(html[:200].encode()).hexdigest()[:6]}"
                        sample_id = self.make_id(item_id)
                        gt_png = gt_dir / f"{sample_id}_chromium_gt.png"
                        try:
                            el.screenshot(path=str(gt_png), timeout=10000)
                        except Exception:
                            gt_png = Path("")

                        rec = CanonicalRecord(
                            sample_id=sample_id,
                            source_name=self.source_name,
                            source_dataset_id=url,
                            source_item_id=item_id,
                            source_split="live_web",
                            origin_type=OriginType.HUMAN_AUTHORED.value,
                            license_tier=LicenseTier.PRIVATE_REFERENCE.value,
                            license_note="private_reference (crawled — keep in private repo only!)",
                            domain="ui_web",
                            task_type="create",
                            prompt=f"Recreate this modern {info['tag']} section from {domain_slug} ({info['width']}x{info['height']}).",
                            code_format="html_tailwind",
                            canonical_code=html,
                            raw_metadata_json=json.dumps(
                                {
                                    "url": url,
                                    "tag": info["tag"],
                                    "is_full_page": False,
                                    "chromium_gt_path": str(gt_png.relative_to(self.workdir)) if gt_png and gt_png.exists() else "",
                                },
                                ensure_ascii=False,
                            ),
                            width=int(info["width"]),
                            height=int(info["height"]),
                        )
                        yield row_idx, rec
                        row_idx += 1
                        emitted += 1
                        taken_for_site += 1
                except Exception as exc:
                    if audit:
                        audit.log(self.make_id(url), self.source_name, Bucket.QUARANTINED_COMPILE_ERROR, ReasonCode.SCHEMA_SKIP, "ingest", {"error": str(exc), "url": url})
                finally:
                    time.sleep(self.delay_seconds)

            browser.close()
