import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { AppStoreProvider, type IpcClient } from '../store/appStore';
import type { AgentEvent, HitlRequestEvent, WorkspaceInfo } from '../lib/types';

const mockWorkspace: WorkspaceInfo = {
  root: '/repo/example',
  name: 'example',
  git_branch: 'main',
  session_id: 'gui-test-1',
  coder_label: 'openrouter/free',
  baseline_model: 'anthropic/claude-sonnet-4-6',
  lazy_loading: true,
  tools_summary: 'lazy (10 core)',
  theme: 'odyssey-light',
  custom_colors: {},
  missing_api_key: null,
  deep_link: null,
};

function makeMockClient(overrides: Partial<IpcClient> = {}): IpcClient {
  return {
    getWorkspaceInfo: vi.fn().mockResolvedValue(mockWorkspace),
    setWorkspace: vi.fn().mockResolvedValue(mockWorkspace),
    startTurn: vi.fn().mockResolvedValue({
      session_id: 'gui-test-1',
      status: 'succeeded',
      summary: 'Done',
      usage: {
        total: { input: 100, output: 50, cache_read: 400, cache_write: 0, cost_usd: 0 },
        baseline_cost_usd: 0.05,
        by_role: [],
      },
      snapshot_id: 'snap-1',
      active_duration_ms: 1200,
      hitl_wait_ms: 0,
    }),
    steerTurn: vi.fn().mockResolvedValue(true),
    cancelTurn: vi.fn().mockResolvedValue(undefined),
    runBtw: vi.fn().mockResolvedValue({
      answer: 'Because HMAC verifies raw transmitted bytes.',
      usage: { input: 50, output: 20, cache_read: 0, cache_write: 0, cost_usd: 0 },
      role: 'coder',
    }),
    respondHitl: vi.fn().mockResolvedValue(undefined),
    listSessions: vi.fn().mockResolvedValue([]),
    resumeSession: vi.fn(),
    newSession: vi.fn().mockResolvedValue({ ...mockWorkspace, session_id: 'gui-test-2' }),
    compactSession: vi.fn(),
    exportSession: vi.fn().mockResolvedValue('/repo/example/transcript.md'),
    rollbackSession: vi.fn().mockResolvedValue('snap-1'),
    workspaceIndex: vi.fn().mockResolvedValue([
      {
        kind: 'file',
        label: 'src/app.ts',
        insert_text: '@src/app.ts',
        detail: '~420t',
        est_tokens: 420,
        context_ref: { type: 'file', path: 'src/app.ts' },
      },
      {
        kind: 'special',
        label: '@diff',
        insert_text: '@diff',
        detail: 'Unstaged git diff',
        est_tokens: 400,
        context_ref: { type: 'git_diff', staged: false },
      },
    ]),
    resolveAttachments: vi.fn().mockResolvedValue([]),
    getTelemetry: vi.fn(),
    listSandboxes: vi.fn().mockResolvedValue([]),
    sandboxDiff: vi.fn().mockResolvedValue(''),
    promoteSandbox: vi.fn().mockResolvedValue('ok'),
    discardSandbox: vi.fn().mockResolvedValue(undefined),
    lspStatus: vi.fn().mockResolvedValue([]),
    lspRestart: vi.fn().mockResolvedValue(undefined),
    listMemoryLessons: vi.fn().mockResolvedValue([]),
    addMemoryLesson: vi.fn(),
    deleteMemoryLesson: vi.fn().mockResolvedValue(true),
    promoteMemoryLesson: vi.fn().mockResolvedValue(true),
    listSessionBlobs: vi.fn().mockResolvedValue([]),
    readSessionBlob: vi.fn().mockResolvedValue(''),
    listExtensionsAndSkills: vi.fn().mockResolvedValue([]),
    stageExtension: vi.fn(),
    installExtension: vi.fn(),
    toggleExtension: vi.fn(),
    removeExtensionOrSkill: vi.fn(),
    openInEditor: vi.fn().mockResolvedValue('code'),
    readConfig: vi.fn(),
    writeConfig: vi.fn(),
    writeConfigJson: vi.fn(),
    keychainStatus: vi.fn().mockResolvedValue([]),
    keychainSet: vi.fn(),
    keychainDelete: vi.fn(),
    validateModel: vi.fn(),
    ...overrides,
  };
}

