import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  ArrowUpRight,
  Brain,
  Check,
  GitBranch,
  Plus,
  RefreshCw,
  Server,
  Trash2,
  X,
} from 'lucide-react';
import { calcCacheHitPct, formatTokens } from '../../lib/format';
import type {
  LessonEntryDto,
  LspServerStatusDto,
  SandboxSummary,
  TelemetrySnapshot,
} from '../../lib/types';
import { useAppStore } from '../../store/appStore';
import { DiffBlock } from '../chat/DiffBlock';

export function MonitorView() {
  const { state, dispatch, client } = useAppStore();
  const [telemetry, setTelemetry] = useState<TelemetrySnapshot | null>(null);
  const [sandboxes, setSandboxes] = useState<SandboxSummary[]>([]);
  const [inspectedDiff, setInspectedDiff] = useState<{ id: string; diff: string } | null>(null);
  const [lsp, setLsp] = useState<LspServerStatusDto[]>([]);
  const [lessons, setLessons] = useState<LessonEntryDto[]>([]);
  const [lessonFilter, setLessonFilter] = useState('');
  const [addingLesson, setAddingLesson] = useState(false);
  const [newRule, setNewRule] = useState('');
  const [newTriggers, setNewTriggers] = useState('');
  const [newEvidence, setNewEvidence] = useState('');

  const refresh = useCallback(async () => {
    try {
      const [tel, sbx, servers, mem] = await Promise.all([
        client.getTelemetry(),
        client.listSandboxes(),
        client.lspStatus(),
        client.listMemoryLessons(),
      ]);
      setTelemetry(tel);
      setSandboxes(sbx);
      setLsp(servers);
      setLessons(mem);
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  }, [client, dispatch]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const usage = telemetry?.session_usage ?? state.sessionUsage;
  const totalTok =
    usage.total.input + usage.total.cache_read + usage.total.cache_write + usage.total.output;
  const cachePct = calcCacheHitPct(usage.total);
  const avgTtftMs = useMemo(() => {
    if (state.lastTimings.length === 0) return 0;
    return Math.round(
      state.lastTimings.reduce((acc, t) => acc + t.ttft_ms, 0) / state.lastTimings.length,
    );
  }, [state.lastTimings]);
  const savedPct =
    usage.baseline_cost_usd > 0
      ? Math.max(0, Math.min(100, ((usage.baseline_cost_usd - usage.total.cost_usd) / usage.baseline_cost_usd) * 100))
      : 0;

  const filteredLessons = useMemo(() => {
    const q = lessonFilter.trim().toLowerCase();
    if (!q) return lessons;
    return lessons.filter(
      (l) =>
        l.rule.toLowerCase().includes(q) ||
        l.triggers.some((t) => t.toLowerCase().includes(q)),
    );
  }, [lessonFilter, lessons]);

  const handleInspectSandbox = async (id: string) => {
    try {
      const diff = await client.sandboxDiff(id);
      setInspectedDiff({ id, diff });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handlePromoteSandbox = async (id: string) => {
    try {
      const msg = await client.promoteSandbox(id);
      dispatch({ type: 'set_toast', toast: { text: msg, level: 'info' } });
      setInspectedDiff(null);
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleDiscardSandbox = async (id: string) => {
    try {
      await client.discardSandbox(id);
      dispatch({ type: 'set_toast', toast: { text: `Discarded sandbox ${id}`, level: 'info' } });
      setInspectedDiff(null);
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleRestartLsp = async () => {
    try {
      await client.lspRestart();
      dispatch({ type: 'set_toast', toast: { text: 'LSP servers restarted', level: 'info' } });
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleAddLesson = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newRule.trim()) return;
    try {
      const triggers = newTriggers
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
      await client.addMemoryLesson(newRule.trim(), triggers, newEvidence.trim());
      setNewRule('');
      setNewTriggers('');
      setNewEvidence('');
      setAddingLesson(false);
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handlePromoteLesson = async (id: string) => {
    try {
      await client.promoteMemoryLesson(id);
      dispatch({ type: 'set_toast', toast: { text: 'Promoted lesson to global', level: 'info' } });
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleDeleteLesson = async (id: string) => {
    try {
      await client.deleteMemoryLesson(id);
      await refresh();
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  return (
    <main className="flex-1 overflow-y-auto px-6 py-6">
      <div className="mx-auto w-full max-w-[960px] space-y-6">
        <div className="flex items-center justify-between">
          <div>
            <h1 className="text-lg font-semibold tracking-tight">Monitor</h1>
            <p className="text-xs" style={{ color: 'var(--fg-muted)' }}>
              Telemetry, live workflow trace, sandboxes, LSP servers &amp; auditable memory
            </p>
          </div>
          <button
            type="button"
            onClick={() => void refresh()}
            className="athena-transition flex items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium hover:opacity-90"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-secondary)',
            }}
          >
            <RefreshCw size={12} strokeWidth={1.6} />
            Refresh
          </button>
        </div>

        {/* Summary KPI Strip */}
        <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
          <StatCard label="Total Tokens" value={formatTokens(totalTok)} />
          <StatCard label="Cache Hit" value={`${cachePct.toFixed(0)}%`} accent />
          <StatCard
            label="Cost / Saved"
            value={
              usage.total.cost_usd <= 0
                ? 'free'
                : `$${usage.total.cost_usd.toFixed(3)}`
            }
            sub={savedPct > 0 ? `~${savedPct.toFixed(0)}% saved vs baseline` : undefined}
          />
          <StatCard label="Avg TTFT" value={avgTtftMs > 0 ? `${avgTtftMs}ms` : '—'} />
        </div>

        {/* Per-role breakdown + historical routing */}
        <Card title="Model Usage & Routing">
          {usage.by_role.length > 0 ? (
            <table className="w-full border-collapse text-xs">
              <thead>
                <tr className="border-b text-left font-mono text-[10.5px] uppercase" style={{ color: 'var(--fg-muted)', borderColor: 'var(--border-subtle)' }}>
                  <th className="py-1.5 pr-3">Role</th>
                  <th className="py-1.5 pr-3">Input</th>
                  <th className="py-1.5 pr-3">Cached</th>
                  <th className="py-1.5 pr-3">Output</th>
                  <th className="py-1.5 text-right">Cost</th>
                </tr>
              </thead>
              <tbody className="tabular-nums font-mono text-[11.5px]">
                {usage.by_role.map(([role, u]) => (
                  <tr key={role} className="border-b last:border-b-0" style={{ borderColor: 'var(--border-subtle)' }}>
                    <td className="py-1.5 pr-3 font-semibold">{role}</td>
                    <td className="py-1.5 pr-3">{formatTokens(u.input)}</td>
                    <td className="py-1.5 pr-3">{formatTokens(u.cache_read)}</td>
                    <td className="py-1.5 pr-3">{formatTokens(u.output)}</td>
                    <td className="py-1.5 text-right">${u.cost_usd.toFixed(4)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : (
            <p className="text-xs" style={{ color: 'var(--fg-muted)' }}>
              No role usage recorded in the current session yet.
            </p>
          )}

          {telemetry && telemetry.routing_stats.length > 0 && (
            <div className="mt-4 border-t pt-3" style={{ borderColor: 'var(--border-subtle)' }}>
              <div className="mb-2 text-[11px] font-semibold" style={{ color: 'var(--fg-secondary)' }}>
                Historical SQLite Routing Stats
              </div>
              <div className="overflow-x-auto">
                <table className="w-full border-collapse text-xs">
                  <thead>
                    <tr className="border-b text-left font-mono text-[10.5px] uppercase" style={{ color: 'var(--fg-muted)', borderColor: 'var(--border-subtle)' }}>
                      <th className="py-1 pr-3">Lang</th>
                      <th className="py-1 pr-3">Model</th>
                      <th className="py-1 pr-3">Runs</th>
                      <th className="py-1 pr-3">Pass %</th>
                      <th className="py-1 text-right">Avg Cost</th>
                    </tr>
                  </thead>
                  <tbody className="tabular-nums font-mono text-[11px]">
                    {telemetry.routing_stats.map((row) => (
                      <tr key={`${row.language}-${row.model}`} className="border-b last:border-b-0" style={{ borderColor: 'var(--border-subtle)' }}>
                        <td className="py-1 pr-3">{row.language}</td>
                        <td className="py-1 pr-3">{row.model}</td>
                        <td className="py-1 pr-3">{row.runs}</td>
                        <td className="py-1 pr-3">{(row.pass_rate * 100).toFixed(0)}%</td>
                        <td className="py-1 text-right">${row.avg_cost_usd.toFixed(4)}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </div>
          )}

          {telemetry && telemetry.recommendations.length > 0 && (
            <ul className="mt-3 space-y-1 text-xs" style={{ color: 'var(--accent)' }}>
              {telemetry.recommendations.map((rec, i) => (
                <li key={i}>• {rec}</li>
              ))}
            </ul>
          )}
        </Card>

        {/* Live Workflow Trace */}
        <Card title={`Workflow Trace (${state.workflowSteps.length})`}>
          {state.workflowSteps.length === 0 ? (
            <p className="text-xs" style={{ color: 'var(--fg-muted)' }}>
              Run a turn in Workspace to inspect live node transitions and verifier checks.
            </p>
          ) : (
            <div className="space-y-1.5 font-mono text-[11.5px]">
              {state.workflowSteps.map((step) => (
                <div
                  key={step.id}
                  className="tabular-nums flex flex-wrap items-center gap-2 rounded-md border px-2.5 py-1.5"
                  style={{
                    backgroundColor: 'var(--bg-surface)',
                    borderColor: 'var(--border-subtle)',
                  }}
                >
                  <span className="font-semibold" style={{ color: 'var(--accent)' }}>
                    {step.node}
                  </span>
                  <span style={{ color: 'var(--fg-muted)' }}>·</span>
                  <span>
                    {step.role}({step.model})
                  </span>
                  {step.tokens !== undefined && (
                    <span className="opacity-75">· {formatTokens(step.tokens)} tok</span>
                  )}
                  {step.duration_ms !== undefined && (
                    <span className="opacity-75">· {(step.duration_ms / 1000).toFixed(1)}s</span>
                  )}
                  {step.verifier_cmd && (
                    <span
                      className="ml-auto rounded px-1.5 py-0.5 text-[10px]"
                      style={{
                        backgroundColor: step.verifier_passed ? 'var(--ok-bg)' : 'var(--err-bg)',
                        color: step.verifier_passed ? 'var(--ok)' : 'var(--err)',
                      }}
                    >
                      {step.verifier_passed ? '✓' : '✗'} {step.verifier_cmd}
                    </span>
                  )}
                </div>
              ))}
            </div>
          )}
        </Card>

        {/* Sandboxes + LSP Grid */}
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          <Card title={`Experiment Sandboxes (${sandboxes.length})`}>
            {sandboxes.length === 0 ? (
              <p className="text-xs" style={{ color: 'var(--fg-muted)' }}>
                No active git worktree sandboxes.
              </p>
            ) : (
              <div className="space-y-2">
                {sandboxes.map((s) => (
                  <div
                    key={s.id}
                    className="rounded-md border p-2.5 text-xs"
                    style={{
                      backgroundColor: 'var(--bg-surface)',
                      borderColor: 'var(--border-subtle)',
                    }}
                  >
                    <div className="mb-1 flex items-center gap-1.5 font-mono font-semibold">
                      <GitBranch size={12} style={{ color: 'var(--accent)' }} />
                      <span>{s.id}</span>
                      {s.branch && (
                        <span className="font-normal opacity-65">({s.branch})</span>
                      )}
                    </div>
                    <div className="mb-2 flex flex-wrap gap-1.5">
                      <SmallBtn label="Inspect Diff" onClick={() => void handleInspectSandbox(s.id)} />
                      <SmallBtn
                        label="Promote"
                        primary
                        onClick={() => void handlePromoteSandbox(s.id)}
                      />
                      <SmallBtn label="Discard" danger onClick={() => void handleDiscardSandbox(s.id)} />
                    </div>
                  </div>
                ))}
              </div>
            )}
            {inspectedDiff && (
              <div className="mt-3">
                <DiffBlock
                  path={`sandbox:${inspectedDiff.id}`}
                  unifiedDiff={inspectedDiff.diff}
                  added={inspectedDiff.diff.split('\n').filter((l) => l.startsWith('+') && !l.startsWith('+++')).length}
                  removed={inspectedDiff.diff.split('\n').filter((l) => l.startsWith('-') && !l.startsWith('---')).length}
                />
              </div>
            )}
          </Card>

          <Card
            title={`LSP Servers (${lsp.length})`}
            action={
              <SmallBtn
                label="Restart All"
                onClick={() => void handleRestartLsp()}
              />
            }
          >
            {lsp.length === 0 ? (
              <p className="text-xs" style={{ color: 'var(--fg-muted)' }}>
                Language servers launch on-demand when files are touched.
              </p>
            ) : (
              <div className="space-y-2">
                {lsp.map((s) => (
                  <div
                    key={s.language}
                    className="flex items-center justify-between rounded-md border px-3 py-2 font-mono text-xs"
                    style={{
                      backgroundColor: 'var(--bg-surface)',
                      borderColor: 'var(--border-subtle)',
                    }}
                  >
                    <div className="flex items-center gap-2">
                      <Server size={12} style={{ color: 'var(--accent)' }} />
                      <span className="font-semibold">{s.language}</span>
                      <span className="text-[10.5px]" style={{ color: 'var(--fg-muted)' }}>
                        {s.command}
                      </span>
                    </div>
                    <div className="tabular-nums flex items-center gap-2 text-[10.5px]">
                      <span>{s.open_files} files</span>
                      <span
                        className="rounded px-1.5 py-0.5"
                        style={{
                          backgroundColor: s.status === 'running' ? 'var(--ok-bg)' : 'var(--bg-elevated)',
                          color: s.status === 'running' ? 'var(--ok)' : 'var(--fg-muted)',
                        }}
                      >
                        {s.status}
                      </span>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </Card>
        </div>

        {/* Auditable Memory Lessons */}
        <Card
          title={`Self-Improvement Memory (${lessons.length})`}
          action={
            <SmallBtn
              label={addingLesson ? 'Cancel' : 'Add Lesson'}
              icon={addingLesson ? <X size={11} /> : <Plus size={11} />}
              onClick={() => setAddingLesson((v) => !v)}
            />
          }
        >
          {addingLesson && (
            <form
              onSubmit={(e) => void handleAddLesson(e)}
              className="mb-3 space-y-2 rounded-md border p-3"
              style={{
                backgroundColor: 'var(--bg-surface)',
                borderColor: 'var(--border-subtle)',
              }}
            >
              <input
                type="text"
                required
                value={newRule}
                onChange={(e) => setNewRule(e.target.value)}
                placeholder="Concise lesson rule…"
                aria-label="Lesson rule"
                className="w-full rounded border px-2.5 py-1.5 text-xs outline-none"
                style={{
                  backgroundColor: 'var(--bg-elevated)',
                  borderColor: 'var(--border-subtle)',
                  color: 'var(--fg-primary)',
                }}
              />
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <input
                  type="text"
                  value={newTriggers}
                  onChange={(e) => setNewTriggers(e.target.value)}
                  placeholder="Triggers (comma-separated)"
                  className="rounded border px-2.5 py-1 text-xs outline-none"
                  style={{
                    backgroundColor: 'var(--bg-elevated)',
                    borderColor: 'var(--border-subtle)',
                    color: 'var(--fg-primary)',
                  }}
                />
                <input
                  type="text"
                  value={newEvidence}
                  onChange={(e) => setNewEvidence(e.target.value)}
                  placeholder="Evidence / reason"
                  className="rounded border px-2.5 py-1 text-xs outline-none"
                  style={{
                    backgroundColor: 'var(--bg-elevated)',
                    borderColor: 'var(--border-subtle)',
                    color: 'var(--fg-primary)',
                  }}
                />
              </div>
              <button
                type="submit"
                className="flex items-center gap-1 rounded-md px-3 py-1 text-xs font-medium"
                style={{ backgroundColor: 'var(--accent)', color: 'var(--accent-fg)' }}
              >
                <Check size={12} />
                Save Lesson
              </button>
            </form>
          )}

          {lessons.length > 0 && (
            <input
              type="text"
              value={lessonFilter}
              onChange={(e) => setLessonFilter(e.target.value)}
              placeholder="Filter lessons…"
              className="mb-3 w-full max-w-xs rounded-md border px-2.5 py-1 text-xs outline-none"
              style={{
                backgroundColor: 'var(--bg-surface)',
                borderColor: 'var(--border-subtle)',
                color: 'var(--fg-primary)',
              }}
            />
          )}

          {filteredLessons.length === 0 ? (
            <div className="flex items-center gap-2 text-xs" style={{ color: 'var(--fg-muted)' }}>
              <Brain size={13} />
              <span>No lessons stored in .athena/memory/lessons.toml yet.</span>
            </div>
          ) : (
            <div className="space-y-2">
              {filteredLessons.map((l) => (
                <div
                  key={l.id}
                  className="flex items-start justify-between gap-3 rounded-md border p-3 text-xs"
                  style={{
                    backgroundColor: 'var(--bg-surface)',
                    borderColor: 'var(--border-subtle)',
                  }}
                >
                  <div className="min-w-0 flex-1">
                    <div className="mb-1 font-medium" style={{ color: 'var(--fg-primary)' }}>
                      {l.rule}
                    </div>
                    <div className="flex flex-wrap items-center gap-1.5 font-mono text-[10.5px]" style={{ color: 'var(--fg-muted)' }}>
                      <span
                        className="rounded px-1.5 py-0.5 uppercase"
                        style={{
                          backgroundColor: l.scope === 'global' ? 'var(--accent-soft)' : 'var(--bg-elevated)',
                          color: l.scope === 'global' ? 'var(--accent)' : 'var(--fg-secondary)',
                        }}
                      >
                        {l.scope}
                      </span>
                      {l.triggers.map((t) => (
                        <span key={t}>#{t}</span>
                      ))}
                      <span>· {l.times_applied} hits</span>
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-1.5">
                    {l.scope === 'project' && (
                      <SmallBtn
                        label="Global"
                        icon={<ArrowUpRight size={10} />}
                        onClick={() => void handlePromoteLesson(l.id)}
                      />
                    )}
                    <button
                      type="button"
                      aria-label={`Delete lesson ${l.id}`}
                      onClick={() => void handleDeleteLesson(l.id)}
                      className="rounded p-1 hover:opacity-80"
                      style={{ color: 'var(--err)' }}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </Card>
      </div>
    </main>
  );
}

function StatCard({ label, value, sub, accent }: { label: string; value: string; sub?: string; accent?: boolean }) {
  return (
    <div
      className="rounded-[10px] border p-3.5"
      style={{
        backgroundColor: 'var(--bg-elevated)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      <div className="text-[11px]" style={{ color: 'var(--fg-muted)' }}>
        {label}
      </div>
      <div
        className="tabular-nums mt-1 font-mono text-lg font-semibold"
        style={{ color: accent ? 'var(--accent)' : 'var(--fg-primary)' }}
      >
        {value}
      </div>
      {sub && (
        <div className="mt-0.5 text-[10.5px]" style={{ color: 'var(--ok)' }}>
          {sub}
        </div>
      )}
    </div>
  );
}

function Card({
  title,
  action,
  children,
}: {
  title: string;
  action?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <section
      className="rounded-[10px] border p-4"
      style={{
        backgroundColor: 'var(--bg-elevated)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      <div className="mb-3 flex items-center justify-between gap-2">
        <h2 className="text-xs font-semibold tracking-wide uppercase" style={{ color: 'var(--fg-secondary)' }}>
          {title}
        </h2>
        {action}
      </div>
      {children}
    </section>
  );
}

function SmallBtn({
  label,
  onClick,
  primary,
  danger,
  icon,
}: {
  label: string;
  onClick: () => void;
  primary?: boolean;
  danger?: boolean;
  icon?: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="athena-transition flex items-center gap-1 rounded border px-2 py-0.5 text-[11px] font-medium hover:opacity-90"
      style={{
        backgroundColor: primary
          ? 'var(--accent)'
          : danger
            ? 'var(--err-bg)'
            : 'var(--bg-elevated)',
        borderColor: primary
          ? 'var(--accent)'
          : danger
            ? 'var(--err)'
            : 'var(--border-subtle)',
        color: primary ? 'var(--accent-fg)' : danger ? 'var(--err)' : 'var(--fg-secondary)',
      }}
    >
      {icon}
      {label}
    </button>
  );
}
