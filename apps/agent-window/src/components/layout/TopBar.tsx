import {
  Activity,
  Diamond,
  ExternalLink,
  Moon,
  PanelLeft,
  PanelRight,
  Sun,
} from 'lucide-react';
import { calcCacheHitPct, formatTokens, shortModelName } from '../../lib/format';
import { useAppStore } from '../../store/appStore';

export function TopBar() {
  const { state, dispatch, client } = useAppStore();
  const isLight = state.theme === 'odyssey-light';

  const totalTok =
    state.sessionUsage.total.input +
    state.sessionUsage.total.cache_read +
    state.sessionUsage.total.cache_write +
    state.sessionUsage.total.output;
  const cachePct = calcCacheHitPct(state.sessionUsage.total);
  const cost = state.sessionUsage.total.cost_usd;
  const saved = Math.max(0, state.sessionUsage.baseline_cost_usd - cost);
  const coderShort = shortModelName(state.workspace?.coder_label ?? 'athena');

  const handleOpenInEditor = async () => {
    try {
      const ed = await client.openInEditor('.');
      dispatch({ type: 'set_toast', toast: { text: `Opened workspace in ${ed}`, level: 'info' } });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
    }
  };

  return (
    <header
      className="flex h-11 shrink-0 items-center justify-between gap-3 border-b px-3"
      style={{
        backgroundColor: 'var(--bg-elevated)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      <div className="flex min-w-0 items-center gap-2">
        <button
          type="button"
          onClick={() => dispatch({ type: 'toggle_sidebar' })}
          aria-label="Toggle sidebar"
          title="Toggle sidebar (Ctrl/Cmd+B)"
          className="athena-transition flex h-7 w-7 shrink-0 items-center justify-center rounded-md hover:opacity-80"
          style={{ color: 'var(--fg-secondary)' }}
        >
          <PanelLeft size={15} strokeWidth={1.6} />
        </button>

        <div className="flex min-w-0 items-center gap-2 text-sm">
          <Diamond size={13} strokeWidth={2} style={{ color: 'var(--accent)' }} />
          <span className="font-semibold tracking-tight">athena</span>
          {state.workspace && (
            <span
              className="truncate rounded px-2 py-0.5 font-mono text-[11px]"
              style={{
                backgroundColor: 'var(--bg-surface)',
                color: 'var(--fg-secondary)',
              }}
            >
              {state.workspace.name}
              {state.workspace.git_branch ? ` · ${state.workspace.git_branch}` : ''}
            </span>
          )}
        </div>
      </div>

      <div className="flex shrink-0 items-center gap-1.5">
        {/* Live telemetry pill */}
        <button
          type="button"
          onClick={() => dispatch({ type: 'set_view', view: 'monitor' })}
          title="Open Monitor view"
          className="tabular-nums athena-transition hidden items-center gap-1.5 rounded-full border px-2.5 py-1 font-mono text-[11px] hover:opacity-90 md:flex"
          style={{
            backgroundColor: 'var(--bg-surface)',
            borderColor: 'var(--border-subtle)',
            color: 'var(--fg-secondary)',
          }}
        >
          <Activity size={11} strokeWidth={1.7} style={{ color: 'var(--accent)' }} />
          <span>{coderShort}</span>
          {totalTok > 0 && (
            <>
              <span style={{ color: 'var(--fg-muted)' }}>·</span>
              <span>{formatTokens(totalTok)}</span>
              <span style={{ color: 'var(--fg-muted)' }}>·</span>
              <span>{cachePct.toFixed(0)}% cached</span>
              {saved > 0.001 && (
                <>
                  <span style={{ color: 'var(--fg-muted)' }}>·</span>
                  <span style={{ color: 'var(--ok)' }}>~${saved.toFixed(2)} saved</span>
                </>
              )}
            </>
          )}
        </button>

        {/* Plan mode toggle */}
        <button
          type="button"
          onClick={() => dispatch({ type: 'toggle_plan' })}
          aria-pressed={state.planMode}
          className="athena-transition rounded-full border px-2.5 py-1 text-[11px] font-medium"
          style={{
            backgroundColor: state.planMode ? 'var(--warn-bg)' : 'var(--bg-surface)',
            borderColor: state.planMode ? 'var(--warn)' : 'var(--border-subtle)',
            color: state.planMode ? 'var(--warn)' : 'var(--fg-secondary)',
          }}
        >
          Plan
        </button>

        {/* Open in Editor */}
        <button
          type="button"
          onClick={handleOpenInEditor}
          aria-label="Open in Editor"
          title="Open workspace in editor"
          className="athena-transition hidden h-7 items-center gap-1 rounded-md border px-2 text-[11px] font-medium hover:opacity-90 sm:flex"
          style={{
            backgroundColor: 'var(--bg-surface)',
            borderColor: 'var(--border-subtle)',
            color: 'var(--fg-secondary)',
          }}
        >
          <ExternalLink size={12} strokeWidth={1.6} />
          <span>Editor</span>
        </button>

        {/* Inspector drawer toggle */}
        <button
          type="button"
          onClick={() => dispatch({ type: 'toggle_inspector' })}
          aria-label="Toggle inspector"
          title="Toggle inspector (Ctrl/Cmd+I)"
          className="athena-transition flex h-7 w-7 items-center justify-center rounded-md border hover:opacity-90"
          style={{
            backgroundColor: state.inspectorOpen ? 'var(--accent-soft)' : 'var(--bg-surface)',
            borderColor: state.inspectorOpen ? 'var(--accent)' : 'var(--border-subtle)',
            color: state.inspectorOpen ? 'var(--accent)' : 'var(--fg-secondary)',
          }}
        >
          <PanelRight size={14} strokeWidth={1.6} />
        </button>

        {/* Theme toggle */}
        <button
          type="button"
          onClick={() =>
            dispatch({ type: 'set_theme', theme: isLight ? 'odyssey-dark' : 'odyssey-light' })
          }
          aria-label="Toggle theme"
          title="Switch theme"
          className="athena-transition flex h-7 w-7 items-center justify-center rounded-md border hover:opacity-90"
          style={{
            backgroundColor: 'var(--bg-surface)',
            borderColor: 'var(--border-subtle)',
            color: 'var(--fg-secondary)',
          }}
        >
          {isLight ? <Moon size={13} strokeWidth={1.6} /> : <Sun size={13} strokeWidth={1.6} />}
        </button>
      </div>
    </header>
  );
}
