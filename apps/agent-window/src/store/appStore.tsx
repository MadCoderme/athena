import React, { createContext, useContext, useEffect, useReducer } from 'react';
import type {
  AgentEvent,
  ConfigPayload,
  CustomColors,
  HitlRequestEvent,
  KeychainKeyStatus,
  ResolvedAttachment,
  RunStatus,
  SessionDetailDto,
  SessionSummary,
  SessionUsage,
  SwarmWorkerStatus,
  ThemeId,
  ViewId,
  WorkspaceInfo,
} from '../lib/types';
import { ipc, isTauriRuntime, onHitlRequest } from '../lib/ipc';
import { calcCacheHitPct, extractScreenshotDataUrl, shortModelName } from '../lib/format';

export type IpcClient = typeof ipc;

export interface ToolRowState {
  call_id: string;
  name: string;
  args_preview: string;
  read_only: boolean;
  duration_ms?: number;
  truncated_chars?: number;
  ok?: boolean;
  summary?: string;
  screenshot_data_url?: string | null;
}

export type TranscriptItem =
  | {
      kind: 'user';
      id: string;
      text: string;
      chips: Array<{ label: string; est_tokens: number }>;
      attachments: ResolvedAttachment[];
    }
  | {
      kind: 'assistant';
      id: string;
      text: string;
      thinking: string;
      isStreaming: boolean;
    }
  | {
      kind: 'tool_batch';
      id: string;
      parallel: boolean;
      tools: ToolRowState[];
    }
  | {
      kind: 'diff';
      id: string;
      path: string;
      unified_diff: string;
      added: number;
      removed: number;
    }
  | {
      kind: 'btw';
      id: string;
      question: string;
      answer: string;
      isPending: boolean;
    }
  | {
      kind: 'notice';
      id: string;
      text: string;
      level: 'info' | 'warn' | 'error' | 'steer';
    }
  | {
      kind: 'turn_footer';
      id: string;
      verifiers: Array<{ command: string; passed: boolean }>;
      tokens: number;
      cache_pct: number;
      duration_secs: number;
      cost_usd: number;
      baseline_cost_usd: number;
      baseline_label: string;
      status: RunStatus;
    };

export interface SwarmWorkerState {
  worker_id: string;
  label: string;
  status: SwarmWorkerStatus;
  step: number;
  max_steps: number;
  tokens: number;
  cost_usd: number;
  elapsed_ms: number;
}

export interface ActiveSwarmState {
  topology: string;
  active: boolean;
  workers: SwarmWorkerState[];
}

export interface SessionDiffSummary {
  path: string;
  unified_diff: string;
  added: number;
  removed: number;
}

export interface WorkflowStepEntry {
  id: string;
  node: string;
  role: string;
  model: string;
  timestamp: string;
  duration_ms?: number;
  tokens?: number;
  verifier_cmd?: string;
  verifier_passed?: boolean;
}

export interface StepTimingEntry {
  role: string;
  model: string;
  ttft_ms: number;
  total_ms: number;
  input_tokens: number;
  output_tokens: number;
  cached_tokens: number;
}

export interface AppState {
  theme: ThemeId;
  activeView: ViewId;
  sidebarCollapsed: boolean;
  inspectorOpen: boolean;
  expandedDetails: boolean;
  planMode: boolean;
  isBusy: boolean;
  btwInFlight: boolean;
  spinnerLabel: string;
  spinnerPhase: string;
  turnStartMs: number | null;
  queuedSteer: string | null;
  tauriConnected: boolean;
  workspace: WorkspaceInfo | null;
  config: ConfigPayload | null;
  sessions: SessionSummary[];
  activeSessionId: string | null;
  transcript: TranscriptItem[];
  sessionDiffs: SessionDiffSummary[];
  workflowSteps: WorkflowStepEntry[];
  lastTimings: StepTimingEntry[];
  activeRefs: Array<{ label: string; est_tokens: number }>;
  sessionUsage: SessionUsage;
  estSavedPct: number;
  turnVerifiers: Array<{ command: string; passed: boolean }>;
  activeSwarm: ActiveSwarmState | null;
  pendingHitl: HitlRequestEvent | null;
  keychainStatus: KeychainKeyStatus[];
  deepLink: string | null;
  toast: { text: string; level: 'info' | 'warn' | 'error' } | null;
  error: string | null;
}

