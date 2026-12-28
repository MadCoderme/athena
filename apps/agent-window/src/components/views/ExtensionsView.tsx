import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Download,
  Puzzle,
  Search,
  ShieldAlert,
  ShieldCheck,
  Sparkles,
  Trash2,
} from 'lucide-react';
import type { ExtensionOrSkillCard, ExtensionTrustCardDto } from '../../lib/types';
import { useAppStore } from '../../store/appStore';

export function ExtensionsView() {
  const { state, dispatch, client } = useAppStore();
  const [items, setItems] = useState<ExtensionOrSkillCard[]>([]);
  const [tab, setTab] = useState<'all' | 'extension' | 'skill'>('all');
  const [search, setSearch] = useState('');
  const [installSource, setInstallSource] = useState(state.deepLink ?? '');
  const [installScope, setInstallScope] = useState<'project' | 'global'>('project');
  const [staging, setStaging] = useState<ExtensionTrustCardDto | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const list = await client.listExtensionsAndSkills();
      setItems(list);
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  }, [client, dispatch]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return items.filter((it) => {
      if (tab !== 'all' && it.kind !== tab) return false;
      if (!q) return true;
      return (
        it.name.toLowerCase().includes(q) ||
        it.id.toLowerCase().includes(q) ||
        it.description.toLowerCase().includes(q)
      );
    });
  }, [items, search, tab]);

  const handleInspect = async (e: React.FormEvent) => {
    e.preventDefault();
    const src = installSource.trim();
    if (!src) return;
    setBusy(true);
    try {
      const card = await client.stageExtension(src);
      setStaging(card);
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    } finally {
      setBusy(false);
    }
  };

  const handleInstall = async () => {
    const src = installSource.trim();
    if (!src) return;
    setBusy(true);
    try {
      const id = await client.installExtension(src, installScope);
      setStaging(null);
      setInstallSource('');
      dispatch({ type: 'set_toast', toast: { text: `Installed ${id}`, level: 'info' } });
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    } finally {
      setBusy(false);
    }
  };

  const handleToggle = async (card: ExtensionOrSkillCard) => {
    if (card.kind !== 'extension') return;
    try {
      await client.toggleExtension(card.id, !card.enabled);
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleRemove = async (card: ExtensionOrSkillCard) => {
    try {
      await client.removeExtensionOrSkill(card.id, card.kind);
      dispatch({ type: 'set_toast', toast: { text: `Removed ${card.name}`, level: 'info' } });
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  return (
    <main className="flex-1 overflow-y-auto px-6 py-6">
      <div className="mx-auto w-full max-w-[960px] space-y-5">
        <div>
          <h1 className="text-lg font-semibold tracking-tight">Extensions &amp; Skills</h1>
          <p className="text-xs" style={{ color: 'var(--fg-muted)' }}>
            Unified skills, rules, MCP servers &amp; modular extensions with security scanning
          </p>
        </div>

        {/* 1-Click Install Bar */}
        <form
          onSubmit={(e) => void handleInspect(e)}
          className="flex flex-wrap items-center gap-2 rounded-[10px] border p-3"
          style={{
            backgroundColor: 'var(--bg-elevated)',
            borderColor: 'var(--border-subtle)',
          }}
        >
          <Download size={14} style={{ color: 'var(--accent)' }} />
          <input
            type="text"
            value={installSource}
            onChange={(e) => setInstallSource(e.target.value)}
            placeholder="github:owner/repo, ./local/path, or athena://ext/install?..."
            aria-label="Extension source"
            className="min-w-[240px] flex-1 bg-transparent font-mono text-xs outline-none placeholder:opacity-60"
            style={{ color: 'var(--fg-primary)' }}
          />
          <select
            value={installScope}
            onChange={(e) => setInstallScope(e.target.value as 'project' | 'global')}
            aria-label="Install scope"
            className="rounded-md border px-2 py-1 text-xs outline-none"
            style={{
              backgroundColor: 'var(--bg-surface)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-primary)',
            }}
          >
            <option value="project">Project</option>
            <option value="global">Global</option>
          </select>
          <button
            type="submit"
            disabled={busy || !installSource.trim()}
            className="athena-transition rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-40"
            style={{
              backgroundColor: 'var(--accent)',
              color: 'var(--accent-fg)',
            }}
          >
            {busy ? 'Scanning…' : 'Inspect'}
          </button>
        </form>

        {/* Inline Security Trust Card */}
        {staging && (
          <div
            role="region"
            aria-label="Security Trust Card"
            className="rounded-[10px] border p-4"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: staging.risk_level === 'high' ? 'var(--err)' : 'var(--warn)',
            }}
          >
            <div className="mb-1.5 flex items-center gap-2">
              {staging.risk_level === 'high' ? (
                <ShieldAlert size={15} style={{ color: 'var(--err)' }} />
              ) : (
                <ShieldCheck size={15} style={{ color: 'var(--ok)' }} />
              )}
              <span className="text-sm font-semibold">{staging.name}</span>
              <span className="font-mono text-[11px]" style={{ color: 'var(--fg-muted)' }}>
                v{staging.version}
              </span>
              <span
                className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase"
                style={{
                  backgroundColor:
                    staging.risk_level === 'high'
                      ? 'var(--err-bg)'
                      : staging.risk_level === 'medium'
                        ? 'var(--warn-bg)'
                        : 'var(--ok-bg)',
                  color:
                    staging.risk_level === 'high'
                      ? 'var(--err)'
                      : staging.risk_level === 'medium'
                        ? 'var(--warn)'
                        : 'var(--ok)',
                }}
              >
                {staging.risk_level} risk
              </span>
            </div>
            <p className="mb-2 text-xs" style={{ color: 'var(--fg-secondary)' }}>
              {staging.description}
            </p>
            <div className="mb-2 flex flex-wrap gap-3 font-mono text-[11px]" style={{ color: 'var(--fg-muted)' }}>
              <span>sha: {staging.commit_sha ? staging.commit_sha.slice(0, 8) : 'local'}</span>
              <span>~{staging.est_context_tokens} est. tokens</span>
              {staging.components_summary.length > 0 && (
                <span>{staging.components_summary.join(', ')}</span>
              )}
            </div>
            {staging.findings.length > 0 && (
              <div className="mb-3 space-y-1">
                {staging.findings.map((f, i) => (
                  <div key={i} className="font-mono text-[11px]" style={{ color: 'var(--err)' }}>
                    ! [{f.rule}] {f.detail}
                  </div>
                ))}
              </div>
            )}
            <div className="flex gap-2">
              <button
                type="button"
                disabled={busy}
                onClick={() => void handleInstall()}
                className="rounded-md px-3 py-1 text-xs font-medium disabled:opacity-40"
                style={{ backgroundColor: 'var(--accent)', color: 'var(--accent-fg)' }}
              >
                Approve &amp; Install
              </button>
              <button
                type="button"
                onClick={() => setStaging(null)}
                className="rounded-md border px-3 py-1 text-xs font-medium"
                style={{
                  backgroundColor: 'var(--bg-surface)',
                  borderColor: 'var(--border-subtle)',
                  color: 'var(--fg-secondary)',
                }}
              >
                Reject
              </button>
            </div>
          </div>
        )}

        {/* Filter Bar */}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex gap-1">
            {(['all', 'extension', 'skill'] as const).map((t) => (
              <button
                key={t}
                type="button"
                onClick={() => setTab(t)}
                className="rounded-md px-2.5 py-1 text-xs font-medium capitalize"
                style={{
                  backgroundColor: tab === t ? 'var(--accent-soft)' : 'transparent',
                  color: tab === t ? 'var(--accent)' : 'var(--fg-secondary)',
                }}
              >
                {t === 'all' ? 'All' : `${t}s`}
              </button>
            ))}
          </div>

          <div
            className="flex items-center gap-1.5 rounded-md border px-2.5 py-1"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
            }}
          >
            <Search size={12} style={{ color: 'var(--fg-muted)' }} />
            <input
              type="text"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Search installed…"
              className="w-44 bg-transparent text-xs outline-none placeholder:opacity-60"
              style={{ color: 'var(--fg-primary)' }}
            />
          </div>
        </div>

        {/* Card Grid */}
        {filtered.length === 0 ? (
          <div
            className="rounded-[10px] border p-8 text-center text-xs"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-muted)',
            }}
          >
            No installed extensions or skills match the filter.
          </div>
        ) : (
          <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
            {filtered.map((card) => (
              <div
                key={`${card.kind}-${card.id}`}
                className="flex flex-col rounded-[10px] border p-4"
                style={{
                  backgroundColor: 'var(--bg-elevated)',
                  borderColor: 'var(--border-subtle)',
                }}
              >
                <div className="mb-1.5 flex items-start justify-between gap-2">
                  <div className="flex min-w-0 items-center gap-2">
                    {card.kind === 'extension' ? (
                      <Puzzle size={14} style={{ color: 'var(--accent)' }} />
                    ) : (
                      <Sparkles size={14} style={{ color: 'var(--accent)' }} />
                    )}
                    <span className="truncate text-sm font-semibold">{card.name}</span>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    {card.kind === 'extension' && (
                      <button
                        type="button"
                        onClick={() => void handleToggle(card)}
                        className="rounded px-2 py-0.5 font-mono text-[10px] font-medium"
                        style={{
                          backgroundColor: card.enabled ? 'var(--ok-bg)' : 'var(--bg-surface)',
                          color: card.enabled ? 'var(--ok)' : 'var(--fg-muted)',
                        }}
                      >
                        {card.enabled ? 'ON' : 'OFF'}
                      </button>
                    )}
                    <button
                      type="button"
                      aria-label={`Remove ${card.name}`}
                      onClick={() => void handleRemove(card)}
                      className="rounded p-1 hover:opacity-80"
                      style={{ color: 'var(--err)' }}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                </div>
                <p className="mb-3 flex-1 text-xs leading-relaxed" style={{ color: 'var(--fg-secondary)' }}>
                  {card.description || 'No description provided.'}
                </p>
                <div className="tabular-nums flex flex-wrap items-center gap-1.5 font-mono text-[10px]" style={{ color: 'var(--fg-muted)' }}>
                  <span className="rounded px-1.5 py-0.5" style={{ backgroundColor: 'var(--bg-surface)' }}>
                    {card.format}
                  </span>
                  <span className="rounded px-1.5 py-0.5" style={{ backgroundColor: 'var(--bg-surface)' }}>
                    {card.scope}
                  </span>
                  <span>~{card.est_context_tokens}t</span>
                  {card.commit_sha && <span>@ {card.commit_sha.slice(0, 7)}</span>}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </main>
  );
}
