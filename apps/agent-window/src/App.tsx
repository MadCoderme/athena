import { useEffect, useState } from 'react';
import { Composer } from './components/chat/Composer';
import { HitlDock } from './components/chat/HitlDock';
import { Transcript } from './components/chat/Transcript';
import { WelcomeView } from './components/chat/WelcomeView';
import { InspectorDrawer } from './components/layout/InspectorDrawer';
import { SidebarRail } from './components/layout/SidebarRail';
import { TopBar } from './components/layout/TopBar';
import { ExtensionsView } from './components/views/ExtensionsView';
import { MonitorView } from './components/views/MonitorView';
import { SettingsView } from './components/views/SettingsView';
import { useAppStore } from './store/appStore';

export function App() {
  const { state, dispatch } = useAppStore();
  const [starterPrompt, setStarterPrompt] = useState<string | null>(null);

  // Global keyboard shortcuts: Cmd/Ctrl+B (sidebar), Cmd/Ctrl+I (inspector), Cmd/Ctrl+O (expand details).
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey) return;
      const k = e.key.toLowerCase();
      if (k === 'b') {
        e.preventDefault();
        dispatch({ type: 'toggle_sidebar' });
      } else if (k === 'i') {
        e.preventDefault();
        dispatch({ type: 'toggle_inspector' });
      } else if (k === 'o') {
        e.preventDefault();
        dispatch({ type: 'toggle_expanded_details' });
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [dispatch]);

  return (
    <div
      className="flex h-full w-full overflow-hidden athena-transition"
      style={{ backgroundColor: 'var(--bg-canvas)', color: 'var(--fg-primary)' }}
    >
      <SidebarRail />

      {/* Main Column */}
      <div className="flex min-w-0 flex-1 flex-col">
        <TopBar />

        {state.activeView === 'workspace' && (
          <main className="flex min-h-0 flex-1 flex-col">
            {state.transcript.length === 0 ? (
              <WelcomeView onStarterPrompt={setStarterPrompt} />
            ) : (
              <Transcript />
            )}

            <HitlDock />
            <Composer
              externalPrompt={starterPrompt}
              onExternalPromptConsumed={() => setStarterPrompt(null)}
            />
          </main>
        )}

        {state.activeView === 'monitor' && <MonitorView />}
        {state.activeView === 'extensions' && <ExtensionsView />}
        {state.activeView === 'settings' && <SettingsView />}
      </div>

      <InspectorDrawer />

      {/* Subtle Toast Notification */}
      {state.toast && (
        <div
          role="status"
          className="fixed right-5 bottom-5 z-40 rounded-lg border px-3 py-2 text-xs shadow-md"
          style={{
            backgroundColor:
              state.toast.level === 'error'
                ? 'var(--err-bg)'
                : state.toast.level === 'warn'
                  ? 'var(--warn-bg)'
                  : 'var(--bg-elevated)',
            borderColor:
              state.toast.level === 'error'
                ? 'var(--err)'
                : state.toast.level === 'warn'
                  ? 'var(--warn)'
                  : 'var(--border-subtle)',
            color:
              state.toast.level === 'error'
                ? 'var(--err)'
                : state.toast.level === 'warn'
                  ? 'var(--warn)'
                  : 'var(--fg-primary)',
          }}
        >
          {state.toast.text}
        </div>
      )}
    </div>
  );
}