const emptyUsage: SessionUsage = {
  total: { input: 0, output: 0, cache_read: 0, cache_write: 0, cost_usd: 0 },
  baseline_cost_usd: 0,
  by_role: [],
};

let seqCounter = 1;
function nextId(prefix: string): string {
  return `${prefix}-${Date.now()}-${seqCounter++}`;
}

export type Action =
  | { type: 'set_theme'; theme: ThemeId }
  | { type: 'set_view'; view: ViewId }
  | { type: 'toggle_sidebar' }
  | { type: 'toggle_inspector' }
  | { type: 'toggle_expanded_details' }
  | { type: 'toggle_plan' }
  | { type: 'set_busy'; busy: boolean; label?: string }
  | { type: 'set_btw_pending'; question: string }
  | { type: 'set_btw_done'; question: string; answer: string }
  | { type: 'set_btw_failed'; question: string; error: string }
  | { type: 'set_queued_steer'; message: string | null }
  | { type: 'set_workspace'; workspace: WorkspaceInfo }
  | { type: 'set_config'; config: ConfigPayload }
  | { type: 'set_sessions'; sessions: SessionSummary[] }
  | { type: 'push_user_turn'; text: string; chips: Array<{ label: string; est_tokens: number }>; attachments: ResolvedAttachment[] }
  | { type: 'push_notice'; text: string; level: 'info' | 'warn' | 'error' | 'steer' }
  | { type: 'apply_event'; event: AgentEvent }
  | { type: 'hydrate_session'; detail: SessionDetailDto }
  | { type: 'clear_transcript' }
  | { type: 'set_hitl'; hitl: HitlRequestEvent | null }
  | { type: 'set_keychain'; status: KeychainKeyStatus[] }
  | { type: 'set_toast'; toast: { text: string; level: 'info' | 'warn' | 'error' } | null }
  | { type: 'set_error'; error: string | null };

const initialState: AppState = {
  theme: 'odyssey-light',
  activeView: 'workspace',
  sidebarCollapsed: false,
  inspectorOpen: false,
  expandedDetails: false,
  planMode: false,
  isBusy: false,
  btwInFlight: false,
  spinnerLabel: '',
  spinnerPhase: 'thinking…',
  turnStartMs: null,
  queuedSteer: null,
  tauriConnected: false,
  workspace: null,
  config: null,
  sessions: [],
  activeSessionId: null,
  transcript: [],
  sessionDiffs: [],
  workflowSteps: [],
  lastTimings: [],
  activeRefs: [],
  sessionUsage: emptyUsage,
  estSavedPct: 0,
  turnVerifiers: [],
  activeSwarm: null,
  pendingHitl: null,
  keychainStatus: [],
  deepLink: null,
  toast: null,
  error: null,
};

function sealStreamingAssistant(items: TranscriptItem[]): TranscriptItem[] {
  return items.map((item) =>
    item.kind === 'assistant' && item.isStreaming ? { ...item, isStreaming: false } : item,
  );
}

