/*
 * Odyssey AI — Athena Lite: Multi-Site Read-Only Design Gallery Exporter
 * ======================================================================
 *
 * Supports: Behance, Dribbble, Awwwards, Godly, Land-book, Minimal Gallery,
 * One Page Love, Mobbin, Siteinspire, Figma Community, and any gallery site.
 *
 * USAGE:
 *   1. Open any design gallery page in your browser (Behance, Dribbble, etc.).
 *      - Behance no longer provides a Creative Commons search filter, so Behance,
 *        Dribbble, and other non-CC galleries default to `PRIVATE_REFERENCE`
 *        (strictly segregated from permissive OSS shards!).
 *      - If an individual project explicitly declares a CC/MIT license on its
 *        page, you can change the License tag dropdown before exporting.
 *   2. Open DevTools (F12 / Ctrl+Shift+I) -> Console tab.
 *   3. Paste this entire file into the Console and press Enter.
 *   4. Use the floating bottom-right HUD:
 *        - Confirm the License tag & Domain tag
 *        - Click [Auto-Scroll] to politely scroll (1800ms interval), [Pause] anytime
 *        - Click [Download discovered_<platform>.jsonl] when finished
 *
 * COLLECTED FIELDS (for later training prompts):
 *   id, source_platform, source_url, image_url, title, alt_text, description,
 *   tags, author, license_spdx, category, domain, collected_at
 *
 * SAFETY & PRIVACY:
 *   - Strictly READ-ONLY: reads only visible DOM card metadata.
 *   - Never reads document.cookie, localStorage tokens, or auth headers.
 *   - Never clicks through or bypasses login walls, CAPTCHAs, Turnstile, or modals.
 *   - Automatically pauses scrolling if a CAPTCHA or login overlay appears.
 */
