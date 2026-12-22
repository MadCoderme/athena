/*
 * Odyssey AI — Athena Lite: Read-Only Behance Creative Commons Exporter
 * =====================================================================
 *
 * USAGE:
 *   1. Open Behance in your browser and ENABLE a Creative Commons license filter
 *      in the Behance UI BEFORE collecting:
 *        - Search UI: Search -> Filters -> Creative Commons (BY / BY-SA / CC0)
 *        - Example URLs:
 *            https://www.behance.net/search/projects?field=ui%2Fux&license=by
 *            https://www.behance.net/search/projects?field=graphic+design&license=by-sa
 *            https://www.behance.net/search/projects?field=web+design&license=cc0
 *            https://www.behance.net/search/projects?field=typography&license=by
 * NOTE: Behance no longer offers a Creative Commons search filter.
 * For Behance, Dribbble, and other galleries (plus title/description/tags text
 * collection for training prompts), prefer `design_gallery_exporter.js`.
 * Use this script only when manually exporting individual CC-licensed pages.
 *   2. Open DevTools (F12 / Ctrl+Shift+I) -> Console tab.
 *   3. Paste this entire file into the Console and press Enter.
 *   4. Use the floating bottom-right HUD:
 *        - Confirm/select the active CC license tag (only if verified on page!)
 *        - Optionally set a category/domain tag
 *        - Click [Auto-Scroll] to politely scroll (1800ms interval), [Pause] anytime
 *        - Click [Download discovered_designs.jsonl] when done
 *
 * SAFETY & PRIVACY:
 *   - Strictly READ-ONLY: reads only visible project card DOM metadata.
 *   - Never reads document.cookie, localStorage tokens, or auth headers.
 *   - Never clicks through or bypasses login walls, CAPTCHAs, or anti-bot gates.
 *   - Automatically pauses scrolling if a modal, login prompt, or CAPTCHA appears.
 */