export function applyAgentEvent(state: AppState, event: AgentEvent): AppState {
  switch (event.type) {
    case 'session_started':
      return { ...state, activeSessionId: event.session_id };

    case 'graph_node_entered':
      return {
        ...state,
        isBusy: true,
        spinnerLabel: `${event.role}(${shortModelName(event.model)})`,
        spinnerPhase: event.node === 'verify' ? 'verifying…' : 'thinking…',
        turnStartMs: state.turnStartMs ?? Date.now(),
        workflowSteps: [
          ...state.workflowSteps.slice(-99),
          {
            id: nextId('wf'),
            node: event.node,
            role: event.role,
            model: event.model,
            timestamp: new Date().toISOString(),
          },
        ],
      };

    case 'token_delta': {
      const items = [...state.transcript];
      const last = items[items.length - 1];
      if (last && last.kind === 'assistant' && last.isStreaming) {
        items[items.length - 1] = event.is_thinking
          ? { ...last, thinking: last.thinking + event.text }
          : { ...last, text: last.text + event.text };
      } else {
        items.push({
          kind: 'assistant',
          id: nextId('asst'),
          text: event.is_thinking ? '' : event.text,
          thinking: event.is_thinking ? event.text : '',
          isStreaming: true,
        });
      }
      return {
        ...state,
        transcript: items,
        spinnerPhase: event.is_thinking ? 'thinking…' : 'writing…',
      };
    }

    case 'tool_batch_started': {
      const items = sealStreamingAssistant(state.transcript);
      items.push({
        kind: 'tool_batch',
        id: nextId('tb'),
        parallel: event.parallel,
        tools: event.calls.map((c) => ({
          call_id: c.call_id,
          name: c.name,
          args_preview: c.args_preview,
          read_only: c.read_only,
        })),
      });
      return {
        ...state,
        transcript: items,
        spinnerPhase: `running ${event.calls[0]?.name ?? 'tool'}…`,
      };
    }

    case 'tool_completed': {
      const screenshot =
        event.name === 'browser_screenshot' ? extractScreenshotDataUrl(event.summary) : null;
      let updated = false;
      const items = state.transcript.map((item) => {
        if (item.kind !== 'tool_batch') return item;
        const idx = item.tools.findIndex((t) => t.call_id === event.call_id);
        if (idx === -1) return item;
        updated = true;
        const tools = [...item.tools];
        tools[idx] = {
          ...tools[idx],
          duration_ms: event.duration_ms,
          truncated_chars: event.truncated_chars,
          ok: event.ok,
          summary: event.summary,
          screenshot_data_url: screenshot,
        };
        return { ...item, tools };
      });
      if (!updated) {
        items.push({
          kind: 'tool_batch',
          id: nextId('tb'),
          parallel: false,
          tools: [
            {
              call_id: event.call_id,
              name: event.name,
              args_preview: '',
              read_only: true,
              duration_ms: event.duration_ms,
              truncated_chars: event.truncated_chars,
              ok: event.ok,
              summary: event.summary,
              screenshot_data_url: screenshot,
            },
          ],
        });
      }
      return { ...state, transcript: items };
    }

    case 'diff_proposed': {
      const items = sealStreamingAssistant(state.transcript);
      items.push({
        kind: 'diff',
        id: nextId('diff'),
        path: event.path,
        unified_diff: event.unified_diff,
        added: event.added,
        removed: event.removed,
      });
      const existing = state.sessionDiffs.filter((d) => d.path !== event.path);
      return {
        ...state,
        transcript: items,
        sessionDiffs: [
          ...existing,
          {
            path: event.path,
            unified_diff: event.unified_diff,
            added: event.added,
            removed: event.removed,
          },
        ],
      };
    }

    case 'verifier_finished': {
      const verifiers = [
        ...state.turnVerifiers,
        { command: event.command, passed: event.passed },
      ];
      const items = [...state.transcript];
      if (!event.passed && event.minified_output.trim()) {
        items.push({
          kind: 'notice',
          id: nextId('ver'),
          text: `verify failed · ${event.command}: ${event.minified_output.trim().slice(0, 400)}`,
          level: 'error',
        });
      }
      const wfSteps = [...state.workflowSteps];
      if (wfSteps.length > 0) {
        wfSteps[wfSteps.length - 1] = {
          ...wfSteps[wfSteps.length - 1],
          verifier_cmd: event.command,
          verifier_passed: event.passed,
        };
      }
      return { ...state, transcript: items, turnVerifiers: verifiers, workflowSteps: wfSteps };
    }

    case 'escalation_triggered':
      return {
        ...state,
        transcript: [
          ...sealStreamingAssistant(state.transcript),
          {
            kind: 'notice',
            id: nextId('esc'),
            text: `escalated ${event.from_role} → ${event.to_role}: ${event.reason}`,
            level: 'warn',
          },
        ],
      };

    case 'provider_retry':
      return {
        ...state,
        transcript: [
          ...state.transcript,
          {
            kind: 'notice',
            id: nextId('retry'),
            text: `↻ ${event.model} retrying in ${(event.delay_ms / 1000).toFixed(1)}s (${event.attempt}/${event.max_attempts}): ${event.reason}`,
            level: 'warn',
          },
        ],
      };

    case 'usage_updated':
      return {
        ...state,
        sessionUsage: event.usage,
        estSavedPct: event.est_saved_pct,
      };

    case 'context_compacted':
      return {
        ...state,
        transcript: [
          ...sealStreamingAssistant(state.transcript),
          {
            kind: 'notice',
            id: nextId('cmp'),
            text: `compacted ${(event.before_tokens / 1000).toFixed(1)}k → ${(event.after_tokens / 1000).toFixed(1)}k`,
            level: 'info',
          },
        ],
      };

    case 'user_steered':
      return {
        ...state,
        queuedSteer: null,
        transcript: [
          ...sealStreamingAssistant(state.transcript),
          {
            kind: 'notice',
            id: nextId('steer'),
            text: `↳ steer: ${event.message}`,
            level: 'steer',
          },
        ],
      };

    case 'btw_answered': {
      const idx = state.transcript.findIndex(
        (it) => it.kind === 'btw' && it.isPending && it.question === event.question,
      );
      const items = [...state.transcript];
      if (idx >= 0) {
        items[idx] = {
          kind: 'btw',
          id: items[idx].id,
          question: event.question,
          answer: event.answer,
          isPending: false,
        };
      } else {
        items.push({
          kind: 'btw',
          id: nextId('btw'),
          question: event.question,
          answer: event.answer,
          isPending: false,
        });
      }
      return { ...state, transcript: items, btwInFlight: false };
    }

    case 'budget_reached':
      return {
        ...state,
        transcript: [
          ...sealStreamingAssistant(state.transcript),
          {
            kind: 'notice',
            id: nextId('bud'),
            text: `budget reached (${event.current} / ${event.limit})`,
            level: 'warn',
          },
        ],
      };

    case 'swarm_started':
      return {
        ...state,
        activeSwarm: {
          topology: event.topology,
          active: true,
          workers: event.worker_ids.map((id) => ({
            worker_id: id,
            label: id,
            status: 'running',
            step: 0,
            max_steps: 15,
            tokens: 0,
            cost_usd: 0,
            elapsed_ms: 0,
          })),
        },
      };

    case 'swarm_worker_updated': {
      const base = state.activeSwarm ?? { topology: 'map', active: true, workers: [] };
      const existing = base.workers.findIndex((w) => w.worker_id === event.worker_id);
      const nextWorker: SwarmWorkerState = {
        worker_id: event.worker_id,
        label: event.label,
        status: event.status,
        step: event.step,
        max_steps: event.max_steps,
        tokens: event.tokens,
        cost_usd: event.cost_usd,
        elapsed_ms: event.elapsed_ms,
      };
      const workers = [...base.workers];
      if (existing >= 0) {
        workers[existing] = nextWorker;
      } else {
        workers.push(nextWorker);
      }
      return { ...state, activeSwarm: { ...base, active: true, workers } };
    }

    case 'swarm_merged':
      return {
        ...state,
        activeSwarm: state.activeSwarm ? { ...state.activeSwarm, active: false } : null,
        transcript: [
          ...state.transcript,
          {
            kind: 'notice',
            id: nextId('swm'),
            text: `swarm merged (${event.passed ? 'passed' : 'conflicts'}): ${event.summary}`,
            level: event.passed ? 'info' : 'warn',
          },
        ],
      };

    case 'tool_groups_loaded':
      return {
        ...state,
        transcript: [
          ...state.transcript,
          {
            kind: 'notice',
            id: nextId('tg'),
            text: `loaded tools: ${event.groups.join(', ')} (+${event.tool_count} tools · ~${event.schema_tokens_added}t)`,
            level: 'info',
          },
        ],
      };

    case 'run_completed': {
      const items = sealStreamingAssistant(state.transcript);
      const totalTok =
        state.sessionUsage.total.input +
        state.sessionUsage.total.cache_read +
        state.sessionUsage.total.cache_write +
        state.sessionUsage.total.output;
      const secs =
        event.active_duration_ms !== undefined
          ? event.active_duration_ms / 1000
          : state.turnStartMs
            ? (Date.now() - state.turnStartMs) / 1000
            : 0;
      items.push({
        kind: 'turn_footer',
        id: nextId('ft'),
        verifiers: state.turnVerifiers,
        tokens: totalTok,
        cache_pct: calcCacheHitPct(state.sessionUsage.total),
        duration_secs: secs,
        cost_usd: state.sessionUsage.total.cost_usd,
        baseline_cost_usd: state.sessionUsage.baseline_cost_usd,
        baseline_label: shortModelName(state.workspace?.baseline_model ?? 'sonnet'),
        status: event.status,
      });
      return {
        ...state,
        transcript: items,
        isBusy: false,
        queuedSteer: null,
        turnStartMs: null,
        turnVerifiers: [],
        activeSwarm: state.activeSwarm ? { ...state.activeSwarm, active: false } : null,
      };
    }

    case 'step_timing': {
      const wfSteps = [...state.workflowSteps];
      if (wfSteps.length > 0) {
        wfSteps[wfSteps.length - 1] = {
          ...wfSteps[wfSteps.length - 1],
          duration_ms: event.total_ms,
          tokens: event.input_tokens + event.output_tokens,
        };
      }
      return {
        ...state,
        workflowSteps: wfSteps,
        lastTimings: [
          ...state.lastTimings.slice(-49),
          {
            role: event.role,
            model: event.model,
            ttft_ms: event.ttft_ms,
            total_ms: event.total_ms,
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            cached_tokens: event.cached_tokens,
          },
        ],
      };
    }
  }
}

