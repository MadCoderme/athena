/**
 * odyssey_gfx_v01.js — Deterministic minimal vector math helpers for Athena Lite.
 * Zero external dependencies. Safe for Node.js ES modules and browser previews.
 */

const round2 = (n) => Math.round(n * 100) / 100;

/**
 * Convert a polyline of [x, y] control points into a smooth SVG cubic Bezier
 * path using centripetal/uniform Catmull-Rom interpolation.
 *
 * @param {Array<[number, number]>} points
 * @param {{ closed?: boolean, tension?: number }} [opts]
 * @returns {string} SVG path `d` attribute
 */
export function catmullRomToSvgPath(points, opts = {}) {
  const closed = Boolean(opts.closed);
  const tension = typeof opts.tension === "number" ? opts.tension : 1.0;

  if (!Array.isArray(points) || points.length === 0) return "";
  if (points.length === 1) {
    const [x, y] = points[0];
    return `M${round2(x)} ${round2(y)}`;
  }
  if (points.length === 2) {
    const [x0, y0] = points[0];
    const [x1, y1] = points[1];
    return `M${round2(x0)} ${round2(y0)} L${round2(x1)} ${round2(y1)}${closed ? " Z" : ""}`;
  }

  const n = points.length;
  const getPt = (i) => {
    if (closed) return points[((i % n) + n) % n];
    if (i < 0) return points[0];
    if (i >= n) return points[n - 1];
    return points[i];
  };

  const parts = [`M${round2(points[0][0])} ${round2(points[0][1])}`];
  const segments = closed ? n : n - 1;
  const scale = tension / 6;

  for (let i = 0; i < segments; i++) {
    const p0 = getPt(i - 1);
    const p1 = getPt(i);
    const p2 = getPt(i + 1);
    const p3 = getPt(i + 2);

    const cp1x = p1[0] + (p2[0] - p0[0]) * scale;
    const cp1y = p1[1] + (p2[1] - p0[1]) * scale;
    const cp2x = p2[0] - (p3[0] - p1[0]) * scale;
    const cp2y = p2[1] - (p3[1] - p1[1]) * scale;

    parts.push(
      `C${round2(cp1x)} ${round2(cp1y)} ${round2(cp2x)} ${round2(cp2y)} ${round2(p2[0])} ${round2(p2[1])}`
    );
  }

  if (closed) parts.push("Z");
  return parts.join(" ");
}

/**
 * Mirror a list of [x, y] points across the vertical line x = axisX.
 *
 * @param {Array<[number, number]>} points
 * @param {number} [axisX=256]
 * @returns {Array<[number, number]>}
 */
export function mirrorX(points, axisX = 256) {
  return points.map(([x, y]) => [round2(2 * axisX - x), round2(y)]);
}

/**
 * Emit an SVG <defs> clipPath plus clipped shading layer pair.
 *
 * @param {string} id - Unique clip identifier
 * @param {string} shapeD - Base silhouette path `d`
 * @param {string} shadeD - Shadow/highlight path `d`
 * @param {string} [fill="#000000"]
 * @param {number} [opacity=0.16]
 * @returns {{ defs: string, node: string }}
 */
export function clipShade(id, shapeD, shadeD, fill = "#000000", opacity = 0.16) {
  const safeId = String(id).replace(/[^a-zA-Z0-9_-]/g, "_");
  const defs = `<clipPath id="${safeId}"><path d="${shapeD}"/></clipPath>`;
  const node = `<path d="${shadeD}" fill="${fill}" opacity="${round2(opacity)}" clip-path="url(#${safeId})"/>`;
  return { defs, node };
}

/**
 * Convert polar coordinates (angle in degrees, 0 = right, -90 = up) to [x, y].
 *
 * @param {number} cx
 * @param {number} cy
 * @param {number} r
 * @param {number} angleDeg
 * @returns {[number, number]}
 */
export function polar(cx, cy, r, angleDeg) {
  const rad = (angleDeg * Math.PI) / 180;
  return [round2(cx + r * Math.cos(rad)), round2(cy + r * Math.sin(rad))];
}