(() => {
  "use strict";

  const HUD_ID = "athena-lite-cc-hud";
  const existing = document.getElementById(HUD_ID);
  if (existing) {
    existing.remove();
  }

  const SCROLL_INTERVAL_MS = 1800;
  const LICENSE_OPTIONS = [
    "CC-BY-4.0",
    "CC-BY-SA-4.0",
    "CC0-1.0",
    "CC-BY-3.0",
    "CC-BY-SA-3.0",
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

  // Canonical Behance URL -> record object
  const collected = new Map();
  let scrollTimer = null;
  let lastHeight = 0;
  let stagnantRounds = 0;

  function detectUrlLicenseFilter() {
    const href = window.location.href.toLowerCase();
    const params = new URLSearchParams(window.location.search);
    const lic = (params.get("license") || params.get("licenses") || "").toLowerCase();
    const pageText = (document.body ? document.body.innerText : "").slice(0, 8000).toLowerCase();

    if (lic.includes("cc0") || lic.includes("publicdomain") || lic.includes("no_copyright")) {
      return { detected: true, spdx: "CC0-1.0", source: "url_param" };
    }
    if (lic.includes("by-sa") || lic.includes("bysa")) {
      return { detected: true, spdx: "CC-BY-SA-4.0", source: "url_param" };
    }
    if (lic === "by" || lic.includes("license=by")) {
      return { detected: true, spdx: "CC-BY-4.0", source: "url_param" };
    }
    if (lic.includes("by-nc-sa")) {
      return { detected: true, spdx: "CC-BY-NC-SA-4.0", source: "url_param" };
    }
    if (lic.includes("by-nc")) {
      return { detected: true, spdx: "CC-BY-NC-4.0", source: "url_param" };
    }
    if (href.includes("creative") || pageText.includes("creative commons")) {
      return { detected: true, spdx: "UNKNOWN_CHECK_PAGE", source: "page_text_hint" };
    }
    return { detected: false, spdx: "UNKNOWN_CHECK_PAGE", source: "none" };
  }

  function detectBlockingGate() {
    // Check common CAPTCHA / anti-bot / login modal signatures without interacting with them.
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

  function canonicalGalleryUrl(rawHref) {
    try {
      const u = new URL(rawHref, window.location.origin);
      const m = u.pathname.match(/\/gallery\/(\d+)(?:\/([^/?#]+))?/);
      if (!m) return null;
      const slug = m[2] ? `/${m[2]}` : "";
      return {
        id: `behance_${m[1]}`,
        projectId: m[1],
        url: `https://www.behance.net/gallery/${m[1]}${slug}`,
      };
    } catch {
      return null;
    }
  }

  function pickHighestResImage(img) {
    if (!img) return "";
    const srcset = img.getAttribute("srcset") || "";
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
    const src = img.currentSrc || img.getAttribute("src") || "";
    return src.startsWith("http") ? src : "";
  }

  function detectCardLicenseBadge(cardEl, fallbackSpdx) {
    if (!cardEl) return fallbackSpdx;
    const text = (
      cardEl.getAttribute("aria-label") ||
      ""
    ) + " " + (cardEl.innerText || "");
    const lower = text.toLowerCase();
    if (lower.includes("all rights reserved")) return "ALL_RIGHTS_RESERVED";
    if (lower.includes("no deriv") || lower.includes("by-nd")) return "CC-BY-ND-4.0";
    if (lower.includes("cc0") || lower.includes("public domain")) return "CC0-1.0";
    if (lower.includes("by-nc-sa")) return "CC-BY-NC-SA-4.0";
    if (lower.includes("by-nc")) return "CC-BY-NC-4.0";
    if (lower.includes("by-sa")) return "CC-BY-SA-4.0";
    if (lower.includes("cc by") || lower.includes("cc-by")) return "CC-BY-4.0";
    return fallbackSpdx;
  }

  function extractVisibleCards() {
    const activeLicense = licenseSelect.value;
    const activeDomain = domainSelect.value;
    const categoryInput = categoryEl.value.trim() || "behance_cc";
    const anchors = document.querySelectorAll('a[href*="/gallery/"]');
    let added = 0;

    for (const a of anchors) {
      const canon = canonicalGalleryUrl(a.getAttribute("href") || "");
      if (!canon) continue;

      // Climb to card container to find cover image, title, author, and license hint
      const card =
        a.closest(
          '[class*="ProjectCover"], [class*="Cover-root"], [class*="GalleryCard"], article, li'
        ) || a.parentElement;
      if (!card) continue;

      const img = card.querySelector("img");
      const imageUrl = pickHighestResImage(img);
      if (!imageUrl) continue;

      // Extract title
      const titleEl = card.querySelector(
        '[class*="Title"], [class*="title"], h2, h3, a[title]'
      );
      const title = (
        (titleEl && (titleEl.getAttribute("title") || titleEl.textContent)) ||
        (img && img.getAttribute("alt")) ||
        a.getAttribute("title") ||
        a.textContent ||
        ""
      )
        .replace(/\s+/g, " ")
        .trim()
        .slice(0, 200);

      // Extract author
      const ownerEl = card.querySelector(
        '[class*="Owner"] a, [class*="owner"] a, [class*="Owners"], [class*="author"], a[href*="behance.net/"]:not([href*="/gallery/"])'
      );
      const author = (ownerEl ? ownerEl.textContent : "")
        .replace(/\s+/g, " ")
        .trim()
        .slice(0, 120);

      const licenseSpdx = detectCardLicenseBadge(card, activeLicense);

      if (!collected.has(canon.url)) {
        collected.set(canon.url, {
          id: canon.id,
          source_platform: "behance",
          source_url: canon.url,
          image_url: imageUrl,
          title,
          author,
          license_spdx: licenseSpdx,
          category: categoryInput,
          domain: activeDomain,
          collected_at: new Date().toISOString(),
        });
        added++;
      } else {
        // Enrich missing metadata if newly visible
        const prev = collected.get(canon.url);
        if (!prev.title && title) prev.title = title;
        if (!prev.author && author) prev.author = author;
        if (!prev.image_url && imageUrl) prev.image_url = imageUrl;
      }
    }

    countEl.textContent = String(collected.size);
    if (added > 0) {
      statusEl.textContent = `Captured +${added} new project(s).`;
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
      statusEl.textContent = "Nothing collected yet — scroll cards into view first.";
      return;
    }
    const blob = new Blob([lines.join("\n") + "\n"], {
      type: "application/x-ndjson;charset=utf-8",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "discovered_designs.jsonl";
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    statusEl.textContent = `Downloaded ${lines.length} records to discovered_designs.jsonl.`;
  }

  function stopScroll(reason) {
    if (scrollTimer !== null) {
      clearInterval(scrollTimer);
      scrollTimer = null;
    }
    scrollBtn.disabled = false;
    pauseBtn.disabled = true;
    if (reason) statusEl.textContent = reason;
  }

  function startScroll() {
    if (scrollTimer !== null) return;
    stagnantRounds = 0;
    lastHeight = document.documentElement.scrollHeight;
    scrollBtn.disabled = true;
    pauseBtn.disabled = false;
    statusEl.textContent = `Auto-scrolling every ${SCROLL_INTERVAL_MS}ms...`;
    extractVisibleCards();

    scrollTimer = setInterval(() => {
      const gate = detectBlockingGate();
      if (gate) {
        stopScroll(gate);
        return;
      }
      window.scrollBy({
        top: Math.max(480, Math.round(window.innerHeight * 0.85)),
        behavior: "smooth",
      });
      const added = extractVisibleCards();
      const newHeight = document.documentElement.scrollHeight;
      if (newHeight === lastHeight && added === 0) {
        stagnantRounds++;
        if (stagnantRounds >= 5) {
          stopScroll("Reached end of feed (no new cards). Ready to download.");
        }
      } else {
        stagnantRounds = 0;
        lastHeight = newHeight;
      }
    }, SCROLL_INTERVAL_MS);
  }

  // Build floating HUD
  const urlLic = detectUrlLicenseFilter();
  const hud = document.createElement("div");
  hud.id = HUD_ID;
  hud.style.cssText = [
    "position:fixed",
    "right:16px",
    "bottom:16px",
    "z-index:2147483647",
    "width:340px",
    "background:#0f172a",
    "color:#f8fafc",
    "border:1px solid #334155",
    "border-radius:12px",
    "padding:12px",
    "font:12px/1.4 system-ui,-apple-system,sans-serif",
    "box-shadow:0 12px 32px rgba(0,0,0,0.45)",
  ].join(";");

  const warningHtml = urlLic.detected
    ? `<div style="background:#064e3b;color:#a7f3d0;padding:6px 8px;border-radius:6px;margin-bottom:8px;">CC filter hint detected (${urlLic.source}: ${urlLic.spdx}). Confirm license badge before export.</div>`
    : `<div style="background:#7f1d1d;color:#fecaca;padding:6px 8px;border-radius:6px;margin-bottom:8px;"><strong>Warning:</strong> No Creative Commons filter detected in URL/page! Enable CC filter in Behance UI first.</div>`;

  hud.innerHTML = `
    <div style="display:flex;justify-content:space-between;align-items:center;margin-bottom:8px;">
      <strong style="font-size:13px;">Athena CC Collector | Collected: <span id="${HUD_ID}-count">0</span></strong>
      <button id="${HUD_ID}-close" style="background:transparent;color:#94a3b8;border:none;cursor:pointer;font-size:15px;">×</button>
    </div>
    ${warningHtml}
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
      <input id="${HUD_ID}-cat" type="text" value="behance_cc" style="background:#1e293b;color:#f8fafc;border:1px solid #475569;border-radius:6px;padding:4px 6px;" />
    </label>
    <div style="display:flex;flex-wrap:wrap;gap:6px;margin-bottom:8px;">
      <button id="${HUD_ID}-scroll" style="background:#2563eb;color:#fff;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;font-weight:600;">Auto-Scroll</button>
      <button id="${HUD_ID}-pause" disabled style="background:#334155;color:#f8fafc;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;">Pause</button>
      <button id="${HUD_ID}-scan" style="background:#334155;color:#f8fafc;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;">Scan Now</button>
      <button id="${HUD_ID}-dl" style="background:#059669;color:#fff;border:none;border-radius:6px;padding:6px 10px;cursor:pointer;font-weight:600;">Download discovered_designs.jsonl</button>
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
    if (optVal === urlLic.spdx) opt.selected = true;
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

  // Initial passive scan of already-visible cards
  extractVisibleCards();
})();
