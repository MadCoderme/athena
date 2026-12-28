export function formatTokens(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}

export function shortModelName(model: string): string {
  const afterSlash = model.includes('/') ? model.split('/').pop() ?? model : model;
  return afterSlash.length > 22 ? `${afterSlash.slice(0, 21)}…` : afterSlash;
}

export function formatRelativeTime(iso: string): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return '';
  const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (diffSec < 60) return 'just now';
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  return `${Math.floor(diffSec / 86400)}d ago`;
}

export interface DiffRow {
  kind: 'context' | 'add' | 'del' | 'hunk' | 'meta';
  oldLine: number | null;
  newLine: number | null;
  text: string;
}

export interface SplitDiffRow {
  left: DiffRow | null;
  right: DiffRow | null;
  hunkText?: string;
}

export function parseUnifiedDiff(unified: string): DiffRow[] {
  const rows: DiffRow[] = [];
  let oldNum = 0;
  let newNum = 0;

  for (const raw of unified.split('\n')) {
    if (raw.startsWith('diff ') || raw.startsWith('index ') || raw.startsWith('---') || raw.startsWith('+++')) {
      rows.push({ kind: 'meta', oldLine: null, newLine: null, text: raw });
      continue;
    }
    const hunkMatch = raw.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
    if (hunkMatch) {
      oldNum = Number(hunkMatch[1]);
      newNum = Number(hunkMatch[2]);
      rows.push({ kind: 'hunk', oldLine: null, newLine: null, text: raw });
      continue;
    }
    if (raw.startsWith('+')) {
      rows.push({ kind: 'add', oldLine: null, newLine: newNum++, text: raw.slice(1) });
    } else if (raw.startsWith('-')) {
      rows.push({ kind: 'del', oldLine: oldNum++, newLine: null, text: raw.slice(1) });
    } else if (raw.startsWith(' ')) {
      rows.push({ kind: 'context', oldLine: oldNum++, newLine: newNum++, text: raw.slice(1) });
    } else if (raw.length > 0) {
      rows.push({ kind: 'context', oldLine: null, newLine: null, text: raw });
    }
  }
  return rows;
}

export function buildSplitDiffRows(rows: DiffRow[]): SplitDiffRow[] {
  const out: SplitDiffRow[] = [];
  let i = 0;
  while (i < rows.length) {
    const r = rows[i];
    if (r.kind === 'meta') {
      i += 1;
      continue;
    }
    if (r.kind === 'hunk') {
      out.push({ left: null, right: null, hunkText: r.text });
      i += 1;
      continue;
    }
    if (r.kind === 'context') {
      out.push({ left: r, right: r });
      i += 1;
      continue;
    }
    // Pair consecutive deletions with additions cleanly.
    const dels: DiffRow[] = [];
    const adds: DiffRow[] = [];
    while (i < rows.length && rows[i].kind === 'del') {
      dels.push(rows[i++]);
    }
    while (i < rows.length && rows[i].kind === 'add') {
      adds.push(rows[i++]);
    }
    const maxLen = Math.max(dels.length, adds.length);
    for (let j = 0; j < maxLen; j++) {
      out.push({ left: dels[j] ?? null, right: adds[j] ?? null });
    }
  }
  return out;
}

export function extractScreenshotDataUrl(summary: string): string | null {
  const match = summary.match(/data:image\/(?:png|jpeg|webp);base64,[A-Za-z0-9+/=]+/);
  return match ? match[0] : null;
}

export function calcCacheHitPct(usage: { input: number; cache_read: number; cache_write: number }): number {
  const totalIn = usage.input + usage.cache_read + usage.cache_write;
  if (totalIn <= 0) return 0;
  return (usage.cache_read / totalIn) * 100;
}
