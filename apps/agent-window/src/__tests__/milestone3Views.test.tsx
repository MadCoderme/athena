import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { AppStoreProvider, type IpcClient } from '../store/appStore';
import type { WorkspaceInfo } from '../lib/types';

const mockWorkspace: WorkspaceInfo = {
  root: '/repo/example',
  name: 'example',
  git_branch: 'main',
  session_id: 'gui-m3-1',
  coder_label: 'openrouter/free',
  baseline_model: 'anthropic/claude-sonnet-4-6',
  lazy_loading: true,
  tools_summary: 'lazy (10 core)',
  theme: 'odyssey-light',
  custom_colors: {},
  missing_api_key: null,
  deep_link: null,
};

function makeM3Client(overrides: Partial<IpcClient> = {}): IpcClient {
  return {
    getWorkspaceInfo: vi.fn().mockResolvedValue(mockWorkspace),
    setWorkspace: vi.fn().mockResolvedValue(mockWorkspace),
    startTurn: vi.fn(),
    steerTurn: vi.fn().mockResolvedValue(true),
    cancelTurn: vi.fn().mockResolvedValue(undefined),
    runBtw: vi.fn(),
    respondHitl: vi.fn().mockResolvedValue(undefined),
    listSessions: vi.fn().mockResolvedValue([]),
    resumeSession: vi.fn(),
    newSession: vi.fn().mockResolvedValue(mockWorkspace),
    compactSession: vi.fn().mockResolvedValue({
      before_tokens: 14000,
      after_tokens: 4200,
      checkpoint_path: '/repo/example/.athena/checkpoint.md',
    }),
    exportSession: vi.fn().mockResolvedValue('/repo/example/transcript.md'),
    rollbackSession: vi.fn().mockResolvedValue('snap-1'),
    workspaceIndex: vi.fn().mockResolvedValue([]),
    resolveAttachments: vi.fn().mockResolvedValue([]),
    getTelemetry: vi.fn().mockResolvedValue({
      session_usage: {
        total: { input: 2000, output: 500, cache_read: 6000, cache_write: 0, cost_usd: 0.02 },
        baseline_cost_usd: 0.1,
        by_role: [['coder', { input: 2000, output: 500, cache_read: 6000, cache_write: 0, cost_usd: 0.02 }]],
      },
      routing_stats: [
        {
          language: 'typescript',
          model: 'openrouter/free',
          runs: 4,
          pass_rate: 0.75,
          avg_cost_usd: 0.0,
          avg_duration_ms: 4200,
          avg_repair_cycles: 0.5,
          cache_hit_pct: 62,
        },
      ],
      recommendations: ['Keep openrouter/free for TypeScript quick edits'],
      enabled_tool_groups: ['core', 'lsp'],
      active_tokens_est: 12000,
      compaction_max_tokens: 18000,
    }),
    listSandboxes: vi.fn().mockResolvedValue([
      { id: 'sbx-1', path: '/repo/.athena/sandboxes/sbx-1', branch: 'exp-1', base_commit: 'abc1234' },
    ]),
    sandboxDiff: vi.fn().mockResolvedValue('@@ -1 +1 @@\n-old\n+new\n'),
    promoteSandbox: vi.fn().mockResolvedValue('Promoted sandbox `sbx-1` (1 file diff(s))'),
    discardSandbox: vi.fn().mockResolvedValue(undefined),
    lspStatus: vi.fn().mockResolvedValue([
      { language: 'typescript', command: 'typescript-language-server', pid: 4242, open_files: 2, status: 'running', idle_secs: 3 },
    ]),
    lspRestart: vi.fn().mockResolvedValue(undefined),
    listMemoryLessons: vi.fn().mockResolvedValue([
      {
        id: 'les-1',
        scope: 'project',
        triggers: ['vitest'],
        rule: 'Always mock fetch in unit tests.',
        evidence: 'CI flake',
        confidence: 0.9,
        times_applied: 2,
      },
    ]),
    addMemoryLesson: vi.fn().mockResolvedValue({
      id: 'les-2',
      scope: 'project',
      triggers: ['rust'],
      rule: 'Run cargo fmt before committing.',
      evidence: 'style check',
      confidence: 0.9,
      times_applied: 0,
    }),
    deleteMemoryLesson: vi.fn().mockResolvedValue(true),
    promoteMemoryLesson: vi.fn().mockResolvedValue(true),
    listSessionBlobs: vi.fn().mockResolvedValue([
      { id: 'abcdef12', size_bytes: 4096, preview: 'log output line 1' },
    ]),
    readSessionBlob: vi.fn().mockResolvedValue('FULL BLOB CONTENTS'),
    listExtensionsAndSkills: vi.fn().mockResolvedValue([
      {
        id: 'demo-ext',
        name: 'Demo Extension',
        kind: 'extension',
        format: 'athena-ext',
        scope: 'project',
        description: 'Sample modular extension',
        enabled: true,
        source: './demo-ext',
        commit_sha: 'deadbeef1234',
        est_context_tokens: 90,
      },
    ]),
    stageExtension: vi.fn().mockResolvedValue({
      id: 'safe-ext',
      name: 'Safe Ext',
      version: '0.1.0',
      description: 'Safe helper',
      source: 'github:org/safe-ext',
      format: 'athena-ext',
      commit_sha: '1234567890ab',
      trusted: true,
      permissions: { filesystem: ['read:workspace'], network: [], env: [] },
      components_summary: ['1 skill(s)'],
      est_context_tokens: 55,
      risk_level: 'low',
      findings: [],
    }),
    installExtension: vi.fn().mockResolvedValue('safe-ext'),
    toggleExtension: vi.fn().mockResolvedValue(true),
    removeExtensionOrSkill: vi.fn().mockResolvedValue(true),
    openInEditor: vi.fn().mockResolvedValue('code'),
    readConfig: vi.fn().mockResolvedValue({
      toml: '[workspace]\nmax_task_cost_usd = 1.5\n',
      path: '/repo/example/athena.toml',
      theme: 'odyssey-light',
      custom_colors: {},
      config_json: {
        workspace: { max_task_cost_usd: 1.5, max_steps_per_node: 30 },
        models: { coder: { provider: 'openrouter', model: 'openrouter/free' } },
        context: { compaction_max_tokens: 18000 },
        hitl: { write_policy: 'default' },
        sandbox: { provider: 'auto' },
        browser: { external_policy: 'ask' },
        skills: { remote_search: 'auto' },
        tools: { lazy_loading: true },
        cli: { theme: 'odyssey-light' },
      },
    }),
    writeConfig: vi.fn().mockResolvedValue({
      toml: '[workspace]\nmax_task_cost_usd = 2.0\n',
      path: '/repo/example/athena.toml',
      theme: 'odyssey-dark',
      custom_colors: {},
      config_json: { cli: { theme: 'odyssey-dark' } },
    }),
    writeConfigJson: vi.fn().mockResolvedValue({
      toml: '[cli]\ntheme = "odyssey-dark"\n',
      path: '/repo/example/athena.toml',
      theme: 'odyssey-dark',
      custom_colors: {},
      config_json: { cli: { theme: 'odyssey-dark' } },
    }),
    keychainStatus: vi.fn().mockResolvedValue([
      { env_var: 'OPENROUTER_API_KEY', label: 'OpenRouter', configured: true, source: 'keychain', last4: '9a2f' },
      { env_var: 'ANTHROPIC_API_KEY', label: 'Anthropic', configured: false, source: 'none', last4: null },
    ]),
    keychainSet: vi.fn().mockResolvedValue({
      env_var: 'ANTHROPIC_API_KEY',
      label: 'Anthropic',
      configured: true,
      source: 'keychain',
      last4: '4321',
    }),
    keychainDelete: vi.fn().mockResolvedValue({
      env_var: 'OPENROUTER_API_KEY',
      label: 'OpenRouter',
      configured: false,
      source: 'none',
      last4: null,
    }),
    validateModel: vi.fn().mockResolvedValue({
      ok: true,
      role: 'coder',
      model: 'openrouter/free',
      latency_ms: 142,
      message: 'Connected successfully',
    }),
    ...overrides,
  };
}

