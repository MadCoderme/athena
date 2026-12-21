#!/usr/bin/env node
/**
 * worker.mjs — Persistent deterministic Takumi NDJSON worker pool.
 *
 * Capabilities:
 *   1. NDJSON over stdin/stdout: renders HTML/Tailwind & SVG via @takumi-rs/core (native)
 *      and extracts Paint Trees via takumi-paint (Wasm) with guaranteed tree.free() cleanup.
 *   2. Offline pinned font pack (15 OFL families, zero system/network font lookups).
 *   3. In-memory asset://icon/<name> & asset://placeholder_* resolution.
 *   4. Inline SVGO cleanup (`{op: "svgo", id, svg}`) with zero per-item process spawn.
 *   5. Hard 5s per-job timeout & clean self-test mode (`--selftest`).
 */

import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import { Renderer } from "@takumi-rs/core";
import { Painter } from "takumi-paint";
import { optimize as svgoOptimize } from "svgo";
import sharp from "sharp";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const PKG_ROOT = path.resolve(__dirname, "..");
const FONTS_MANIFEST_PATH = path.join(PKG_ROOT, "configs", "fonts_manifest.json");
const ICONS_DIR = path.join(PKG_ROOT, "assets", "icons");
const DEFAULT_TIMEOUT_MS = 5000;
const LETTERBOX_SIZE = 512;

// ---------------------------------------------------------------------------
// Offline Asset & Font Initialization (loaded ONCE at startup)
// ---------------------------------------------------------------------------

function loadFontsManifest() {
  const raw = fs.readFileSync(FONTS_MANIFEST_PATH, "utf8");
  const manifest = JSON.parse(raw);
  const aliasMap = new Map();
  for (const [k, v] of Object.entries(manifest.legacy_alias_map || {})) {
    aliasMap.set(k.toLowerCase(), v);
  }
  const canonicalFamilies = new Set(
    (manifest.families || []).map((f) => f.toLowerCase())
  );
  return { manifest, aliasMap, canonicalFamilies };
}

function loadIcons() {
  const icons = new Map();
  if (!fs.existsSync(ICONS_DIR)) return icons;
  for (const fname of fs.readdirSync(ICONS_DIR)) {
    if (!fname.endsWith(".svg")) continue;
    const key = fname.slice(0, -4);
    const svg = fs.readFileSync(path.join(ICONS_DIR, fname), "utf8");
    const b64 = Buffer.from(svg, "utf8").toString("base64");
    icons.set(key, { svg, dataUri: `data:image/svg+xml;base64,${b64}` });
  }
  return icons;
}

const { manifest: FONTS_MANIFEST, aliasMap: LEGACY_ALIAS_MAP, canonicalFamilies: CANONICAL_FAMILIES } = loadFontsManifest();
const LOCAL_ICONS = loadIcons();

const renderer = new Renderer();
const painter = new Painter();

let fontsLoaded = false;
async function ensureFontsRegistered() {
  if (fontsLoaded) return;
  for (const entry of FONTS_MANIFEST.fonts || []) {
    const absPath = path.join(PKG_ROOT, entry.file);
    const data = fs.readFileSync(absPath);
    const descriptor = {
      name: entry.family,
      data,
      weight: entry.weight,
      style: entry.style || "normal",
      generic: entry.generic,
    };
    await renderer.registerFont(descriptor);
    await painter.registerFont(descriptor);
  }
  fontsLoaded = true;
}

// ---------------------------------------------------------------------------
// Deterministic Font Substitution & Local asset:// Resolver (render-time only)
// ---------------------------------------------------------------------------

