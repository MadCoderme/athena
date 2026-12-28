import { useMemo, useState } from 'react';
import {
  Activity,
  FolderOpen,
  GitBranch,
  MessageSquare,
  Plus,
  Puzzle,
  Search,
  Settings,
} from 'lucide-react';
import { pickWorkspaceFolder } from '../../lib/ipc';
import { formatRelativeTime } from '../../lib/format';
import type { RunStatus, ViewId } from '../../lib/types';
import { useAppStore } from '../../store/appStore';

const NAV_ITEMS: Array<{ id: ViewId; label: string; icon: typeof MessageSquare }> = [
  { id: 'workspace', label: 'Workspace', icon: MessageSquare },
  { id: 'monitor', label: 'Monitor', icon: Activity },
  { id: 'extensions', label: 'Extensions', icon: Puzzle },
  { id: 'settings', label: 'Settings', icon: Settings },
];

function statusDotColor(status: RunStatus | null): string {
  switch (status) {
    case 'succeeded':
      return 'var(--ok)';
    case 'failed':
    case 'budget_exceeded':
    case 'max_cycles_exceeded':
      return 'var(--err)';
    case 'limit_reached':
      return 'var(--warn)';
    default:
      return 'var(--fg-muted)';
  }
}

export function SidebarRail() {
  const { state, dispatch, client } = useAppStore();
  const [search, setSearch] = useState('');

  const filteredSessions = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return state.sessions;
    return state.sessions.filter(
      (s) => s.task.toLowerCase().includes(q) || s.id.toLowerCase().includes(q),
    );
  }, [search, state.sessions]);

  if (state.sidebarCollapsed) return null;

  const handlePickWorkspace = async () => {
    try {
      const picked = await pickWorkspaceFolder();
      if (!picked) return;
      const ws = await client.setWorkspace(picked);
      dispatch({ type: 'set_workspace', workspace: ws });
      const sessions = await client.listSessions(50);
      dispatch({ type: 'set_sessions', sessions });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleNewSession = async () => {
    try {
      const ws = await client.newSession();
      dispatch({ type: 'set_workspace', workspace: ws });
      dispatch({ type: 'set_view', view: 'workspace' });
      const sessions = await client.listSessions(50);
      dispatch({ type: 'set_sessions', sessions });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleResume = async (sessionId: string) => {
    try {
      const detail = await client.resumeSession(sessionId);
      dispatch({ type: 'hydrate_session', detail });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  return (
    <aside
      aria-label="Sidebar"
      className="flex h-full w-[248px] shrink-0 flex-col border-r"
      style={{
        backgroundColor: 'var(--bg-surface)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      {/* Workspace switcher */}
      <div className="p-3">
        <button
          type="button"
          onClick={handlePickWorkspace}
          className="athena-transition flex w-full items-center gap-2.5 rounded-lg border px-2.5 py-2 text-left hover:opacity-95"
          style={{
            backgroundColor: 'var(--bg-elevated)',
            borderColor: 'var(--border-subtle)',
          }}
        >
          <FolderOpen size={14} strokeWidth={1.6} style={{ color: 'var(--accent)' }} />
          <div className="min-w-0 flex-1">
            <div className="truncate text-xs font-semibold" style={{ color: 'var(--fg-primary)' }}>
              {state.workspace?.name ?? 'Select workspace'}
            </div>
            {state.workspace?.git_branch && (
              <div
                className="mt-0.5 flex items-center gap-1 truncate font-mono text-[10px]"
                style={{ color: 'var(--fg-muted)' }}
              >
                <GitBranch size={10} strokeWidth={1.5} />
                {state.workspace.git_branch}
              </div>
            )}
          </div>
        </button>
      </div>

      {/* 4 primary navigation items */}
      <nav className="space-y-0.5 px-2 pb-3">
        {NAV_ITEMS.map(({ id, label, icon: Icon }) => {
          const active = state.activeView === id;
          return (
            <button
              key={id}
              type="button"
              onClick={() => dispatch({ type: 'set_view', view: id })}
              className="athena-transition flex w-full items-center gap-2.5 rounded-md px-2.5 py-1.5 text-xs font-medium"
              style={{
                backgroundColor: active ? 'var(--accent-soft)' : 'transparent',
                color: active ? 'var(--accent)' : 'var(--fg-secondary)',
              }}
            >
              <Icon size={14} strokeWidth={1.6} />
              <span>{label}</span>
            </button>
          );
        })}
      </nav>

      {/* Session history list (Workspace view) */}
      {state.activeView === 'workspace' && (
        <div
          className="flex min-h-0 flex-1 flex-col border-t pt-3"
          style={{ borderColor: 'var(--border-subtle)' }}
        >
          <div className="mb-2 flex items-center justify-between px-3">
            <span
              className="text-[10px] font-semibold tracking-wider uppercase"
              style={{ color: 'var(--fg-muted)' }}
            >
              Sessions
            </span>
            <button
              type="button"
              onClick={handleNewSession}
              aria-label="New session"
              className="athena-transition flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium hover:opacity-90"
              style={{
                backgroundColor: 'var(--bg-elevated)',
                color: 'var(--fg-secondary)',
              }}
            >
              <Plus size={12} strokeWidth={1.7} />
              New
            </button>
          </div>

          <div className="px-2.5 pb-2">
            <div
              className="flex items-center gap-1.5 rounded-md border px-2 py-1"
              style={{
                backgroundColor: 'var(--bg-elevated)',
                borderColor: 'var(--border-subtle)',
              }}
            >
              <Search size={12} strokeWidth={1.6} style={{ color: 'var(--fg-muted)' }} />
              <input
                type="text"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder="Filter sessions…"
                aria-label="Filter sessions"
                className="w-full bg-transparent text-xs outline-none placeholder:opacity-60"
                style={{ color: 'var(--fg-primary)' }}
              />
            </div>
          </div>

          <div className="flex-1 space-y-0.5 overflow-y-auto px-2 pb-3">
            {filteredSessions.length === 0 ? (
              <div className="px-2 py-3 text-center text-[11px]" style={{ color: 'var(--fg-muted)' }}>
                {state.sessions.length === 0 ? 'No saved sessions yet' : 'No matching sessions'}
              </div>
            ) : (
              filteredSessions.map((s) => {
                const isActive = s.id === state.activeSessionId;
                return (
                  <button
                    key={s.id}
                    type="button"
                    onClick={() => handleResume(s.id)}
                    className="athena-transition flex w-full items-start gap-2 rounded-md px-2 py-1.5 text-left"
                    style={{
                      backgroundColor: isActive ? 'var(--bg-hover)' : 'transparent',
                    }}
                  >
                    <span
                      className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full"
                      style={{ backgroundColor: statusDotColor(s.status) }}
                    />
                    <div className="min-w-0 flex-1">
                      <div
                        className="truncate text-xs font-medium"
                        style={{ color: isActive ? 'var(--fg-primary)' : 'var(--fg-secondary)' }}
                      >
                        {s.task.trim() || s.id}
                      </div>
                      <div
                        className="tabular-nums mt-0.5 flex items-center gap-1.5 text-[10px]"
                        style={{ color: 'var(--fg-muted)' }}
                      >
                        <span>{formatRelativeTime(s.updated_at)}</span>
                        <span>·</span>
                        <span>${s.usage.total.cost_usd.toFixed(3)}</span>
                      </div>
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </div>
      )}
    </aside>
  );
}