describe('Milestone 3 Views & Inspector', () => {
  it('inspector drawer renders context meter, blob reader, and triggers compactSession', async () => {
    const client = makeM3Client();
    render(
      <AppStoreProvider ipcClient={client}>
        <App />
      </AppStoreProvider>,
    );
    await screen.findByText('odyssey coding harness');

    fireEvent.click(screen.getByRole('button', { name: 'Toggle inspector' }));
    await screen.findByText('12.0k / 18.0k');
    fireEvent.click(screen.getByRole('button', { name: 'Compact Context' }));
    await waitFor(() => expect(client.compactSession).toHaveBeenCalled());

    fireEvent.click(await screen.findByText('blob:abcdef12'));
    await screen.findByText('FULL BLOB CONTENTS');
  });

  it('monitor view promotes sandbox, restarts LSP, and adds/deletes memory lessons', async () => {
    const client = makeM3Client();
    render(
      <AppStoreProvider ipcClient={client}>
        <App />
      </AppStoreProvider>,
    );
    await screen.findByText('odyssey coding harness');

    fireEvent.click(screen.getByRole('button', { name: 'Monitor' }));
    await screen.findByText(/Keep openrouter\/free for TypeScript quick edits/);
    await screen.findByText('sbx-1');

    fireEvent.click(screen.getByRole('button', { name: 'Promote' }));
    await waitFor(() => expect(client.promoteSandbox).toHaveBeenCalledWith('sbx-1'));

    fireEvent.click(screen.getByRole('button', { name: 'Restart All' }));
    await waitFor(() => expect(client.lspRestart).toHaveBeenCalled());

    fireEvent.click(screen.getByRole('button', { name: 'Add Lesson' }));
    fireEvent.change(screen.getByLabelText('Lesson rule'), {
      target: { value: 'Run cargo fmt before committing.' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Save Lesson' }));
    await waitFor(() => expect(client.addMemoryLesson).toHaveBeenCalled());

    fireEvent.click(screen.getByRole('button', { name: 'Delete lesson les-1' }));
    await waitFor(() => expect(client.deleteMemoryLesson).toHaveBeenCalledWith('les-1'));
  });

  it('extensions view stages Security Trust Card and approves install', async () => {
    const client = makeM3Client();
    render(
      <AppStoreProvider ipcClient={client}>
        <App />
      </AppStoreProvider>,
    );
    await screen.findByText('odyssey coding harness');

    fireEvent.click(screen.getByRole('button', { name: 'Extensions' }));
    await screen.findByText('Demo Extension');

    fireEvent.change(screen.getByLabelText('Extension source'), {
      target: { value: 'github:org/safe-ext' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'Inspect' }));
    await screen.findByRole('region', { name: 'Security Trust Card' });
    expect(screen.getByText('Safe Ext')).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: 'Approve & Install' }));
    await waitFor(() =>
      expect(client.installExtension).toHaveBeenCalledWith('github:org/safe-ext', 'project'),
    );
  });

  it('settings view validates model, saves masked OS Keychain key, toggles theme, and writes config', async () => {
    const client = makeM3Client();
    render(
      <AppStoreProvider ipcClient={client}>
        <App />
      </AppStoreProvider>,
    );
    await screen.findByText('odyssey coding harness');

    fireEvent.click(screen.getByRole('button', { name: 'Settings' }));
    await screen.findByText('Role-Based Model Router');
    expect(screen.getByText(/••••9a2f/)).toBeTruthy();

    const testBtns = screen.getAllByRole('button', { name: 'Test' });
    fireEvent.click(testBtns[0]);
    await screen.findByText(/Connected successfully/);
    expect(client.validateModel).toHaveBeenCalledWith('coder');

    fireEvent.change(screen.getByLabelText('Anthropic API key'), {
      target: { value: 'sk-ant-secret-4321' },
    });
    fireEvent.click(screen.getAllByRole('button', { name: 'Save' })[1]);
    await waitFor(() =>
      expect(client.keychainSet).toHaveBeenCalledWith('ANTHROPIC_API_KEY', 'sk-ant-secret-4321'),
    );
    await screen.findByText(/••••4321/);

    fireEvent.click(screen.getByRole('button', { name: 'Odyssey Pine Dark' }));
    expect(document.documentElement.getAttribute('data-theme')).toBe('odyssey-dark');

    fireEvent.click(screen.getByRole('button', { name: 'Save Settings' }));
    await waitFor(() => expect(client.writeConfigJson).toHaveBeenCalled());
  });
});