(() => {
  "use strict";

  const HUD_ID = "athena-lite-gallery-hud";
  const existing = document.getElementById(HUD_ID);
  if (existing) {
    existing.remove();
  }

  const SCROLL_INTERVAL_MS = 1800;
  const LICENSE_OPTIONS = [
    "PRIVATE_REFERENCE",
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "CC0-1.0",
    "CC-BY-NC-4.0",
    "UNKNOWN_CHECK_PAGE",
  ];
  const DOMAIN_OPTIONS = [
    "ui_web",
    "poster_social",
    "vector_illustration",
    "vector_icon",
    "math_diagram",
  ];

  function detectPlatform() {
    const h = window.location.hostname.toLowerCase();
    if (h.includes("behance.net")) return "behance";
    if (h.includes("dribbble.com")) return "dribbble";
    if (h.includes("awwwards.com")) return "awwwards";
    if (h.includes("godly.website")) return "godly";
    if (h.includes("land-book.com")) return "land-book";
    if (h.includes("minimal.gallery")) return "minimal-gallery";
    if (h.includes("onepagelove.com")) return "onepagelove";
    if (h.includes("mobbin.com")) return "mobbin";
    if (h.includes("siteinspire.com")) return "siteinspire";
    if (h.includes("figma.com")) return "figma";
    return "generic";
  }

  const PLATFORM = detectPlatform();
  // Behance removed its CC search filter, so default Behance/Dribbble/galleries to PRIVATE_REFERENCE.
  // Users can manually switch the dropdown if an individual design explicitly carries a CC license.
  const DEFAULT_LICENSE = PLATFORM === "figma" ? "CC-BY-4.0" : "PRIVATE_REFERENCE";

  // Canonical key -> record object
  const collected = new Map();
  let scrollTimer = null;
  let followUpTimer = null;
  let debounceTimer = null;
  let domObserver = null;
  let lastHeight = 0;
  let stagnantRounds = 0;

  function detectBlockingGate() {
    const selectors = [
      'iframe[src*="recaptcha"]',
      'iframe[src*="hcaptcha"]',
      'iframe[src*="turnstile"]',
      '[class*="captcha" i]',
      '[id*="captcha" i]',
      '[role="dialog"]',
      '.rf-modal',
    ];
    for (const sel of selectors) {
      const nodes = document.querySelectorAll(sel);
      for (const node of nodes) {
        const rect = node.getBoundingClientRect();
        if (rect.width > 120 && rect.height > 80) {
          const txt = (node.innerText || "").toLowerCase();
          if (
            sel.includes("captcha") ||
            sel.includes("turnstile") ||
            txt.includes("verify you are human") ||
            txt.includes("checking your browser") ||
            txt.includes("sign in") ||
            txt.includes("log in") ||
            txt.includes("captcha")
          ) {
            return `Detected overlay/gate (${sel}). Paused for human review.`;
          }
        }
      }
    }
    return null;
  }

  function hashId(prefix, str) {
    let h = 2166136261;
    for (let i = 0; i < str.length; i++) {
      h ^= str.charCodeAt(i);
      h = Math.imul(h, 16777619);
    }
    return `${prefix}_${(h >>> 0).toString(16).padStart(8, "0")}`;
  }

  function pickHighestResImage(img) {
    if (!img) return "";
    const srcset = img.getAttribute("srcset") || img.getAttribute("data-srcset") || "";
    if (srcset) {
      let bestUrl = "";
      let bestW = -1;
      for (const part of srcset.split(",")) {
        const tokens = part.trim().split(/\s+/);
        if (!tokens[0]) continue;
        let w = 0;
        if (tokens[1] && tokens[1].endsWith("w")) {
          w = parseInt(tokens[1].slice(0, -1), 10) || 0;
        } else if (tokens[1] && tokens[1].endsWith("x")) {
          w = Math.round(parseFloat(tokens[1].slice(0, -1)) * 1000) || 0;
        }
        if (w >= bestW) {
          bestW = w;
          bestUrl = tokens[0];
        }
      }
      if (bestUrl && bestUrl.startsWith("http")) return bestUrl;
    }
    const candidates = [
      img.currentSrc,
      img.getAttribute("data-src"),
      img.getAttribute("data-lazy-src"),
      img.getAttribute("src"),
    ];
    for (const c of candidates) {
      if (c && c.startsWith("http")) return c;
    }
    return "";
  }

  function cleanText(raw, maxLen) {
    return String(raw || "").replace(/\s+/g, " ").trim().slice(0, maxLen);
  }

  function canonicalUrl(rawHref) {
    try {
      const u = new URL(rawHref, window.location.origin);
      u.hash = "";
      if (PLATFORM === "behance") {
        const m = u.pathname.match(/\/gallery\/(\d+)(?:\/([^/?#]+))?/);
        if (!m) return null;
        return { id: `behance_${m[1]}`, url: `https://www.behance.net/gallery/${m[1]}${m[2] ? "/" + m[2] : ""}` };
      }
      if (PLATFORM === "dribbble") {
        const m = u.pathname.match(/\/shots\/(\d+[^/?#]*)/);
        if (!m) return null;
        return { id: `dribbble_${m[1].split("-")[0]}`, url: `https://dribbble.com/shots/${m[1]}` };
      }
      const clean = `${u.origin}${u.pathname}`;
      return { id: hashId(PLATFORM, clean), url: clean };
    } catch {
      return null;
    }
  }

  function isLargeGalleryImage(img) {
    if (!img) return false;
    const nw = img.naturalWidth || 0;
    const nh = img.naturalHeight || 0;
    if (nw >= 240 && nh >= 160) return true;
    const r = img.getBoundingClientRect();
    return r.width >= 180 && r.height >= 120;
  }

  function detectCardLicense(cardEl, fallbackSpdx) {
    if (!cardEl) return fallbackSpdx;
    const txt = ((cardEl.getAttribute("aria-label") || "") + " " + (cardEl.innerText || "")).toLowerCase();
    if (txt.includes("all rights reserved")) return "ALL_RIGHTS_RESERVED";
    if (txt.includes("no deriv") || txt.includes("by-nd")) return "CC-BY-ND-4.0";
    if (txt.includes("cc0") || txt.includes("public domain")) return "CC0-1.0";
    if (txt.includes("by-nc-sa")) return "CC-BY-NC-SA-4.0";
    if (txt.includes("by-nc")) return "CC-BY-NC-4.0";
    if (txt.includes("by-sa")) return "CC-BY-SA-4.0";
    if (txt.includes("cc by") || txt.includes("cc-by")) return "CC-BY-4.0";
    return fallbackSpdx;
  }

  function extractPageTags() {
    const out = [];
    const seen = new Set();
    const add = (raw) => {
      const t = cleanText(decodeURIComponent(String(raw || "")).replace(/[-_+]+/g, " "), 36);
      if (!t || t.length < 2 || t.length > 36) return;
      const k = t.toLowerCase();
      if (["projects", "search", "shots", "popular", "discover", "gallery", "all", "new", "recent"].includes(k)) return;
      if (!seen.has(k)) {
        seen.add(k);
        out.push(t);
      }
    };
    try {
      const params = new URLSearchParams(window.location.search);
      for (const key of ["field", "search", "q", "tag", "tags", "category", "style"]) {
        const val = params.get(key);
        if (val) {
          for (const part of val.split(",")) add(part);
        }
      }
      const segs = window.location.pathname.split("/").filter(Boolean);
      for (let i = 0; i < segs.length; i++) {
        if (["tags", "tag", "popular", "category", "fields", "field", "shots"].includes(segs[i].toLowerCase()) && segs[i + 1]) {
          add(segs[i + 1]);
        }
      }
    } catch {}
    return out.slice(0, 6);
  }

  function extractTags(cardEl) {
    const seen = new Set();
    const out = [];
    const pushTag = (raw) => {
      const t = cleanText(raw, 40);
      if (!t || t.length < 2 || t.length > 36) return;
      if (/^\d+[kKmM]?$/.test(t)) return; // skip numeric counts/stats
      if (/^(pro|team|boosted|featured|plus|hire)$/i.test(t)) return; // skip UI badges
      const key = t.toLowerCase();
      if (seen.has(key)) return;
      seen.add(key);
      out.push(t);
    };
    if (cardEl) {
      for (const attr of ["data-tags", "data-category", "data-field"]) {
        const val = cardEl.getAttribute(attr);
        if (val) val.split(",").forEach(pushTag);
      }
      const tagNodes = cardEl.querySelectorAll(
        '[class*="tag" i], [class*="Tag"], [class*="pill" i], [class*="field" i] a, [class*="category" i] a, a[href*="/tags/"], a[href*="?field="]'
      );
      for (const node of tagNodes) {
        pushTag(node.textContent);
        if (out.length >= 12) break;
      }
    }
    if (out.length === 0) {
      for (const pt of extractPageTags()) {
        pushTag(pt);
        if (out.length >= 6) break;
      }
    }
    return out;
  }

  function extractDescription(cardEl, title, altText) {
    if (!cardEl) return "";
    const parts = [];
    const descNodes = cardEl.querySelectorAll(
      'figcaption, p, [class*="desc" i], [class*="caption" i], [class*="summary" i], [class*="subtitle" i], [class*="excerpt" i]'
    );
    for (const node of descNodes) {
      const txt = cleanText(node.textContent, 300);
      if (!txt || txt.length < 6) continue;
      if (title && txt.toLowerCase() === title.toLowerCase()) continue;
      if (!parts.includes(txt)) parts.push(txt);
      if (parts.join(" ").length >= 450) break;
    }
    let desc = cleanText(parts.join(" — "), 500);
    // Fallback to rich alt text if it adds information beyond the title
    if (!desc && altText && altText.length >= 16 && (!title || altText.toLowerCase() !== title.toLowerCase())) {
      desc = cleanText(altText, 500);
    }
    return desc;
  }

  function addRecord(key, rec) {
    if (!collected.has(key)) {
      collected.set(key, rec);
      return 1;
    }
    const prev = collected.get(key);
    if (!prev.title && rec.title) prev.title = rec.title;
    if (!prev.alt_text && rec.alt_text) prev.alt_text = rec.alt_text;
    if (!prev.description && rec.description) prev.description = rec.description;
    if (Array.isArray(rec.tags) && rec.tags.length > 0) {
      const merged = new Set([...(prev.tags || []), ...rec.tags]);
      prev.tags = Array.from(merged).slice(0, 12);
    }
    if (!prev.author && rec.author) prev.author = rec.author;
    if (!prev.image_url && rec.image_url) prev.image_url = rec.image_url;
    return 0;
  }

  function extractBehance() {
    let added = 0;
    for (const a of document.querySelectorAll('a[href*="/gallery/"]')) {
      const canon = canonicalUrl(a.getAttribute("href") || "");
      if (!canon) continue;
      const card = a.closest('[class*="ProjectCover"], [class*="Cover-root"], [class*="GalleryCard"], article, li') || a.parentElement;
      const img = card ? card.querySelector("img") : null;
      const imageUrl = pickHighestResImage(img);
      if (!imageUrl) continue;
      const titleEl = card.querySelector('[class*="Title"], [class*="title"], h2, h3, a[title]');
      const ownerEl = card.querySelector('[class*="Owner"] a, [class*="owner"] a, [class*="Owners"], [class*="author"]');
      const altText = cleanText(img ? img.getAttribute("alt") : "", 300);
      const title = cleanText((titleEl && (titleEl.getAttribute("title") || titleEl.textContent)) || altText || a.textContent, 200);
      const description = extractDescription(card, title, altText);
      const tags = extractTags(card);
      const author = cleanText(ownerEl ? ownerEl.textContent : "", 120);
      added += addRecord(canon.url, {
        id: canon.id,
        source_platform: "behance",
        source_url: canon.url,
        image_url: imageUrl,
        title,
        alt_text: altText,
        description,
        tags,
        author,
        license_spdx: detectCardLicense(card, licenseSelect.value),
        category: cleanText(categoryEl.value || "behance", 64),
        domain: domainSelect.value,
        collected_at: new Date().toISOString(),
      });
    }
    return added;
  }

  function extractDribbble() {
    let added = 0;
    const cards = document.querySelectorAll('li.shot-thumbnail, [data-thumbnail-id], li[id^="screenshot-"]');
    const pool = cards.length ? cards : document.querySelectorAll('a[href*="/shots/"]');
    for (const node of pool) {
      const a = node.tagName === "A" ? node : node.querySelector('a[href*="/shots/"]');
      if (!a) continue;
      const canon = canonicalUrl(a.getAttribute("href") || "");
      if (!canon) continue;
      const card = node.tagName === "A" ? (node.closest("li, article, figure") || node.parentElement) : node;
      const img = card ? card.querySelector("img") : null;
      const imageUrl = pickHighestResImage(img);
      if (!imageUrl) continue;
      const titleEl = card.querySelector('.shot-title, [class*="title"], h2, h3, a[title]');
      const authorEl = card.querySelector('.display-name, .user-information a, [class*="user"] a, [class*="author"]');
      const altText = cleanText(img ? img.getAttribute("alt") : "", 300);
      const title = cleanText(altText || (titleEl && (titleEl.getAttribute("title") || titleEl.textContent)) || a.getAttribute("title"), 200);
      const description = extractDescription(card, title, altText);
      const tags = extractTags(card);
      const author = cleanText(authorEl ? authorEl.textContent : "", 120);
      added += addRecord(canon.url, {
        id: canon.id,
        source_platform: "dribbble",
        source_url: canon.url,
        image_url: imageUrl,
        title,
        alt_text: altText,
        description,
        tags,
        author,
        license_spdx: detectCardLicense(card, licenseSelect.value),
        category: cleanText(categoryEl.value || "dribbble", 64),
        domain: domainSelect.value,
        collected_at: new Date().toISOString(),
      });
    }
    return added;
  }

  function extractGenericGallery() {
    let added = 0;
    const containers = document.querySelectorAll("article, figure, a");
    for (const el of containers) {
      const img = el.tagName === "IMG" ? el : el.querySelector("img");
      if (!img || !isLargeGalleryImage(img)) continue;
      const imageUrl = pickHighestResImage(img);
      if (!imageUrl) continue;
      const link = el.tagName === "A" ? el : (el.querySelector("a[href]") || el.closest("a[href]"));
      const canon = link ? canonicalUrl(link.getAttribute("href") || "") : null;
      const key = (canon && canon.url) || imageUrl;
      const id = (canon && canon.id) || hashId(PLATFORM, imageUrl);
      const titleEl = el.querySelector("h2, h3, figcaption, [class*='title' i]");
      const authorEl = el.querySelector("[class*='author' i], [class*='creator' i], [class*='designer' i]");
      const altText = cleanText(img.getAttribute("alt"), 300);
      const title = cleanText((titleEl && titleEl.textContent) || altText || (link && link.getAttribute("title")), 200);
      const description = extractDescription(el, title, altText);
      const tags = extractTags(el);
      const author = cleanText(authorEl ? authorEl.textContent : "", 120);
      added += addRecord(key, {
        id,
        source_platform: PLATFORM,
        source_url: (canon && canon.url) || window.location.href,
        image_url: imageUrl,
        title,
        alt_text: altText,
        description,
        tags,
        author,
        license_spdx: detectCardLicense(el, licenseSelect.value),
        category: cleanText(categoryEl.value || PLATFORM, 64),
        domain: domainSelect.value,
        collected_at: new Date().toISOString(),
      });
    }
    return added;
  }

  function extractVisibleCards() {
    let added = 0;
    if (PLATFORM === "behance") added = extractBehance();
    else if (PLATFORM === "dribbble") added = extractDribbble();
    else added = extractGenericGallery();

    let withText = 0;
    let withTags = 0;
    for (const rec of collected.values()) {
      if (rec.title || rec.description || rec.alt_text) withText++;
      if (Array.isArray(rec.tags) && rec.tags.length > 0) withTags++;
    }
    countEl.textContent = String(collected.size);
    if (added > 0 || collected.size > 0) {
      statusEl.textContent = `Captured +${added} new | ${withText}/${collected.size} with text, ${withTags}/${collected.size} with tags.`;
    }
    return added;
  }

  function downloadJsonl() {
    extractVisibleCards();
    const lines = [];
    for (const rec of collected.values()) {
      lines.push(JSON.stringify(rec));
    }
    if (lines.length === 0) {
      statusEl.textContent = "Nothing collected yet — scroll gallery cards into view first.";
      return;
    }
    const blob = new Blob([lines.join("\n") + "\n"], {
      type: "application/x-ndjson;charset=utf-8",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `discovered_${PLATFORM}.jsonl`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    statusEl.textContent = `Downloaded ${lines.length} records to discovered_${PLATFORM}.jsonl.`;
  }

  function scheduleScan(delayMs = 250) {
    if (debounceTimer !== null) return;
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      extractVisibleCards();
    }, delayMs);
  }

  function onPassiveScroll() {
    scheduleScan(250);
  }

  function stopScroll(reason) {
    if (scrollTimer !== null) {
      clearInterval(scrollTimer);
      scrollTimer = null;
    }
    if (followUpTimer !== null) {
      clearTimeout(followUpTimer);
      followUpTimer = null;
    }
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    if (domObserver !== null) {
      domObserver.disconnect();
      domObserver = null;
    }
    window.removeEventListener("scroll", onPassiveScroll);
    scrollBtn.disabled = false;
    pauseBtn.disabled = true;
    if (reason) statusEl.textContent = reason;
  }

  function getScrollContainer() {
    const docEl = document.scrollingElement || document.documentElement;
    if (docEl.scrollHeight > window.innerHeight + 100) {
      return { el: window, getTop: () => window.scrollY || docEl.scrollTop, getHeight: () => docEl.scrollHeight, isWin: true };
    }
    let best = null;
    let bestDiff = 100;
    for (const node of document.querySelectorAll("main, section, div")) {
      if (node.id === HUD_ID || node.closest(`#${HUD_ID}`)) continue;
      const st = getComputedStyle(node);
      if (st.overflowY !== "auto" && st.overflowY !== "scroll") continue;
      const diff = node.scrollHeight - node.clientHeight;
      if (diff > bestDiff && node.clientHeight > 250) {
        bestDiff = diff;
        best = node;
      }
    }
    if (best) {
      return { el: best, getTop: () => best.scrollTop, getHeight: () => best.scrollHeight, isWin: false };
    }
    return { el: window, getTop: () => window.scrollY || docEl.scrollTop, getHeight: () => docEl.scrollHeight, isWin: true };
  }

  function startScroll() {
    if (scrollTimer !== null) return;
    stagnantRounds = 0;
    const scroller = getScrollContainer();
    lastHeight = scroller.getHeight();
    scrollBtn.disabled = true;
    pauseBtn.disabled = false;
    statusEl.textContent = `Auto-scrolling & watching ${PLATFORM} every ${SCROLL_INTERVAL_MS}ms...`;
    extractVisibleCards();

    // Continuously watch for newly injected or lazy-loaded DOM cards while auto-scrolling
    if (typeof MutationObserver !== "undefined" && document.body) {
      domObserver = new MutationObserver(() => scheduleScan(250));
      domObserver.observe(document.body, { childList: true, subtree: true });
    }
    window.addEventListener("scroll", onPassiveScroll, { passive: true });

    scrollTimer = setInterval(() => {
      const gate = detectBlockingGate();
      if (gate) {
        stopScroll(gate);
        return;
      }
      const target = getScrollContainer();
      const beforeCount = collected.size;
      const beforeTop = target.getTop();
      const step = Math.max(480, Math.round(window.innerHeight * 0.85));
      if (target.isWin) {
        window.scrollBy({ top: step, behavior: "smooth" });
      } else {
        target.el.scrollBy({ top: step, behavior: "smooth" });
      }
      // Scan immediately and again after smooth-scroll / lazy-load settles
      extractVisibleCards();
      if (followUpTimer !== null) clearTimeout(followUpTimer);
      followUpTimer = setTimeout(() => {
        followUpTimer = null;
        extractVisibleCards();
      }, 700);

      const newHeight = target.getHeight();
      const afterTop = target.getTop();
      if (newHeight === lastHeight && collected.size === beforeCount) {
        stagnantRounds++;
        if (stagnantRounds >= 3) {
          const atBottom = Math.abs(afterTop - beforeTop) < 5;
          statusEl.textContent = atBottom
            ? `At bottom / waiting (round ${stagnantRounds}) | Collected: ${collected.size} — click 'Load more' on page if shown, or Pause.`
            : `Waiting for more items (round ${stagnantRounds}) | Collected: ${collected.size} — click Pause to stop.`;
        }
      } else {
        stagnantRounds = 0;
        lastHeight = newHeight;
      }
    }, SCROLL_INTERVAL_MS);
  }

  // Build floating HUD
  const hud = document.createElement("div");
  hud.id = HUD_ID;
  hud.style.cssText = [
    "position:fixed",
    "right:16px",
    "bottom:16px",
    "z-index:2147483647",
    "width:360px",
    "background:#0f172a",
    "color:#f8fafc",
    "border:1px solid #334155",
    "border-radius:12px",
    "padding:12px",
    "font:12px/1.4 system-ui,-apple-system,sans-serif",
    "box-shadow:0 12px 32px rgba(0,0,0,0.45)",
  ].join(";");

  const bannerHtml =
    PLATFORM === "figma"
      ? `<div style="background:#064e3b;color:#a7f3d0;padding:6px 8px;border-radius:6px;margin-bottom:8px;">Figma Community defaults to <code>CC-BY-4.0</code> — verify individual file license before export.</div>`
      : `<div style="background:#78350f;color:#fde68a;padding:6px 8px;border-radius:6px;margin-bottom:8px;"><strong>Private reference mode</strong> — saved as <code>PRIVATE_REFERENCE</code> (segregated from permissive OSS shards). Collects title, alt text, description &amp; tags for prompts.</div>`;

  hud.innerHTML = `
    <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:8px;">
      <strong style="font-size:13px;">Athena Gallery Collector (${PLATFORM}) | <span id="${HUD_ID}-count">0</span></strong>
      <button id="${HUD_ID}-close" style="background:transparent;color:#94a3b8;border:none;cursor:pointer;font-size:15px;">×</button>
    </div>
    ${bannerHtml}
    <div style="display:grid;grid-template-columns:1fr 1fr;gap:6px;margin-bottom:8px;">
      <label style="display:flex;flex-direction:column;gap:2px;">
        <span style="color:#94a3b8;">License tag</span>
        <select id="${HUD_ID}-license" style="background:#1e293b;color:#f8fafc;border:1px solid #475569;border-radius:6px;padding:4px;"></select>
      </label>
      <label style="display:flex;flex-direction:column;gap:2px;">
        <span style="color:#94a3b8;">Domain</span>
        <select id="${HUD_ID}-domain" style="background:#1e293b;color:#f8fafc;border:1px solid #475569;border-radius:6px;padding:4px;"></select>
      </label>
    </div>
    <label style="display:flex;flex-direction:column;gap:2px;margin-bottom:8px;">
      <span style="color:#94a3b8;">Category tag</span>
      <input id="${HUD_ID}-cat" type="text" value="${PLATFORM}" style="background:#1e293b;color:#f8fafc;border:1px solid #475569;border-radius:6px;padding:4px 6px;" />
    </label>
    <div style="display:flex;flex-wrap:wrap;gap:6px;margin-bottom:8px;">
      <button id="${HUD_ID}-scroll" style="background:#2563eb;color:#fff;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;font-weight:600;">Auto-Scroll</button>
      <button id="${HUD_ID}-pause" disabled style="background:#334155;color:#f8fafc;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;">Pause</button>
      <button id="${HUD_ID}-scan" style="background:#334155;color:#f8fafc;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;">Scan Now</button>
      <button id="${HUD_ID}-dl" style="background:#059669;color:#fff;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;font-weight:600;">Download discovered_${PLATFORM}.jsonl</button>
    </div>
    <div id="${HUD_ID}-status" style="color:#cbd5e1;font-size:11px;">Ready. Strictly read-only DOM scan.</div>
  `;

  document.body.appendChild(hud);

  const countEl = document.getElementById(`${HUD_ID}-count`);
  const statusEl = document.getElementById(`${HUD_ID}-status`);
  const licenseSelect = document.getElementById(`${HUD_ID}-license`);
  const domainSelect = document.getElementById(`${HUD_ID}-domain`);
  const categoryEl = document.getElementById(`${HUD_ID}-cat`);
  const scrollBtn = document.getElementById(`${HUD_ID}-scroll`);
  const pauseBtn = document.getElementById(`${HUD_ID}-pause`);
  const scanBtn = document.getElementById(`${HUD_ID}-scan`);
  const dlBtn = document.getElementById(`${HUD_ID}-dl`);
  const closeBtn = document.getElementById(`${HUD_ID}-close`);

  for (const optVal of LICENSE_OPTIONS) {
    const opt = document.createElement("option");
    opt.value = optVal;
    opt.textContent = optVal;
    if (optVal === DEFAULT_LICENSE) opt.selected = true;
    licenseSelect.appendChild(opt);
  }
  for (const optVal of DOMAIN_OPTIONS) {
    const opt = document.createElement("option");
    opt.value = optVal;
    opt.textContent = optVal;
    domainSelect.appendChild(opt);
  }

  scrollBtn.addEventListener("click", startScroll);
  pauseBtn.addEventListener("click", () => stopScroll("Paused by user."));
  scanBtn.addEventListener("click", () => extractVisibleCards());
  dlBtn.addEventListener("click", downloadJsonl);
  closeBtn.addEventListener("click", () => {
    stopScroll();
    hud.remove();
  });

  extractVisibleCards();
})();
