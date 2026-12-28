import { useCallback, useEffect, useState } from 'react';
import {
  ChevronDown,
  ChevronRight,
  Cpu,
  ExternalLink,
  FileCode2,
  FileText,
  Minimize2,
  RefreshCw,
  RotateCcw,
  X,
} from 'lucide-react';
import { calcCacheHitPct, formatTokens } from '../../lib/format';
import type { BlobSummary, LspServerStatusDto, SandboxSummary, TelemetrySnapshot } from '../../lib/types';
import { useAppStore } from '../../store/appStore';

export function InspectorDrawer() {
  const { state, dispatch, client } = useAppStore();
  const [ctxOpen, setCtxOpen] = useState(true);
  const [filesOpen, setFilesOpen] = useState(true);
  const [runtimeOpen, setRuntimeOpen] = useState(true);

  const [telemetry, setTelemetry] = useState<TelemetrySnapshot | null>(null);
  const [blobs, setBlobs] = useState<BlobSummary[]>([]);
  const [lsp, setLsp] = useState<LspServerStatusDto[]>([]);
  const [sandboxes, setSandboxes] = useState<SandboxSummary[]>([]);
  const [blobModal, setBlobModal] = useState<{ id: string; content: string } | null>(null);

  const refresh = useCallback(async () => {
    try {
      const [tel, bl, servers, sbx] = await Promise.all([
        client.getTelemetry(),
        client.listSessionBlobs(),
        client.lspStatus(),
        client.listSandboxes(),
      ]);
      setTelemetry(tel);
      setBlobs(bl);
      setLsp(servers);
      setSandboxes(sbx);
    } catch {
      // Non-fatal in browser preview / uninitialized session.
    }
  }, [client]);

  useEffect(() => {
    if (!state.inspectorOpen) return;
    void refresh();
  }, [refresh, state.inspectorOpen, state.activeSessionId, state.sessionDiffs.length]);

  if (!state.inspectorOpen) return null;

  const activeTok = telemetry?.active_tokens_est ?? 0;
  const ceiling = telemetry?.compaction_max_tokens && telemetry.compaction_max_tokens > 0
    ? telemetry.compaction_max_tokens
    : 18_000;
  const fillPct = Math.min(100, Math.round((activeTok / ceiling) * 100));
  const cachePct = calcCacheHitPct(state.sessionUsage.total);

  const handleCompact = async () => {
    try {
      const res = await client.compactSession();
      dispatch({
        type: 'push_notice',
        text: `compacted ${formatTokens(res.before_tokens)} → ${formatTokens(res.after_tokens)}`,
        level: 'info',
      });
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
    }
  };

  const handleRollback = async () => {
    try {
      const snap = await client.rollbackSession();
      dispatch({
        type: 'set_toast',
        toast: { text: `Rolled back to ${snap}`, level: 'info' },
      });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
    }
  };

  const handleOpenBlob = async (id: string) => {
    try {
      const content = await client.readSessionBlob(id);
      setBlobModal({ id, content });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleRestartLsp = async () => {
    try {
      await client.lspRestart();
      dispatch({ type: 'set_toast', toast: { text: 'Restarted LSP servers', level: 'info' } });
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  return (
    <aside
      aria-label="Inspector drawer"
      className="flex h-full w-[296px] shrink-0 flex-col overflow-y-auto border-l"
      style={{
        backgroundColor: 'var(--bg-surface)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      {/* Header */}
      <div
        className="flex h-11 shrink-0 items-center justify-between border-b px-3.5"
        style={{ borderColor: 'var(--border-subtle)' }}
      >
        <span className="text-xs font-semibold">Inspector</span>
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            aria-label="Refresh inspector"
            onClick={() => void refresh()}
            className="rounded p-1 hover:opacity-80"
            style={{ color: 'var(--fg-muted)' }}
          >
            <RefreshCw size={12} strokeWidth={1.6} />
          </button>
          <button
            type="button"
            aria-label="Close inspector"
            onClick={() => dispatch({ type: 'toggle_inspector' })}
            className="rounded p-1 hover:opacity-80"
            style={{ color: 'var(--fg-muted)' }}
          >
            <X size={14} strokeWidth={1.6} />
          </button>
        </div>
      </div>

      {/* Section 1: Context Window Meter */}
      <Section title="Context Window" open={ctxOpen} onToggle={() => setCtxOpen((v) => !v)}>
        <div className="space-y-2.5">
          <div className="tabular-nums flex items-center justify-between font-mono text-[11px]">
            <span style={{ color: 'var(--fg-secondary)' }}>
              {formatTokens(activeTok)} / {formatTokens(ceiling)}
            </span>
            <span
              className="rounded px-1.5 py-0.5 text-[10px] font-medium"
              style={{
                backgroundColor: 'var(--accent-soft)',
                color: 'var(--accent)',
              }}
            >
              {cachePct.toFixed(0)}% cached
            </span>
          </div>

          <div
            className="h-1.5 w-full overflow-hidden rounded-full"
            style={{ backgroundColor: 'var(--bg-hover)' }}
          >
            <div
              className="h-full rounded-full athena-transition"
              style={{
                width: `${fillPct}%`,
                backgroundColor:
                  fillPct >= 85 ? 'var(--err)' : fillPct >= 65 ? 'var(--warn)' : 'var(--accent)',
              }}
            />
          </div>

          <button
            type="button"
            onClick={() => void handleCompact()}
            className="athena-transition flex w-full items-center justify-center gap-1.5 rounded-md border px-2.5 py-1 text-xs font-medium hover:opacity-90"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-secondary)',
            }}
          >
            <Minimize2 size={11} strokeWidth={1.7} />
            Compact Context
          </button>

          {state.activeRefs.length > 0 && (
            <div>
              <div className="mb-1 text-[10.5px] font-medium" style={{ color: 'var(--fg-muted)' }}>
                Active @ refs
              </div>
              <div className="flex flex-wrap gap-1">
                {state.activeRefs.map((ref) => (
                  <span
                    key={ref.label}
                    className="tabular-nums rounded px-1.5 py-0.5 font-mono text-[10px]"
                    style={{
                      backgroundColor: 'var(--bg-elevated)',
                      color: 'var(--fg-secondary)',
                    }}
                  >
                    {ref.label} · {formatTokens(ref.est_tokens)}t
                  </span>
                ))}
              </div>
            </div>
          )}

          {blobs.length > 0 && (
            <div>
              <div className="mb-1 text-[10.5px] font-medium" style={{ color: 'var(--fg-muted)' }}>
                Blob handles ({blobs.length})
              </div>
              <div className="space-y-1">
                {blobs.map((b) => (
                  <button
                    key={b.id}
                    type="button"
                    onClick={() => void handleOpenBlob(b.id)}
                    className="flex w-full items-center gap-1.5 rounded border px-2 py-1 text-left font-mono text-[10.5px] hover:opacity-90"
                    style={{
                      backgroundColor: 'var(--bg-elevated)',
                      borderColor: 'var(--border-subtle)',
                      color: 'var(--fg-secondary)',
                    }}
                  >
                    <FileText size={10} style={{ color: 'var(--accent)' }} />
                    <span className="truncate">blob:{b.id}</span>
                    <span className="tabular-nums ml-auto shrink-0 opacity-65">
                      {formatTokens(b.size_bytes)}B
                    </span>
                  </button>
                ))}
              </div>
            </div>
          )}
        </div>
      </Section>

      {/* Section 2: Modified Files */}
      <Section
        title={`Modified Files (${state.sessionDiffs.length})`}
        open={filesOpen}
        onToggle={() => setFilesOpen((v) => !v)}
      >
        <div className="space-y-2">
          {state.sessionDiffs.length === 0 ? (
            <div className="text-[11px]" style={{ color: 'var(--fg-muted)' }}>
              No files modified in this session.
            </div>
          ) : (
            <div className="space-y-1">
              {state.sessionDiffs.map((d) => (
                <button
                  key={d.path}
                  type="button"
                  onClick={() => void client.openInEditor(d.path)}
                  className="flex w-full items-center gap-1.5 rounded px-1.5 py-1 text-left font-mono text-[11px] hover:opacity-85"
                  style={{ backgroundColor: 'var(--bg-elevated)' }}
                >
                  <FileCode2 size={11} style={{ color: 'var(--accent)' }} />
                  <span className="min-w-0 flex-1 truncate">{d.path}</span>
                  <span className="tabular-nums shrink-0 text-[10px]">
                    <span style={{ color: 'var(--ok)' }}>+{d.added}</span>{' '}
                    <span style={{ color: 'var(--err)' }}>-{d.removed}</span>
                  </span>
                  <ExternalLink size={10} style={{ color: 'var(--fg-muted)' }} />
                </button>
              ))}
            </div>
          )}
          <button
            type="button"
            onClick={() => void handleRollback()}
            className="athena-transition flex w-full items-center justify-center gap-1.5 rounded-md border px-2.5 py-1 text-xs font-medium hover:opacity-90"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-secondary)',
            }}
          >
            <RotateCcw size={11} strokeWidth={1.7} />
            Undo / Rollback
          </button>
        </div>
      </Section>

      {/* Section 3: Active Runtime */}
      <Section title="Active Runtime" open={runtimeOpen} onToggle={() => setRuntimeOpen((v) => !v)}>
        <div className="space-y-2.5 text-[11px]">
          <div>
            <div className="mb-1 text-[10.5px] font-medium" style={{ color: 'var(--fg-muted)' }}>
              Lazy tool groups
            </div>
            <div className="flex flex-wrap gap-1">
              {((telemetry?.enabled_tool_groups.length ?? 0) > 0
                ? telemetry!.enabled_tool_groups
                : ['core']
              ).map((g) => (
                <span
                  key={g}
                  className="rounded px-1.5 py-0.5 font-mono text-[10px]"
                  style={{
                    backgroundColor: 'var(--accent-soft)',
                    color: 'var(--accent)',
                  }}
                >
                  {g}
                </span>
              ))}
            </div>
          </div>

          <div>
            <div className="mb-1 flex items-center justify-between">
              <span className="text-[10.5px] font-medium" style={{ color: 'var(--fg-muted)' }}>
                LSP servers ({lsp.length})
              </span>
              <button
                type="button"
                onClick={() => void handleRestartLsp()}
                className="text-[10px] hover:underline"
                style={{ color: 'var(--accent)' }}
              >
                Restart
              </button>
            </div>
            {lsp.length === 0 ? (
              <div style={{ color: 'var(--fg-muted)' }}>On-demand (none active)</div>
            ) : (
              <div className="space-y-1">
                {lsp.map((s) => (
                  <div key={s.language} className="flex items-center justify-between font-mono text-[10.5px]">
                    <span className="flex items-center gap-1.5">
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{
                          backgroundColor:
                            s.status === 'running' ? 'var(--ok)' : 'var(--fg-muted)',
                        }}
                      />
                      {s.language}
                    </span>
                    <span style={{ color: 'var(--fg-muted)' }}>{s.open_files} files</span>
                  </div>
                ))}
              </div>
            )}
          </div>

          <button
            type="button"
            onClick={() => dispatch({ type: 'set_view', view: 'monitor' })}
            className="flex w-full items-center justify-between rounded-md border px-2.5 py-1.5 font-mono text-[10.5px] hover:opacity-90"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-secondary)',
            }}
          >
            <span className="flex items-center gap-1.5">
              <Cpu size={11} style={{ color: 'var(--accent)' }} />
              Sandboxes
            </span>
            <span className="tabular-nums">{sandboxes.length} active</span>
          </button>
        </div>
      </Section>

      {/* Blob reader modal */}
      {blobModal && (
        <div
          role="dialog"
          aria-label={`Blob ${blobModal.id}`}
          onClick={() => setBlobModal(null)}
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-6"
        >
          <div
            onClick={(e) => e.stopPropagation()}
            className="flex max-h-[80vh] w-full max-w-[700px] flex-col overflow-hidden rounded-[10px] border shadow-lg"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
            }}
          >
            <div
              className="flex items-center justify-between border-b px-4 py-2.5"
              style={{ borderColor: 'var(--border-subtle)' }}
            >
              <span className="font-mono text-xs font-semibold">blob:{blobModal.id}</span>
              <button
                type="button"
                aria-label="Close blob viewer"
                onClick={() => setBlobModal(null)}
                style={{ color: 'var(--fg-muted)' }}
              >
                <X size={15} />
              </button>
            </div>
            <pre className="flex-1 overflow-auto p-4 font-mono text-[11.5px] leading-relaxed">
              {blobModal.content}
            </pre>
          </div>
        </div>
      )}
    </aside>
  );
}

function Section({
  title,
  open,
  onToggle,
  children,
}: {
  title: string;
  open: boolean;
  onToggle: () => void;
  children: React.ReactNode;
}) {
  return (
    <div className="border-b" style={{ borderColor: 'var(--border-subtle)' }}>
      <button
        type="button"
        onClick={onToggle}
        className="flex w-full items-center gap-1.5 px-3.5 py-2.5 text-left text-[11px] font-semibold tracking-wide uppercase"
        style={{ color: 'var(--fg-secondary)' }}
      >
        {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
        <span>{title}</span>
      </button>
      {open && <div className="px-3.5 pb-3.5">{children}</div>}
    </div>
  );
}