/**
 * Generate vertices for a regular polygon centered at (cx, cy).
 *
 * @param {number} cx
 * @param {number} cy
 * @param {number} r
 * @param {number} sides
 * @param {number} [startDeg=-90]
 * @returns {Array<[number, number]>}
 */
export function regularPolygon(cx, cy, r, sides, startDeg = -90) {
  const count = Math.max(3, Math.floor(sides));
  const pts = [];
  for (let i = 0; i < count; i++) {
    pts.push(polar(cx, cy, r, startDeg + (360 * i) / count));
  }
  return pts;
}

/**
 * Compile a compact declarative odyssey-gfx scene spec into a standalone SVG string.
 *
 * @param {{
 *   viewBox?: string,
 *   background?: string,
 *   layers?: Array<object>
 * }} sceneSpec
 * @returns {string}
 */
export function compileOdysseyGfx(sceneSpec) {
  const viewBox = sceneSpec.viewBox || "0 0 512 512";
  const defs = [];
  const body = [];

  if (sceneSpec.background) {
    body.push(`<rect width="100%" height="100%" fill="${sceneSpec.background}"/>`);
  }

  for (const layer of sceneSpec.layers || []) {
    const fill = layer.fill ?? "none";
    const stroke = layer.stroke ? ` stroke="${layer.stroke}"` : "";
    const strokeWidth = layer.strokeWidth ? ` stroke-width="${round2(layer.strokeWidth)}"` : "";
    const strokeCap = layer.strokeLinecap ? ` stroke-linecap="${layer.strokeLinecap}"` : "";
    const strokeJoin = layer.strokeLinejoin ? ` stroke-linejoin="${layer.strokeLinejoin}"` : "";
    const opacity = typeof layer.opacity === "number" ? ` opacity="${round2(layer.opacity)}"` : "";

    if (layer.type === "spline" && Array.isArray(layer.points)) {
      const d = catmullRomToSvgPath(layer.points, {
        closed: layer.closed,
        tension: layer.tension,
      });
      body.push(`<path d="${d}" fill="${fill}"${stroke}${strokeWidth}${strokeCap}${strokeJoin}${opacity}/>`);
      if (layer.shade) {
        const shade = clipShade(
          layer.shade.id || `clip_${defs.length}`,
          d,
          layer.shade.d,
          layer.shade.fill || "#000000",
          layer.shade.opacity ?? 0.16
        );
        defs.push(shade.defs);
        body.push(shade.node);
      }
    } else if (layer.type === "polygon" && layer.sides) {
      const pts = regularPolygon(layer.cx, layer.cy, layer.r, layer.sides, layer.startDeg ?? -90);
      const ptsStr = pts.map(([x, y]) => `${x},${y}`).join(" ");
      body.push(`<polygon points="${ptsStr}" fill="${fill}"${stroke}${strokeWidth}${opacity}/>`);
    } else if (layer.type === "path" && layer.d) {
      body.push(`<path d="${layer.d}" fill="${fill}"${stroke}${strokeWidth}${strokeCap}${strokeJoin}${opacity}/>`);
    } else if (layer.type === "circle") {
      body.push(
        `<circle cx="${round2(layer.cx)}" cy="${round2(layer.cy)}" r="${round2(layer.r)}" fill="${fill}"${stroke}${strokeWidth}${opacity}/>`
      );
    } else if (layer.type === "rect") {
      const rx = layer.rx ? ` rx="${round2(layer.rx)}"` : "";
      body.push(
        `<rect x="${round2(layer.x)}" y="${round2(layer.y)}" width="${round2(layer.width)}" height="${round2(layer.height)}"${rx} fill="${fill}"${stroke}${strokeWidth}${opacity}/>`
      );
    }
  }

  const defsBlock = defs.length > 0 ? `<defs>${defs.join("")}</defs>` : "";
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${viewBox}" width="512" height="512">${defsBlock}${body.join("")}</svg>`;
}
