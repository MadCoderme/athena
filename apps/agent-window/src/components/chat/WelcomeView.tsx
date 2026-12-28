import { AlertTriangle, Diamond, History, Settings, Sparkles } from 'lucide-react';
import { useAppStore } from '../../store/appStore';

interface WelcomeViewProps {
  onStarterPrompt: (prompt: string) => void;
}

export function WelcomeView({ onStarterPrompt }: WelcomeViewProps) {
  const { state, dispatch, client } = useAppStore();
  const ws = state.workspace;

  const handleResumeLast = async () => {
    const latest = state.sessions[0];
    if (!latest) return;
    try {
      const detail = await client.resumeSession(latest.id);
      dispatch({ type: 'hydrate_session', detail });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  return (
    <div className="flex flex-1 items-center justify-center overflow-y-auto px-6 py-10">
      <div className="w-full max-w-[600px]">
        <div className="mb-1 flex items-baseline justify-between">
          <div className="flex items-center gap-2.5">
            <Diamond size={18} strokeWidth={1.9} style={{ color: 'var(--accent)' }} />
            <h1 className="text-xl font-semibold tracking-tight">athena</h1>
          </div>
          <span className="tabular-nums font-mono text-xs" style={{ color: 'var(--fg-muted)' }}>
            v0.1.0
          </span>
        </div>
        <p className="mb-6 pl-7 text-sm" style={{ color: 'var(--fg-secondary)' }}>
          odyssey coding harness
        </p>

        <div
          className="mb-6 space-y-2 border-y py-4 text-xs"
          style={{ borderColor: 'var(--border-subtle)' }}
        >
          <MetaRow
            label="workspace"
            value={
              ws
                ? `${ws.name}${ws.git_branch ? ` · ${ws.git_branch}` : ''}`
                : 'Not connected'
            }
          />
          <MetaRow
            label="active model"
            value={ws?.coder_label ?? 'configured via athena.toml'}
          />
          <MetaRow
            label="tools"
            value={ws?.tools_summary ?? 'lazy (10 core)'}
          />
        </div>

        {ws?.missing_api_key && (
          <button
            type="button"
            onClick={() => dispatch({ type: 'set_view', view: 'settings' })}
            className="athena-transition mb-5 flex w-full items-center gap-2 rounded-lg border px-3 py-2 text-left text-xs hover:opacity-90"
            style={{
              backgroundColor: 'var(--warn-bg)',
              borderColor: 'var(--warn)',
              color: 'var(--warn)',
            }}
          >
            <AlertTriangle size={13} strokeWidth={1.7} />
            <span>{ws.missing_api_key} — open Settings to add your key in OS Keychain</span>
          </button>
        )}

        <div className="flex flex-wrap gap-2">
          <StarterPill
            icon={<Sparkles size={13} strokeWidth={1.6} />}
            label="Audit this repo"
            onClick={() =>
              onStarterPrompt('Audit this repository structure, test setup, and any immediate bugs or risks.')
            }
          />
          <StarterPill
            icon={<History size={13} strokeWidth={1.6} />}
            label="Resume last session"
            disabled={state.sessions.length === 0}
            onClick={handleResumeLast}
          />
          <StarterPill
            icon={<Settings size={13} strokeWidth={1.6} />}
            label="Configure models"
            onClick={() => dispatch({ type: 'set_view', view: 'settings' })}
          />
        </div>
      </div>
    </div>
  );
}

function MetaRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex items-baseline gap-4">
      <span className="w-24 shrink-0 font-mono text-[11px]" style={{ color: 'var(--fg-muted)' }}>
        {label}
      </span>
      <span className="truncate font-mono text-xs" style={{ color: 'var(--fg-primary)' }}>
        {value}
      </span>
    </div>
  );
}

function StarterPill({
  icon,
  label,
  onClick,
  disabled,
}: {
  icon: React.ReactNode;
  label: string;
  onClick: () => void;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className="athena-transition flex items-center gap-1.5 rounded-full border px-3 py-1.5 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-45 hover:opacity-90"
      style={{
        backgroundColor: 'var(--bg-elevated)',
        borderColor: 'var(--border-subtle)',
        color: 'var(--fg-secondary)',
      }}
    >
      <span style={{ color: 'var(--accent)' }}>{icon}</span>
      <span>{label}</span>
    </button>
  );
}