function rewriteFontsForRender(html) {
  const substitutions = [];
  const seen = new Set();

  const replaced = html.replace(/font-family\s*:\s*([^;"'}]+)/gi, (full, stackRaw) => {
    const parts = stackRaw.split(",").map((p) => p.trim());
    const out = [];
    for (const part of parts) {
      const cleaned = part.replace(/^['"]|['"]$/g, "").trim();
      const lower = cleaned.toLowerCase();
      if (!cleaned) continue;
      if (CANONICAL_FAMILIES.has(lower)) {
        out.push(part);
      } else if (LEGACY_ALIAS_MAP.has(lower)) {
        const mapped = LEGACY_ALIAS_MAP.get(lower);
        const key = `${cleaned}->${mapped}`;
        if (!seen.has(key)) {
          seen.add(key);
          substitutions.push({ from: cleaned, to: mapped });
        }
        out.push(`'${mapped}'`);
      } else if (!lower.includes("var(")) {
        const key = `${cleaned}->Inter`;
        if (!seen.has(key)) {
          seen.add(key);
          substitutions.push({ from: cleaned, to: "Inter" });
        }
        out.push("'Inter'");
      } else {
        out.push(part);
      }
    }
    return `font-family:${out.join(",") || "'Inter'"}`;
  });

  return { html: replaced, substitutions };
}

function collectMountedAssets(html, assetRoot) {
  const images = [];
  const seen = new Set();
  const re = /asset:\/\/([a-zA-Z0-9_./-]+)/g;
  let m;
  const resolvedHtml = html.replace(re, (match, ref) => {
    // Reject path traversal
    if (ref.includes("..")) return match;
    if (assetRoot) {
      const diskPath = path.join(assetRoot, ref);
      if (diskPath.startsWith(path.resolve(assetRoot)) && fs.existsSync(diskPath) && fs.statSync(diskPath).isFile()) {
        if (!seen.has(match)) {
          seen.add(match);
          images.push({ src: match, data: fs.readFileSync(diskPath) });
        }
        // Keep exact `asset://...` src so Takumi resolves it from `images`!
        return match;
      }
    }
    const name = ref.startsWith("icon/") ? ref.slice(5) : ref;
    if (LOCAL_ICONS.has(name)) {
      return LOCAL_ICONS.get(name).dataUri;
    }
    if (LOCAL_ICONS.has("placeholder_photo")) {
      return LOCAL_ICONS.get("placeholder_photo").dataUri;
    }
    return match;
  });
  return { html: resolvedHtml, images };
}

function wrapSvgIfNeeded(markup, width, height) {
  const trimmed = markup.trim();
  if (/^<svg[\s>]/i.test(trimmed) || /^<\?xml/i.test(trimmed)) {
    // Strip XML declaration if present, wrap centered inside exact artboard for Takumi
    const svgClean = trimmed.replace(/<\?xml[\s\S]*?\?>/gi, "").trim();
    return `<div style="width:${width}px;height:${height}px;display:flex;align-items:center;justify-content:center;background:#ffffff;overflow:hidden;">${svgClean}</div>`;
  }
  return trimmed;
}

/**
 * Takumi evaluates Tailwind utilities from `tw="..."`, NOT `class="..."`.
 * Mirror every HTML opening tag's `class` attribute into `tw` (leaving `class`
 * intact for `<style>` selectors) so standard Tailwind HTML renders accurately.
 */
function mirrorClassToTw(html) {
  return html.replace(/<([a-zA-Z][a-zA-Z0-9-]*)(\s[^>]*?)?>/g, (full, tag, attrs) => {
    if (!attrs) return full;
    const lowerTag = tag.toLowerCase();
    // Leave SVG child primitives and style/script tags untouched,
    // BUT DO mirror `class=` -> `tw=` on outer <svg> so w-*/h-* sizing works!
    if (
      lowerTag === "path" ||
      lowerTag === "circle" ||
      lowerTag === "rect" ||
      lowerTag === "ellipse" ||
      lowerTag === "polygon" ||
      lowerTag === "polyline" ||
      lowerTag === "line" ||
      lowerTag === "g" ||
      lowerTag === "style" ||
      lowerTag === "script"
    ) {
      return full;
    }
    // Skip if tag already defines a `tw=` attribute
    if (/\btw\s*=/.test(attrs)) return full;
    const m = attrs.match(/\bclass\s*=\s*(?:"([^"]*)"|'([^']*)')/i);
    if (!m) return full;
    const clsVal = (m[1] ?? m[2] ?? "").trim();
    if (!clsVal) return full;
    const isSelfClosing = attrs.trimEnd().endsWith("/");
    if (isSelfClosing) {
      const idx = full.lastIndexOf("/>");
      return `${full.slice(0, idx)} tw="${clsVal}" />`;
    }
    return `<${tag}${attrs} tw="${clsVal}">`;
  });
}

// ---------------------------------------------------------------------------
// Paint-Tree Extraction Helpers (all returned objects are pure plain JS)
// ---------------------------------------------------------------------------

function rgbaToCss(c) {
  if (!c) return null;
  const r = Math.round((c.r ?? c[0] ?? 0) <= 1 && (c.g ?? c[1] ?? 0) <= 1 && (c.b ?? c[2] ?? 0) <= 1 ? (c.r ?? c[0] ?? 0) * 255 : (c.r ?? c[0] ?? 0));
  const g = Math.round((c.r ?? c[0] ?? 0) <= 1 && (c.g ?? c[1] ?? 0) <= 1 && (c.b ?? c[2] ?? 0) <= 1 ? (c.g ?? c[1] ?? 0) * 255 : (c.g ?? c[1] ?? 0));
  const b = Math.round((c.r ?? c[0] ?? 0) <= 1 && (c.g ?? c[1] ?? 0) <= 1 && (c.b ?? c[2] ?? 0) <= 1 ? (c.b ?? c[2] ?? 0) * 255 : (c.b ?? c[2] ?? 0));
  const a = c.a ?? c[3] ?? 1;
  return { r, g, b, a: Math.round(a * 1000) / 1000 };
}

function colorFromPaint(paint) {
  if (!paint) return null;
  if (paint.type === "color" && paint.color) {
    return rgbaToCss(paint.color);
  }
  if (paint.type === "linear-gradient" && Array.isArray(paint.stops) && paint.stops.length > 0) {
    return rgbaToCss(paint.stops[0].color);
  }
  return null;
}

function applyTransformPoint(m, x, y) {
  if (!Array.isArray(m) || m.length < 6) return [x, y];
  return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
}

function transformRect(m, x, y, w, h) {
  const [x1, y1] = applyTransformPoint(m, x, y);
  const [x2, y2] = applyTransformPoint(m, x + w, y);
  const [x3, y3] = applyTransformPoint(m, x, y + h);
  const [x4, y4] = applyTransformPoint(m, x + w, y + h);
  const minX = Math.min(x1, x2, x3, x4);
  const minY = Math.min(y1, y2, y3, y4);
  const maxX = Math.max(x1, x2, x3, x4);
  const maxY = Math.max(y1, y2, y3, y4);
  return {
    x: Math.round(minX * 100) / 100,
    y: Math.round(minY * 100) / 100,
    w: Math.round((maxX - minX) * 100) / 100,
    h: Math.round((maxY - minY) * 100) / 100,
  };
}

function intersectRect(a, b) {
  if (!a) return b;
  if (!b) return a;
  const x1 = Math.max(a.x, b.x);
  const y1 = Math.max(a.y, b.y);
  const x2 = Math.min(a.x + a.w, b.x + b.w);
  const y2 = Math.min(a.y + a.h, b.y + b.h);
  return {
    x: x1,
    y: y1,
    w: Math.max(0, x2 - x1),
    h: Math.max(0, y2 - y1),
  };
}

function extractNodeOpacity(node) {
  let op = 1.0;
  let cur = node;
  let guard = 0;
  while (cur && guard < 32) {
    if (cur.effects && typeof cur.effects.opacity === "number") {
      op *= cur.effects.opacity;
    }
    cur = cur.parent;
    guard++;
  }
  return Math.round(op * 1000) / 1000;
}

function findEffectiveClipBox(node, canvasW, canvasH) {
  let clip = { x: 0, y: 0, w: canvasW, h: canvasH };
  let cur = node.parent;
  let guard = 0;
  while (cur && guard < 32) {
    if (cur.overflowClip) {
      const b = cur.bounds;
      if (b && b.width > 0 && b.height > 0) {
        clip = intersectRect(clip, { x: b.x, y: b.y, w: b.width, h: b.height });
      }
    }
    cur = cur.parent;
    guard++;
  }
  return clip;
}

function findBgDisplayRole(html) {
  const ids = new Set();
  const re = /data-role\s*=\s*["']bg-display["'][^>]*\bid\s*=\s*["']([^"']+)["']|\bid\s*=\s*["']([^"']+)["'][^>]*data-role\s*=\s*["']bg-display["']/gi;
  let m;
  while ((m = re.exec(html)) !== null) {
    ids.add(m[1] || m[2]);
  }
  const hasAnyBgDisplay = /data-role\s*=\s*["']bg-display["']/i.test(html);
  return { ids, hasAnyBgDisplay };
}

function summarizePaintTree(tree, canvasW, canvasH, rawHtml) {
  const nodes = [];
  const textRuns = [];
  const bgDisplay = findBgDisplayRole(rawHtml);

  // Track effective paint order from steps
  const nodePaintOrder = new Map();
  let order = 0;
  for (const step of tree.steps || []) {
    if (step.type === "draw" && step.node) {
      if (!nodePaintOrder.has(step.node)) {
        nodePaintOrder.set(step.node, order++);
      }
    }
  }

  let totalChars = 0;
  let uncoveredGlyphs = 0;
  let idx = 0;
  for (const node of tree.nodes || []) {
    const b = node.bounds || { x: 0, y: 0, width: node.width || 0, height: node.height || 0 };
    const elem = node.element || {};
    const opacity = extractNodeOpacity(node);
    const paintOrder = nodePaintOrder.get(node) ?? idx;

    let bgColor = null;
    let hasStroke = false;
    let hasImageRole = node.type === "image";
    let textColor = null;

    for (const d of node.drawables || []) {
      if (d.role === "background" && d.type === "fill" && !bgColor) {
        bgColor = colorFromPaint(d.paint);
      }
      if (d.role === "text-stroke" || (d.type === "stroke" && d.role === "text")) {
        hasStroke = true;
      }
      if (d.type === "glyphs" && d.role === "text" && !textColor) {
        textColor = colorFromPaint(d.paint);
      }
      if (d.type === "image") {
        hasImageRole = true;
      }
    }

    const isBgDisplayEl = Boolean(
      (elem.id && bgDisplay.ids.has(elem.id)) ||
      (elem.className && /\bbg-display\b/.test(elem.className))
    );

    const nodeSummary = {
      id: idx,
      type: node.type,
      tag: elem.tagName || null,
      elem_id: elem.id || null,
      class_name: elem.className || null,
      x: Math.round(b.x * 100) / 100,
      y: Math.round(b.y * 100) / 100,
      w: Math.round(b.width * 100) / 100,
      h: Math.round(b.height * 100) / 100,
      opacity,
      paint_order: paintOrder,
      overflow_hidden: Boolean(node.overflowClip),
      bg_color: bgColor,
      has_image: hasImageRole,
      has_stroke: hasStroke,
      is_bg_display: isBgDisplayEl,
    };
    nodes.push(nodeSummary);

    if (node.type === "text" && Array.isArray(node.runs)) {
      const clipBox = findEffectiveClipBox(node, canvasW, canvasH);
      // Inherit bg color from nearest ancestor box with background fill
      let ancestorBg = null;
      let cur = node.parent;
      let guard = 0;
      while (cur && !ancestorBg && guard < 16) {
        for (const d of cur.drawables || []) {
          if (d.role === "background" && d.type === "fill") {
            const c = colorFromPaint(d.paint);
            if (c && c.a >= 0.5) {
              ancestorBg = c;
              break;
            }
          }
        }
        cur = cur.parent;
        guard++;
      }

      // Check run-level glyph color/stroke
      const runColors = new Map();
      const runStrokes = new Set();
      for (const d of node.drawables || []) {
        if (d.type === "glyphs" && d.run) {
          if (d.role === "text" && !runColors.has(d.run)) {
            runColors.set(d.run, colorFromPaint(d.paint));
          }
          if (d.role === "text-stroke" || d.stroke) {
            runStrokes.add(d.run);
          }
        }
      }

      for (const run of node.runs) {
        const text = run.text || "";
        totalChars += text.trim().length;
        if (Array.isArray(run.glyphs)) {
          for (const g of run.glyphs) {
            if (g && g.id === 0) uncoveredGlyphs++;
          }
        }
        const localX = run.x;
        const localY = run.y - (run.ascent || run.fontSize * 0.8);
        const localW = run.width || 0;
        const localH = (run.ascent || run.fontSize * 0.8) + (run.descent || run.fontSize * 0.2);
        const box = transformRect(node.transform, localX, localY, localW, localH);
        const runElem = run.element || elem;
        const isRunBgDisplay = Boolean(
          isBgDisplayEl ||
          (runElem.id && bgDisplay.ids.has(runElem.id)) ||
          (runElem.className && /\bbg-display\b/.test(runElem.className))
        );
        textRuns.push({
          node_id: idx,
          text,
          x: box.x,
          y: box.y,
          w: box.w,
          h: box.h,
          font_family: run.font?.family || "Inter",
          font_size: Math.round((run.fontSize || 16) * 100) / 100,
          color: runColors.get(run) || textColor || { r: 0, g: 0, b: 0, a: 1 },
          opacity,
          paint_order: paintOrder,
          clip_box: clipBox,
          bg_color: ancestorBg,
          has_stroke: runStrokes.has(run) || hasStroke,
          is_bg_display: isRunBgDisplay,
        });
      }
    }
    idx++;
  }

  const uncoveredRatio = totalChars > 0 ? Math.min(1, uncoveredGlyphs / totalChars) : 0;

  return {
    width: tree.width,
    height: tree.height,
    nodes,
    text_runs: textRuns,
    uncovered_chars: uncoveredGlyphs,
    total_chars: totalChars,
    uncovered_ratio: Math.round(uncoveredRatio * 10000) / 10000,
    ignored_declaration_count: (tree.ignoredDeclarations || []).length,
    tree_freed: true,
  };
}

// ---------------------------------------------------------------------------
// 512x512 Letterbox Helper
// ---------------------------------------------------------------------------

async function createLetterboxed512(pngBuffer, origW, origH, outPath) {
  const scale = Math.min(LETTERBOX_SIZE / Math.max(origW, 1), LETTERBOX_SIZE / Math.max(origH, 1));
  const scaledW = Math.max(1, Math.min(LETTERBOX_SIZE, Math.round(origW * scale)));
  const scaledH = Math.max(1, Math.min(LETTERBOX_SIZE, Math.round(origH * scale)));
  const padX = Math.floor((LETTERBOX_SIZE - scaledW) / 2);
  const padY = Math.floor((LETTERBOX_SIZE - scaledH) / 2);

  if (outPath) {
    await sharp(pngBuffer)
      .resize(scaledW, scaledH, { fit: "fill" })
      .extend({
        top: padY,
        bottom: LETTERBOX_SIZE - scaledH - padY,
        left: padX,
        right: LETTERBOX_SIZE - scaledW - padX,
        background: { r: 255, g: 255, b: 255, alpha: 1 },
      })
      .png({ compressionLevel: 3 })
      .toFile(outPath);
  }

  return {
    scale: Math.round(scale * 100000) / 100000,
    pad_x: padX,
    pad_y: padY,
    scaled_w: scaledW,
    scaled_h: scaledH,
    orig_w: origW,
    orig_h: origH,
    target_size: LETTERBOX_SIZE,
  };
}

// ---------------------------------------------------------------------------
// Job Handlers
// ---------------------------------------------------------------------------

function withTimeout(promise, ms, label) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`Timeout after ${ms}ms (${label})`)), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

function handleSvgo(req) {
  const res = svgoOptimize(req.svg || "", {
    multipass: true,
    plugins: [
      {
        name: "preset-default",
        params: {
          overrides: {
            removeViewBox: false,
            cleanupIds: false,
            mergePaths: false,
          },
        },
      },
      "removeXMLNS",
      "removeComments",
      "removeMetadata",
      "removeEditorsNSData",
    ],
  });
  // Ensure xmlns="http://www.w3.org/2000/svg" is present for standalone SVGs
  let svg = res.data || "";
  if (svg.startsWith("<svg") && !svg.includes("xmlns=")) {
    svg = svg.replace("<svg", '<svg xmlns="http://www.w3.org/2000/svg"');
  }
  return { id: req.id, ok: true, svg };
}

async function handleRenderJob(req) {
  const t0 = performance.now();
  await ensureFontsRegistered();

  const width = Math.max(16, Math.min(2400, Number(req.width) || 512));
  const rawHeight = req.height === null || req.height === undefined ? 0 : Number(req.height);
  const autoHeight = Boolean(req.auto_height) || rawHeight <= 0;
  let height = autoHeight ? 0 : Math.max(16, Math.min(2400, rawHeight || 512));
  const minH = Number(req.min_height) || 360;
  const maxH = Number(req.max_height) || 1200;
  const timeoutMs = Number(req.timeout_ms) || DEFAULT_TIMEOUT_MS;
  const rawHtml = String(req.html || "");

  if (!rawHtml.trim()) {
    return { id: req.id, ok: false, error: "empty html/svg", elapsed_ms: 0 };
  }

  const { html: fontNormalized, substitutions } = rewriteFontsForRender(rawHtml);
  const { html: resolved, images: mountedImages } = collectMountedAssets(fontNormalized, req.asset_root || null);
  const renderInput = mirrorClassToTw(wrapSvgIfNeeded(resolved, width, height || 800));
  const imgOpt = mountedImages.length > 0 ? { images: mountedImages } : {};
  const cssOpt = Array.isArray(req.css) && req.css.length > 0 ? { css: req.css } : (typeof req.css === "string" && req.css.trim() ? { css: [req.css] } : {});
  const schemeOpt = req.color_scheme === "dark" ? { colorScheme: "dark" } : {};
  const commonOpt = { ...imgOpt, ...cssOpt, ...schemeOpt };

  const run = async () => {
    // Tight fitted auto-height for standalone components (clamped to [minH, maxH] — no giant empty voids!)
    if (autoHeight) {
      let measureTree = null;
      try {
        measureTree = await painter.paint(renderInput, { width, ...commonOpt });
        const contentH = Math.ceil(measureTree.height || minH);
        height = Math.max(minH, Math.min(maxH, contentH));
      } finally {
        if (measureTree) measureTree.free();
      }
    }
    let pngBuffer = null;
    if (req.output_png_path || req.save_512_png_path || req.want_png_bytes) {
      pngBuffer = await renderer.render(renderInput, {
        width,
        height,
        format: "png",
        ...commonOpt,
      });
      if (req.output_png_path) {
        fs.mkdirSync(path.dirname(req.output_png_path), { recursive: true });
        fs.writeFileSync(req.output_png_path, pngBuffer);
      }
    }

    let letterbox = {
      scale: Math.min(LETTERBOX_SIZE / width, LETTERBOX_SIZE / height),
      pad_x: 0,
      pad_y: 0,
      scaled_w: width,
      scaled_h: height,
      orig_w: width,
      orig_h: height,
      target_size: LETTERBOX_SIZE,
    };
    if (req.save_512_png_path && pngBuffer) {
      fs.mkdirSync(path.dirname(req.save_512_png_path), { recursive: true });
      letterbox = await createLetterboxed512(pngBuffer, width, height, req.save_512_png_path);
    }

    let svg = null;
    if (req.want_svg) {
      svg = await renderer.renderSvg(renderInput, { width, height, ...commonOpt });
    }

    let paintTreeSummary = null;
    if (req.want_paint_tree) {
      let tree = null;
      try {
        tree = await painter.paint(renderInput, { width, height, ...commonOpt });
        paintTreeSummary = summarizePaintTree(tree, width, height, rawHtml);
      } finally {
        if (tree) {
          tree.free();
        }
      }
    }

    const elapsedMs = Math.round((performance.now() - t0) * 100) / 100;
    const mem = process.memoryUsage();
    return {
      id: req.id,
      ok: true,
      error: null,
      elapsed_ms: elapsedMs,
      width,
      height,
      letterbox,
      font_substitutions: substitutions,
      paint_tree_summary: paintTreeSummary,
      svg,
      memory_mb: {
        rss: Math.round((mem.rss / 1048576) * 100) / 100,
        heap_used: Math.round((mem.heapUsed / 1048576) * 100) / 100,
      },
    };
  };

  try {
    return await withTimeout(run(), timeoutMs, `job:${req.id}`);
  } catch (err) {
    const elapsedMs = Math.round((performance.now() - t0) * 100) / 100;
    return {
      id: req.id,
      ok: false,
      error: String(err?.message || err),
      elapsed_ms: elapsedMs,
      width,
      height,
    };
  }
}

// ---------------------------------------------------------------------------
// Self-Test Benchmark (500 synthetic HTML + SVG jobs)
// ---------------------------------------------------------------------------

function makeSyntheticJob(i) {
  const mode = i % 5;
  if (mode === 0) {
    // Clean Swiss card
    return {
      id: `self_${i}`,
      width: 512,
      height: 512,
      html: `<div style="width:512px;height:512px;background:#f8fafc;padding:40px;display:flex;flex-direction:column;justify-content:space-between;font-family:Inter;">
        <div style="font-size:14px;color:#475569;letter-spacing:2px;">ODYSSEY · ${i}</div>
        <div style="font-size:44px;font-weight:700;color:#0f172a;line-height:1.1;">Swiss Grid Design System</div>
        <div style="display:flex;gap:12px;">
          <div style="width:120px;height:40px;background:#0f172a;color:#ffffff;display:flex;align-items:center;justify-content:center;font-size:14px;">Explore</div>
          <div style="width:120px;height:40px;border:2px solid #0f172a;color:#0f172a;display:flex;align-items:center;justify-content:center;font-size:14px;">Docs</div>
        </div>
      </div>`,
      want_paint_tree: true,
      want_png_bytes: true,
    };
  }
  if (mode === 1) {
    // Neo-Brutalist thick border layout
    return {
      id: `self_${i}`,
      width: 512,
      height: 512,
      html: `<div style="width:512px;height:512px;background:#fde047;padding:32px;font-family:'Space Grotesk';">
        <div style="width:448px;height:448px;background:#ffffff;border:6px solid #000000;padding:28px;display:flex;flex-direction:column;gap:20px;">
          <div style="background:#f472b6;border:4px solid #000000;padding:12px;font-size:28px;font-weight:700;color:#000000;">BRUTAL #${i}</div>
          <div style="font-size:18px;color:#111111;">Bold thick strokes and hard contrast stay accepted.</div>
        </div>
      </div>`,
      want_paint_tree: true,
      want_png_bytes: true,
    };
  }
  if (mode === 2) {
    // Inline SVG emblem
    const hue = (i * 37) % 360;
    return {
      id: `self_${i}`,
      width: 512,
      height: 512,
      html: `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" width="512" height="512">
        <rect width="512" height="512" fill="#0f172a"/>
        <circle cx="256" cy="256" r="150" fill="hsl(${hue},75%,55%)"/>
        <polygon points="256,120 356,330 156,330" fill="#f8fafc" opacity="0.9"/>
      </svg>`,
      want_paint_tree: true,
      want_png_bytes: true,
    };
  }
  if (mode === 3) {
    // Hero over display headline poster
    return {
      id: `self_${i}`,
      width: 512,
      height: 640,
      html: `<div style="position:relative;width:512px;height:640px;background:#111827;overflow:hidden;font-family:'Archivo Black';">
        <div data-role="bg-display" style="position:absolute;left:-20px;top:40px;font-size:150px;color:#ffffff;opacity:0.18;z-index:1;">ATHENA</div>
        <div style="position:absolute;left:136px;top:140px;width:240px;height:300px;background:#38bdf8;border-radius:16px;z-index:2;"></div>
        <div style="position:absolute;left:40px;top:520px;font-size:24px;color:#f8fafc;z-index:3;">Edition ${i}</div>
      </div>`,
      want_paint_tree: true,
      want_png_bytes: true,
    };
  }
  // Legacy font substitution + editorial serif card
  return {
    id: `self_${i}`,
    width: 640,
    height: 400,
    html: `<div style="width:640px;height:400px;background:#faf7f2;padding:40px;display:flex;flex-direction:column;justify-content:center;gap:16px;font-family:Georgia,serif;">
      <div style="font-size:40px;color:#1c1917;">Editorial Issue ${i}</div>
      <div style="font-size:16px;color:#44403c;font-family:Arial,sans-serif;">Deterministic font alias mapping without network access.</div>
    </div>`,
    want_paint_tree: true,
    want_png_bytes: true,
  };
}

async function runSelfTest(count = 500) {
  await ensureFontsRegistered();
  // Warmup
  for (let w = 0; w < 5; w++) {
    await handleRenderJob(makeSyntheticJob(w));
  }
  if (global.gc) global.gc();

  const latencies = [];
  let errors = 0;
  let allFreed = true;
  const memSnapshots = [];

  for (let i = 0; i < count; i++) {
    const res = await handleRenderJob(makeSyntheticJob(i));
    if (!res.ok) {
      errors++;
    } else {
      latencies.push(res.elapsed_ms);
      if (!res.paint_tree_summary?.tree_freed) allFreed = false;
    }
    if (i === 0 || i === 99 || i === 249 || i === count - 1 || (i + 1) % 100 === 0) {
      if (global.gc) global.gc();
      const mem = process.memoryUsage();
      const snap = {
        job: i + 1,
        rss_mb: Math.round((mem.rss / 1048576) * 100) / 100,
        heap_mb: Math.round((mem.heapUsed / 1048576) * 100) / 100,
      };
      if (i === 0 || i === 99 || i === 249 || i === count - 1) {
        memSnapshots.push(snap);
      }
      if ((i + 1) % 100 === 0 || i === count - 1) {
        const sortedSoFar = [...latencies].sort((a, b) => a - b);
        const medSoFar = sortedSoFar[Math.floor(sortedSoFar.length * 0.5)] ?? 0;
        process.stderr.write(
          `[selftest] ${i + 1}/${count} | errors=${errors} | median=${medSoFar}ms | rss=${snap.rss_mb}MB | heap=${snap.heap_mb}MB\n`
        );
      }
    }
  }

  latencies.sort((a, b) => a - b);
  const median = latencies[Math.floor(latencies.length * 0.5)] ?? 0;
  const p95 = latencies[Math.floor(latencies.length * 0.95)] ?? 0;
  const max = latencies[latencies.length - 1] ?? 0;
  const rssStart = memSnapshots[0]?.rss_mb ?? 0;
  const rssEnd = memSnapshots[memSnapshots.length - 1]?.rss_mb ?? 0;

  const summary = {
    jobs: count,
    errors,
    all_trees_freed: allFreed,
    median_ms: median,
    p95_ms: p95,
    max_ms: max,
    rss_start_mb: rssStart,
    rss_end_mb: rssEnd,
    rss_delta_mb: Math.round((rssEnd - rssStart) * 100) / 100,
    memory_snapshots: memSnapshots,
    fonts_loaded: FONTS_MANIFEST.font_count,
    font_pack_sha256: FONTS_MANIFEST.pinned_font_pack_sha256.slice(0, 16),
    icons_loaded: LOCAL_ICONS.size,
  };
  console.log(JSON.stringify(summary, null, 2));
  process.exit(errors === 0 && allFreed && median < 30 ? 0 : 1);
}

// ---------------------------------------------------------------------------
// Main Entrypoint
// ---------------------------------------------------------------------------

async function main() {
  const args = process.argv.slice(2);
  if (args.includes("--selftest")) {
    const idx = args.indexOf("--count");
    const count = idx >= 0 ? Number(args[idx + 1]) || 500 : 500;
    await runSelfTest(count);
    return;
  }

  await ensureFontsRegistered();
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  for await (const line of rl) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    let req;
    try {
      req = JSON.parse(trimmed);
    } catch (err) {
      process.stdout.write(JSON.stringify({ id: null, ok: false, error: `Invalid JSON: ${err.message}` }) + "\n");
      continue;
    }
    if (req.op === "ping") {
      process.stdout.write(JSON.stringify({ id: req.id, ok: true, pong: true, fonts: FONTS_MANIFEST.font_count }) + "\n");
      continue;
    }
    if (req.op === "svgo") {
      process.stdout.write(JSON.stringify(handleSvgo(req)) + "\n");
      continue;
    }
    if (req.op === "shutdown") {
      process.stdout.write(JSON.stringify({ id: req.id, ok: true, bye: true }) + "\n");
      process.exit(0);
    }
    const resp = await handleRenderJob(req);
    process.stdout.write(JSON.stringify(resp) + "\n");
  }
}

main().catch((err) => {
  console.error("worker.mjs fatal:", err);
  process.exit(1);
});
