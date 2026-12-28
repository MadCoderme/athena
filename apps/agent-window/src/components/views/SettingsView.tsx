import { useCallback, useEffect, useState } from 'react';
import { Check, Code2, KeyRound, Save, Trash2, Zap } from 'lucide-react';
import type { KeychainKeyStatus, ModelValidationResult, ThemeId } from '../../lib/types';
import { applyCustomThemeColors, useAppStore } from '../../store/appStore';

const MODEL_ROLES = ['coder', 'scout', 'escalate', 'vision', 'btw'] as const;
const PROVIDERS = ['openrouter', 'anthropic', 'openai-compat', 'gemini', 'groq', 'ollama'];

type RoleEntry = {
  provider: string;
  model: string;
  fallback_provider?: string;
  fallback_model?: string;
  max_request_tokens?: number;
};

export function SettingsView() {
  const { state, dispatch, client } = useAppStore();
  const [configObj, setConfigObj] = useState<Record<string, unknown> | null>(null);
  const [rawToml, setRawToml] = useState('');
  const [configPath, setConfigPath] = useState('');
  const [showRaw, setShowRaw] = useState(false);
  const [saving, setSaving] = useState(false);

  const [keys, setKeys] = useState<KeychainKeyStatus[]>([]);
  const [keyDrafts, setKeyDrafts] = useState<Record<string, string>>({});
  const [testResults, setTestResults] = useState<Record<string, ModelValidationResult>>({});
  const [testingRole, setTestingRole] = useState<string | null>(null);

  const loadAll = useCallback(async () => {
    try {
      const [cfg, kc] = await Promise.all([client.readConfig(), client.keychainStatus()]);
      setRawToml(cfg.toml);
      setConfigPath(cfg.path);
      setConfigObj(cfg.config_json ?? {});
      setKeys(kc);
      dispatch({ type: 'set_keychain', status: kc });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  }, [client, dispatch]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const updateSectionField = (section: string, key: string, value: unknown) => {
    setConfigObj((prev) => {
      const base = prev ?? {};
      const sec = (base[section] as Record<string, unknown> | undefined) ?? {};
      return { ...base, [section]: { ...sec, [key]: value } };
    });
  };

  const updateModelRole = (role: string, patch: Partial<RoleEntry>) => {
    setConfigObj((prev) => {
      const base = prev ?? {};
      const models = (base.models as Record<string, unknown> | undefined) ?? {};
      const cur = (models[role] as RoleEntry | undefined) ?? {
        provider: 'openrouter',
        model: '',
      };
      return { ...base, models: { ...models, [role]: { ...cur, ...patch } } };
    });
  };

  const handleSave = async () => {
    setSaving(true);
    try {
      const res = showRaw
        ? await client.writeConfig(rawToml)
        : await client.writeConfigJson(configObj ?? {});
      setRawToml(res.toml);
      setConfigObj(res.config_json);
      dispatch({ type: 'set_config', config: res });
      applyCustomThemeColors(res.custom_colors);
      const ws = await client.getWorkspaceInfo();
      dispatch({ type: 'set_workspace', workspace: ws });
      dispatch({ type: 'set_toast', toast: { text: 'Saved athena.toml', level: 'info' } });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    } finally {
      setSaving(false);
    }
  };

  const handleTestRole = async (role: string) => {
    setTestingRole(role);
    try {
      const res = await client.validateModel(role);
      setTestResults((prev) => ({ ...prev, [role]: res }));
    } catch (err) {
      setTestResults((prev) => ({
        ...prev,
        [role]: { ok: false, role, model: '', latency_ms: 0, message: String(err) },
      }));
    } finally {
      setTestingRole(null);
    }
  };

  const handleSaveKey = async (envVar: string) => {
    const val = (keyDrafts[envVar] ?? '').trim();
    if (!val) return;
    try {
      const status = await client.keychainSet(envVar, val);
      setKeys((prev) => prev.map((k) => (k.env_var === envVar ? status : k)));
      setKeyDrafts((prev) => ({ ...prev, [envVar]: '' }));
      dispatch({ type: 'set_toast', toast: { text: `Saved ${envVar} to OS Keychain`, level: 'info' } });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleDeleteKey = async (envVar: string) => {
    try {
      const status = await client.keychainDelete(envVar);
      setKeys((prev) => prev.map((k) => (k.env_var === envVar ? status : k)));
      dispatch({ type: 'set_toast', toast: { text: `Removed ${envVar} from OS Keychain`, level: 'info' } });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const models = (configObj?.models as Record<string, RoleEntry | undefined>) ?? {};
  const workspace = (configObj?.workspace as Record<string, unknown>) ?? {};
  const context = (configObj?.context as Record<string, unknown>) ?? {};
  const hitl = (configObj?.hitl as Record<string, unknown>) ?? {};
  const tools = (configObj?.tools as Record<string, unknown>) ?? {};
  const sandbox = (configObj?.sandbox as Record<string, unknown>) ?? {};
  const browser = (configObj?.browser as Record<string, unknown>) ?? {};
  const skills = (configObj?.skills as Record<string, unknown>) ?? {};
  const cli = (configObj?.cli as Record<string, unknown>) ?? {};
  const colors = (cli.colors as Record<string, string | undefined>) ?? {};

  return (
    <main className="flex-1 overflow-y-auto px-6 py-6">
      <div className="mx-auto w-full max-w-[900px] space-y-6">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h1 className="text-lg font-semibold tracking-tight">Settings</h1>
            <p className="font-mono text-[11px]" style={{ color: 'var(--fg-muted)' }}>
              {configPath || 'athena.toml'}
            </p>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => setShowRaw((v) => !v)}
              className="flex items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-xs font-medium"
              style={{
                backgroundColor: showRaw ? 'var(--accent-soft)' : 'var(--bg-elevated)',
                borderColor: showRaw ? 'var(--accent)' : 'var(--border-subtle)',
                color: showRaw ? 'var(--accent)' : 'var(--fg-secondary)',
              }}
            >
              <Code2 size={13} />
              {showRaw ? 'Visual Editor' : 'Raw TOML'}
            </button>
            <button
              type="button"
              disabled={saving}
              onClick={() => void handleSave()}
              className="flex items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-medium disabled:opacity-45"
              style={{ backgroundColor: 'var(--accent)', color: 'var(--accent-fg)' }}
            >
              <Save size={13} />
              {saving ? 'Saving…' : 'Save Settings'}
            </button>
          </div>
        </div>

        {showRaw ? (
          <textarea
            value={rawToml}
            onChange={(e) => setRawToml(e.target.value)}
            rows={26}
            aria-label="Raw athena.toml"
            className="w-full rounded-[10px] border p-4 font-mono text-xs leading-relaxed outline-none"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-primary)',
            }}
          />
        ) : (
          <>
            {/* Role-Based Model Router */}
            <SettingsSection title="Role-Based Model Router">
              <div className="space-y-2.5">
                {MODEL_ROLES.map((role) => {
                  const entry = models[role];
                  const testRes = testResults[role];
                  return (
                    <div
                      key={role}
                      className="rounded-lg border p-3"
                      style={{
                        backgroundColor: 'var(--bg-surface)',
                        borderColor: 'var(--border-subtle)',
                      }}
                    >
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="w-20 shrink-0 font-mono text-xs font-semibold">
                          {role}
                        </span>
                        <select
                          aria-label={`${role} provider`}
                          value={entry?.provider ?? 'openrouter'}
                          onChange={(e) => updateModelRole(role, { provider: e.target.value })}
                          className="rounded border px-2 py-1 text-xs outline-none"
                          style={{
                            backgroundColor: 'var(--bg-elevated)',
                            borderColor: 'var(--border-subtle)',
                            color: 'var(--fg-primary)',
                          }}
                        >
                          {PROVIDERS.map((p) => (
                            <option key={p} value={p}>
                              {p}
                            </option>
                          ))}
                        </select>
                        <input
                          type="text"
                          aria-label={`${role} model`}
                          value={entry?.model ?? ''}
                          onChange={(e) => updateModelRole(role, { model: e.target.value })}
                          placeholder="Model ID (e.g. openrouter/free)"
                          className="min-w-[180px] flex-1 rounded border px-2.5 py-1 font-mono text-xs outline-none"
                          style={{
                            backgroundColor: 'var(--bg-elevated)',
                            borderColor: 'var(--border-subtle)',
                            color: 'var(--fg-primary)',
                          }}
                        />
                        <input
                          type="number"
                          aria-label={`${role} max request tokens`}
                          value={entry?.max_request_tokens ?? ''}
                          onChange={(e) =>
                            updateModelRole(role, {
                              max_request_tokens: e.target.value ? Number(e.target.value) : undefined,
                            })
                          }
                          placeholder="Max tok"
                          className="tabular-nums w-24 rounded border px-2 py-1 font-mono text-xs outline-none"
                          style={{
                            backgroundColor: 'var(--bg-elevated)',
                            borderColor: 'var(--border-subtle)',
                            color: 'var(--fg-primary)',
                          }}
                        />
                        <button
                          type="button"
                          disabled={testingRole === role}
                          onClick={() => void handleTestRole(role)}
                          className="flex items-center gap-1 rounded border px-2.5 py-1 text-xs font-medium disabled:opacity-45"
                          style={{
                            backgroundColor: 'var(--bg-elevated)',
                            borderColor: 'var(--border-subtle)',
                            color: 'var(--accent)',
                          }}
                        >
                          <Zap size={11} />
                          {testingRole === role ? 'Testing…' : 'Test'}
                        </button>
                      </div>
                      {testRes && (
                        <div
                          className="mt-1.5 font-mono text-[11px]"
                          style={{ color: testRes.ok ? 'var(--ok)' : 'var(--err)' }}
                        >
                          {testRes.ok ? '✓' : '✗'} {testRes.message}{' '}
                          {testRes.latency_ms > 0 ? `(${testRes.latency_ms}ms)` : ''}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </SettingsSection>

            {/* OS Keychain BYOK API Keys */}
            <SettingsSection title="BYOK API Keys (OS Keychain)">
              <div className="space-y-2">
                {keys.map((k) => (
                  <div
                    key={k.env_var}
                    className="flex flex-wrap items-center gap-2 rounded-lg border px-3 py-2"
                    style={{
                      backgroundColor: 'var(--bg-surface)',
                      borderColor: 'var(--border-subtle)',
                    }}
                  >
                    <KeyRound size={13} style={{ color: k.configured ? 'var(--ok)' : 'var(--fg-muted)' }} />
                    <div className="w-36 shrink-0">
                      <div className="text-xs font-medium">{k.label}</div>
                      <div className="font-mono text-[10px]" style={{ color: 'var(--fg-muted)' }}>
                        {k.configured
                          ? `${k.source} ✓${k.last4 ? ` ••••${k.last4}` : ''}`
                          : 'Not set'}
                      </div>
                    </div>
                    <input
                      type="password"
                      autoComplete="off"
                      aria-label={`${k.label} API key`}
                      value={keyDrafts[k.env_var] ?? ''}
                      onChange={(e) =>
                        setKeyDrafts((prev) => ({ ...prev, [k.env_var]: e.target.value }))
                      }
                      placeholder={k.configured ? 'Enter new key to replace…' : 'Paste API key…'}
                      className="min-w-[180px] flex-1 rounded border px-2.5 py-1 font-mono text-xs outline-none"
                      style={{
                        backgroundColor: 'var(--bg-elevated)',
                        borderColor: 'var(--border-subtle)',
                        color: 'var(--fg-primary)',
                      }}
                    />
                    <button
                      type="button"
                      disabled={!(keyDrafts[k.env_var] ?? '').trim()}
                      onClick={() => void handleSaveKey(k.env_var)}
                      className="flex items-center gap-1 rounded px-2.5 py-1 text-xs font-medium disabled:opacity-40"
                      style={{ backgroundColor: 'var(--accent)', color: 'var(--accent-fg)' }}
                    >
                      <Check size={11} />
                      Save
                    </button>
                    {k.source === 'keychain' && (
                      <button
                        type="button"
                        aria-label={`Remove ${k.label} key`}
                        onClick={() => void handleDeleteKey(k.env_var)}
                        className="rounded p-1 hover:opacity-80"
                        style={{ color: 'var(--err)' }}
                      >
                        <Trash2 size={12} />
                      </button>
                    )}
                  </div>
                ))}
              </div>
              <p className="mt-2 text-[11px]" style={{ color: 'var(--fg-muted)' }}>
                Keys are stored exclusively in your OS Keychain and never written to athena.toml or returned to the UI.
              </p>
            </SettingsSection>

            {/* Budgets & Harness Controls */}
            <SettingsSection title="Safety, Budgets & Harness">
              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                <NumField
                  label="Max Task Cost ($)"
                  value={Number(workspace.max_task_cost_usd ?? 1.5)}
                  step="0.1"
                  onChange={(v) => updateSectionField('workspace', 'max_task_cost_usd', v)}
                />
                <NumField
                  label="Max Steps / Node"
                  value={Number(workspace.max_steps_per_node ?? 30)}
                  onChange={(v) => updateSectionField('workspace', 'max_steps_per_node', v)}
                />
                <NumField
                  label="Compaction Ceiling (tok)"
                  value={Number(context.compaction_max_tokens ?? 18000)}
                  step="1000"
                  onChange={(v) => updateSectionField('context', 'compaction_max_tokens', v)}
                />
                <SelectField
                  label="HITL Write Policy"
                  value={String(hitl.write_policy ?? 'default')}
                  options={['default', 'auto', 'ask']}
                  onChange={(v) => updateSectionField('hitl', 'write_policy', v)}
                />
                <SelectField
                  label="Sandbox Provider"
                  value={String(sandbox.provider ?? 'auto')}
                  options={['auto', 'os', 'docker', 'podman']}
                  onChange={(v) => updateSectionField('sandbox', 'provider', v)}
                />
                <SelectField
                  label="Browser External Policy"
                  value={String(browser.external_policy ?? 'ask')}
                  options={['localhost_only', 'ask', 'auto']}
                  onChange={(v) => updateSectionField('browser', 'external_policy', v)}
                />
                <SelectField
                  label="Remote Skill Search"
                  value={String(skills.remote_search ?? 'auto')}
                  options={['auto', 'ask', 'manual', 'off']}
                  onChange={(v) => updateSectionField('skills', 'remote_search', v)}
                />
                <label className="flex items-center gap-2 self-end pb-1 text-xs">
                  <input
                    type="checkbox"
                    checked={Boolean(tools.lazy_loading ?? true)}
                    onChange={(e) => updateSectionField('tools', 'lazy_loading', e.target.checked)}
                  />
                  <span>Lazy tool-group loading</span>
                </label>
              </div>
            </SettingsSection>

            {/* Appearance */}
            <SettingsSection title="Appearance">
              <div className="mb-3 flex flex-wrap gap-2">
                {(
                  [
                    ['odyssey-light', 'Odyssey Cream Light'],
                    ['odyssey-dark', 'Odyssey Pine Dark'],
                  ] as Array<[ThemeId, string]>
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    onClick={() => {
                      dispatch({ type: 'set_theme', theme: id });
                      updateSectionField('cli', 'theme', id);
                    }}
                    className="rounded-md border px-3 py-1.5 text-xs font-medium"
                    style={{
                      backgroundColor:
                        state.theme === id ? 'var(--accent-soft)' : 'var(--bg-surface)',
                      borderColor: state.theme === id ? 'var(--accent)' : 'var(--border-subtle)',
                      color: state.theme === id ? 'var(--accent)' : 'var(--fg-secondary)',
                    }}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-4">
                {(['accent', 'cream', 'bg', 'surface'] as const).map((key) => (
                  <label key={key} className="block text-[11px]" style={{ color: 'var(--fg-muted)' }}>
                    <span className="mb-1 block capitalize">{key} hex</span>
                    <input
                      type="text"
                      value={colors[key] ?? ''}
                      onChange={(e) => {
                        const val = e.target.value || undefined;
                        const nextColors = { ...colors, [key]: val };
                        updateSectionField('cli', 'colors', nextColors);
                        applyCustomThemeColors(nextColors);
                      }}
                      placeholder="#..."
                      className="w-full rounded border px-2 py-1 font-mono text-xs outline-none"
                      style={{
                        backgroundColor: 'var(--bg-surface)',
                        borderColor: 'var(--border-subtle)',
                        color: 'var(--fg-primary)',
                      }}
                    />
                  </label>
                ))}
              </div>
            </SettingsSection>
          </>
        )}
      </div>
    </main>
  );
}

function SettingsSection({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section
      className="rounded-[10px] border p-4"
      style={{
        backgroundColor: 'var(--bg-elevated)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      <h2 className="mb-3 text-xs font-semibold tracking-wide uppercase" style={{ color: 'var(--fg-secondary)' }}>
        {title}
      </h2>
      {children}
    </section>
  );
}

function NumField({
  label,
  value,
  step = '1',
  onChange,
}: {
  label: string;
  value: number;
  step?: string;
  onChange: (v: number) => void;
}) {
  return (
    <label className="block text-[11px]" style={{ color: 'var(--fg-muted)' }}>
      <span className="mb-1 block">{label}</span>
      <input
        type="number"
        step={step}
        value={value}
        onChange={(e) => onChange(Number(e.target.value))}
        className="tabular-nums w-full rounded border px-2.5 py-1.5 font-mono text-xs outline-none"
        style={{
          backgroundColor: 'var(--bg-surface)',
          borderColor: 'var(--border-subtle)',
          color: 'var(--fg-primary)',
        }}
      />
    </label>
  );
}

function SelectField({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: string;
  options: string[];
  onChange: (v: string) => void;
}) {
  return (
    <label className="block text-[11px]" style={{ color: 'var(--fg-muted)' }}>
      <span className="mb-1 block">{label}</span>
      <select
        value={value}
        onChange={(e) => onChange(e.target.value)}
        className="w-full rounded border px-2 py-1.5 text-xs outline-none"
        style={{
          backgroundColor: 'var(--bg-surface)',
          borderColor: 'var(--border-subtle)',
          color: 'var(--fg-primary)',
        }}
      >
        {options.map((opt) => (
          <option key={opt} value={opt}>
            {opt}
          </option>
        ))}
      </select>
    </label>
  );
}