describe('Milestone 2 Workspace Flow', () => {
  it('streams tokens, renders collapsible tool row & diff block (with split toggle), and handles HITL approval', async () => {
    let emitHitl: ((ev: HitlRequestEvent) => void) | undefined;
    let resolveTurn: (() => void) | undefined;

    const client = makeMockClient({
      startTurn: vi.fn(async (_params, onEvent: (ev: AgentEvent) => void) => {
        onEvent({ type: 'graph_node_entered', node: 'code', role: 'coder', model: 'openrouter/free' });
        onEvent({ type: 'token_delta', role: 'coder', text: 'Updating app.ts now.', is_thinking: false });
        onEvent({
          type: 'tool_batch_started',
          parallel: false,
          calls: [{ call_id: 'c1', name: 'read_file', args_preview: 'src/app.ts', read_only: true }],
        });
        onEvent({
          type: 'tool_completed',
          call_id: 'c1',
          name: 'read_file',
          duration_ms: 4,
          truncated_chars: 0,
          ok: true,
          summary: '1| export const ok = true;',
        });
        onEvent({
          type: 'diff_proposed',
          path: 'src/app.ts',
          unified_diff: '@@ -1 +1 @@\n-const a = 1;\n+const a = 2;\n',
          added: 1,
          removed: 1,
        });
        await new Promise<void>((resolve) => {
          resolveTurn = resolve;
        });
        onEvent({
          type: 'usage_updated',
          est_saved_pct: 100,
          usage: {
            total: { input: 100, output: 50, cache_read: 400, cache_write: 0, cost_usd: 0 },
            baseline_cost_usd: 0.05,
            by_role: [],
          },
        });
        onEvent({ type: 'run_completed', status: 'succeeded', summary: 'Done', active_duration_ms: 900 });
        return {
          session_id: 'gui-test-1',
          status: 'succeeded' as const,
          summary: 'Done',
          usage: {
            total: { input: 100, output: 50, cache_read: 400, cache_write: 0, cost_usd: 0 },
            baseline_cost_usd: 0.05,
            by_role: [],
          },
          snapshot_id: 'snap-1',
          active_duration_ms: 900,
          hitl_wait_ms: 0,
        };
      }),
    });

    render(
      <AppStoreProvider
        ipcClient={client}
        subscribeHitl={async (fn) => {
          emitHitl = fn;
          return () => {};
        }}
      >
        <App />
      </AppStoreProvider>,
    );

    // Wait for workspace hydration -> WelcomeView renders.
    await screen.findByText('odyssey coding harness');

    // Type `@` mention and verify popover attaches chip without listing `.env`.
    const composer = screen.getByLabelText('Prompt composer');
    fireEvent.change(composer, { target: { value: 'Check @src' } });
    const option = await screen.findByText('src/app.ts');
    expect(screen.queryByText('.env')).toBeNull();
    fireEvent.mouseDown(option);

    // Submit prompt referencing @src/app.ts
    fireEvent.change(composer, { target: { value: 'Update constant' } });
    fireEvent.keyDown(composer, { key: 'Enter' });

    await screen.findByText('Updating app.ts now.');
    // Expand collapsed tool row
    const toolBtn = screen.getByRole('button', { name: /read_file/ });
    fireEvent.click(toolBtn);
    await screen.findByText('1| export const ok = true;');

    // Diff block toggles Split view cleanly
    fireEvent.click(screen.getByRole('button', { name: 'Split' }));
    expect(screen.getByTestId('split-diff-table')).toBeTruthy();

    // Verify startTurn received the ContextRef chip
    expect(client.startTurn).toHaveBeenCalledWith(
      expect.objectContaining({
        prompt: 'Update constant',
        references: [{ type: 'file', path: 'src/app.ts' }],
      }),
      expect.any(Function),
    );

    // While busy: mid-run steer queues chip, and /btw answers concurrently
    fireEvent.change(composer, { target: { value: 'also add export type' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    await screen.findByText(/queued for next step:.*also add export type/);
    expect(client.steerTurn).toHaveBeenCalledWith('also add export type', false);

    fireEvent.change(composer, { target: { value: '/btw why HMAC?' } });
    fireEvent.keyDown(composer, { key: 'Enter' });
    await screen.findByText('Because HMAC verifies raw transmitted bytes.');
    expect(screen.getByText(/ephemeral \(not in context\)/)).toBeTruthy();

    // Incoming HITL permission docks above composer & Allow once responds cleanly
    act(() => {
      emitHitl?.({
        type: 'permission',
        request_id: 'hitl-1',
        req: {
          tool_name: 'bash',
          tier: 'tier2',
          action_summary: 'npm run build',
          session_pattern: 'npm run build',
          detail: 'Runs build script',
        },
      });
    });
    const allowBtn = await screen.findByRole('button', { name: /Allow once/ });
    fireEvent.click(allowBtn);
    await waitFor(() => {
      expect(client.respondHitl).toHaveBeenCalledWith('hitl-1', {
        type: 'permission',
        decision: 'allow_once',
      });
    });

    // Finish turn
    act(() => {
      resolveTurn?.();
    });
    await screen.findByText(/550 tok \(80% cached\)/);
  });
});