export function hydrateResumedSession(detail: SessionDetailDto): TranscriptItem[] {
  const items: TranscriptItem[] = [];
  for (const raw of detail.messages_json) {
    if (!raw || typeof raw !== 'object') continue;
    const msg = raw as { role?: string; content?: Array<Record<string, unknown>> };
    const parts = Array.isArray(msg.content) ? msg.content : [];
    const text = parts
      .filter((p) => p.type === 'text' && typeof p.text === 'string')
      .map((p) => String(p.text))
      .join('\n')
      .trim();

    if (msg.role === 'user' && text) {
      items.push({
        kind: 'user',
        id: nextId('usr'),
        text,
        chips: [],
        attachments: [],
      });
    } else if (msg.role === 'assistant') {
      const toolUses = parts.filter((p) => p.type === 'tool_use');
      if (text) {
        items.push({
          kind: 'assistant',
          id: nextId('asst'),
          text,
          thinking: '',
          isStreaming: false,
        });
      }
      if (toolUses.length > 0) {
        items.push({
          kind: 'tool_batch',
          id: nextId('tb'),
          parallel: toolUses.length > 1,
          tools: toolUses.map((tu, idx) => ({
            call_id: String(tu.id ?? `call-${idx}`),
            name: String(tu.name ?? 'tool'),
            args_preview:
              tu.input && typeof tu.input === 'object'
                ? Object.values(tu.input as Record<string, unknown>)
                    .slice(0, 1)
                    .map((v) => String(v))
                    .join('')
                    .slice(0, 80)
                : '',
            read_only: true,
            ok: true,
          })),
        });
      }
    }
  }
  for (const d of detail.diffs) {
    items.push({
      kind: 'diff',
      id: nextId('diff'),
      path: d.path,
      unified_diff: d.unified_diff,
      added: d.added,
      removed: d.removed,
    });
  }
  return items;
}

function reducer(state: AppState, action: Action): AppState {
  switch (action.type) {
    case 'set_theme':
      return { ...state, theme: action.theme };
    case 'set_view':
      return { ...state, activeView: action.view };
    case 'toggle_sidebar':
      return { ...state, sidebarCollapsed: !state.sidebarCollapsed };
    case 'toggle_inspector':
      return { ...state, inspectorOpen: !state.inspectorOpen };
    case 'toggle_expanded_details':
      return { ...state, expandedDetails: !state.expandedDetails };
    case 'toggle_plan':
      return { ...state, planMode: !state.planMode };
    case 'set_busy':
      return {
        ...state,
        isBusy: action.busy,
        spinnerLabel: action.busy
          ? action.label ?? `coder(${shortModelName(state.workspace?.coder_label ?? 'athena')})`
          : '',
        spinnerPhase: 'thinking…',
        turnStartMs: action.busy ? Date.now() : null,
        queuedSteer: action.busy ? state.queuedSteer : null,
      };
    case 'set_btw_pending':
      return {
        ...state,
        btwInFlight: true,
        transcript: [
          ...state.transcript,
          {
            kind: 'btw',
            id: nextId('btw'),
            question: action.question,
            answer: '',
            isPending: true,
          },
        ],
      };
    case 'set_btw_done': {
      const idx = state.transcript.findIndex(
        (it) => it.kind === 'btw' && it.isPending && it.question === action.question,
      );
      const items = [...state.transcript];
      if (idx >= 0) {
        items[idx] = {
          kind: 'btw',
          id: items[idx].id,
          question: action.question,
          answer: action.answer,
          isPending: false,
        };
      } else {
        items.push({
          kind: 'btw',
          id: nextId('btw'),
          question: action.question,
          answer: action.answer,
          isPending: false,
        });
      }
      return { ...state, transcript: items, btwInFlight: false };
    }
    case 'set_btw_failed':
      return {
        ...state,
        btwInFlight: false,
        transcript: [
          ...state.transcript.filter(
            (it) => !(it.kind === 'btw' && it.isPending && it.question === action.question),
          ),
          {
            kind: 'notice',
            id: nextId('btwe'),
            text: `/btw failed: ${action.error}`,
            level: 'error',
          },
        ],
      };
    case 'set_queued_steer':
      return { ...state, queuedSteer: action.message };
    case 'set_workspace':
      return {
        ...state,
        tauriConnected: true,
        workspace: action.workspace,
        activeSessionId: action.workspace.session_id,
        theme: action.workspace.theme,
        deepLink: action.workspace.deep_link,
        transcript: [],
        sessionDiffs: [],
        workflowSteps: [],
        lastTimings: [],
        activeRefs: [],
        sessionUsage: emptyUsage,
        estSavedPct: 0,
        turnVerifiers: [],
        queuedSteer: null,
        error: null,
      };
    case 'set_config':
      return { ...state, config: action.config };
    case 'set_sessions':
      return { ...state, sessions: action.sessions };
    case 'push_user_turn': {
      const mergedRefs = [...state.activeRefs];
      for (const c of action.chips) {
        if (!mergedRefs.some((r) => r.label === c.label)) {
          mergedRefs.push(c);
        }
      }
      return {
        ...state,
        turnVerifiers: [],
        activeRefs: mergedRefs,
        transcript: [
          ...sealStreamingAssistant(state.transcript),
          {
            kind: 'user',
            id: nextId('usr'),
            text: action.text,
            chips: action.chips,
            attachments: action.attachments,
          },
        ],
      };
    }
    case 'push_notice':
      return {
        ...state,
        transcript: [
          ...sealStreamingAssistant(state.transcript),
          { kind: 'notice', id: nextId('nt'), text: action.text, level: action.level },
        ],
      };
    case 'apply_event':
      return applyAgentEvent(state, action.event);
    case 'hydrate_session':
      return {
        ...state,
        activeView: 'workspace',
        activeSessionId: action.detail.summary.id,
        sessionUsage: action.detail.summary.usage,
        sessionDiffs: action.detail.diffs,
        transcript: hydrateResumedSession(action.detail),
        error: null,
      };
    case 'clear_transcript':
      return {
        ...state,
        transcript: [],
        sessionDiffs: [],
        workflowSteps: [],
        lastTimings: [],
        activeRefs: [],
        sessionUsage: emptyUsage,
        estSavedPct: 0,
        turnVerifiers: [],
        queuedSteer: null,
        error: null,
      };
    case 'set_hitl':
      return { ...state, pendingHitl: action.hitl };
    case 'set_keychain':
      return { ...state, keychainStatus: action.status };
    case 'set_toast':
      return { ...state, toast: action.toast };
    case 'set_error':
      return { ...state, error: action.error };
  }
}

export function applyCustomThemeColors(colors?: CustomColors | null): void {
  const root = document.documentElement;
  if (!colors) return;
  if (colors.accent) {
    root.style.setProperty('--accent', colors.accent);
    root.style.setProperty('--border-focus', colors.accent);
  }
  if (colors.cream) root.style.setProperty('--fg-primary', colors.cream);
  if (colors.bg) root.style.setProperty('--bg-canvas', colors.bg);
  if (colors.surface) root.style.setProperty('--bg-surface', colors.surface);
}

interface AppStoreContextValue {
  state: AppState;
  dispatch: React.Dispatch<Action>;
  client: IpcClient;
}

const AppStoreContext = createContext<AppStoreContextValue | null>(null);

export interface AppStoreProviderProps {
  children: React.ReactNode;
  ipcClient?: IpcClient;
  subscribeHitl?: (handler: (event: HitlRequestEvent) => void) => Promise<() => void>;
  initialWorkspaceOverride?: WorkspaceInfo;
}

export function AppStoreProvider({
  children,
  ipcClient,
  subscribeHitl,
  initialWorkspaceOverride,
}: AppStoreProviderProps) {
  const client = ipcClient ?? ipc;
  const [state, dispatch] = useReducer(reducer, {
    ...initialState,
    workspace: initialWorkspaceOverride ?? null,
    activeSessionId: initialWorkspaceOverride?.session_id ?? null,
    tauriConnected: Boolean(initialWorkspaceOverride),
  });

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', state.theme);
  }, [state.theme]);

  useEffect(() => {
    if (!state.toast) return;
    const t = setTimeout(() => dispatch({ type: 'set_toast', toast: null }), 3200);
    return () => clearTimeout(t);
  }, [state.toast]);

  useEffect(() => {
    const shouldBootstrap = Boolean(ipcClient) || isTauriRuntime();
    if (!shouldBootstrap) return;
    let active = true;
    let unlisten: (() => void) | undefined;

    (async () => {
      try {
        const [ws, sessions, keychain] = await Promise.all([
          client.getWorkspaceInfo(),
          client.listSessions(50),
          client.keychainStatus(),
        ]);
        if (!active) return;
        dispatch({ type: 'set_workspace', workspace: ws });
        applyCustomThemeColors(ws.custom_colors);
        dispatch({ type: 'set_sessions', sessions });
        dispatch({ type: 'set_keychain', status: keychain });
        const sub = subscribeHitl ?? onHitlRequest;
        unlisten = await sub((ev) => {
          dispatch({ type: 'set_hitl', hitl: ev });
        });
      } catch (err) {
        if (active) {
          dispatch({ type: 'set_error', error: String(err) });
        }
      }
    })();

    return () => {
      active = false;
      unlisten?.();
    };
  }, [client, ipcClient, subscribeHitl]);

  return (
    <AppStoreContext.Provider value={{ state, dispatch, client }}>
      {children}
    </AppStoreContext.Provider>
  );
}

export function useAppStore(): AppStoreContextValue {
  const ctx = useContext(AppStoreContext);
  if (!ctx) {
    throw new Error('useAppStore must be used inside AppStoreProvider');
  }
  return ctx;
}
