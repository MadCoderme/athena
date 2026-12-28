import { Channel, invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';

import type {
  AgentEvent,
  AttachmentInput,
  BlobSummary,
  BtwResultDto,
  ConfigPayload,
  ContextRef,
  ExtensionOrSkillCard,
  ExtensionTrustCardDto,
  HitlRequestEvent,
  HitlResponsePayload,
  KeychainKeyStatus,
  LessonEntryDto,
  LspServerStatusDto,
  ModelValidationResult,
  ResolvedAttachment,
  SandboxSummary,
  SessionDetailDto,
  SessionSummary,
  TelemetrySnapshot,
  TurnResultDto,
  WorkspaceIndexItem,
  WorkspaceInfo,
} from './types';

export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export async function pickWorkspaceFolder(): Promise<string | null> {
  if (!isTauriRuntime()) return null;
  const selected = await open({ directory: true, multiple: false, title: 'Open Workspace' });
  return typeof selected === 'string' ? selected : null;
}

export async function onHitlRequest(
  handler: (event: HitlRequestEvent) => void,
): Promise<UnlistenFn> {
  if (!isTauriRuntime()) return () => {};
  return listen<HitlRequestEvent>('athena://hitl-request', (ev) => handler(ev.payload));
}

export const ipc = {
  // --- session ---
  getWorkspaceInfo: () => invoke<WorkspaceInfo>('get_workspace_info'),
  setWorkspace: (path: string) => invoke<WorkspaceInfo>('set_workspace', { path }),
  startTurn: (
    params: {
      prompt: string;
      references: ContextRef[];
      attachments: AttachmentInput[];
      planMode: boolean;
    },
    onEvent: (event: AgentEvent) => void,
  ) => {
    const channel = new Channel<AgentEvent>();
    channel.onmessage = onEvent;
    return invoke<TurnResultDto>('start_turn', {
      prompt: params.prompt,
      references: params.references,
      attachments: params.attachments,
      planMode: params.planMode,
      onEvent: channel,
    });
  },
  steerTurn: (message: string, hard: boolean) =>
    invoke<boolean>('steer_turn', { message, hard }),
  cancelTurn: () => invoke<void>('cancel_turn'),
  runBtw: (question: string) => invoke<BtwResultDto>('run_btw', { question }),
  respondHitl: (requestId: string, response: HitlResponsePayload) =>
    invoke<void>('respond_hitl', { requestId, response }),
  listSessions: (limit = 50) => invoke<SessionSummary[]>('list_sessions', { limit }),
  resumeSession: (sessionId: string) => invoke<SessionDetailDto>('resume_session', { sessionId }),
  newSession: () => invoke<WorkspaceInfo>('new_session'),
  compactSession: () => invoke<{ before_tokens: number; after_tokens: number; checkpoint_path: string }>('compact_session'),
  exportSession: (targetPath?: string) => invoke<string>('export_session', { targetPath: targetPath ?? null }),
  rollbackSession: () => invoke<string>('rollback_session'),

  // --- context ---
  workspaceIndex: (query?: string) =>
    invoke<WorkspaceIndexItem[]>('workspace_index', { query: query ?? null }),
  resolveAttachments: (inputs: AttachmentInput[]) =>
    invoke<ResolvedAttachment[]>('resolve_attachments', { inputs }),

  // --- monitor ---
  getTelemetry: () => invoke<TelemetrySnapshot>('get_telemetry'),
  listSandboxes: () => invoke<SandboxSummary[]>('list_sandboxes'),
  sandboxDiff: (id: string) => invoke<string>('sandbox_diff', { id }),
  promoteSandbox: (id: string) => invoke<string>('promote_sandbox', { id }),
  discardSandbox: (id: string) => invoke<void>('discard_sandbox', { id }),
  lspStatus: () => invoke<LspServerStatusDto[]>('lsp_status'),
  lspRestart: () => invoke<void>('lsp_restart'),
  listMemoryLessons: () => invoke<LessonEntryDto[]>('list_memory_lessons'),
  addMemoryLesson: (rule: string, triggers: string[], evidence: string) =>
    invoke<LessonEntryDto>('add_memory_lesson', { rule, triggers, evidence }),
  deleteMemoryLesson: (id: string) => invoke<boolean>('delete_memory_lesson', { id }),
  promoteMemoryLesson: (id: string) => invoke<boolean>('promote_memory_lesson', { id }),
  listSessionBlobs: () => invoke<BlobSummary[]>('list_session_blobs'),
  readSessionBlob: (id: string) => invoke<string>('read_session_blob', { id }),

  // --- extensions ---
  listExtensionsAndSkills: () =>
    invoke<ExtensionOrSkillCard[]>('list_extensions_and_skills'),
  stageExtension: (source: string) =>
    invoke<ExtensionTrustCardDto>('stage_extension', { source }),
  installExtension: (source: string, scope: 'project' | 'global' = 'project') =>
    invoke<string>('install_extension', { source, scope }),
  toggleExtension: (id: string, enabled: boolean) =>
    invoke<boolean>('toggle_extension', { id, enabled }),
  removeExtensionOrSkill: (id: string, kind: 'extension' | 'skill') =>
    invoke<boolean>('remove_extension_or_skill', { id, kind }),
  openInEditor: (path: string, line?: number) =>
    invoke<string>('open_in_editor', { path, line: line ?? null }),

  // --- config & OS keychain ---
  readConfig: () => invoke<ConfigPayload>('read_config'),
  writeConfig: (toml: string) => invoke<ConfigPayload>('write_config', { toml }),
  writeConfigJson: (config: Record<string, unknown>) =>
    invoke<ConfigPayload>('write_config_json', { config }),
  keychainStatus: () => invoke<KeychainKeyStatus[]>('keychain_status'),
  keychainSet: (envVar: string, value: string) =>
    invoke<KeychainKeyStatus>('keychain_set', { envVar, value }),
  keychainDelete: (envVar: string) =>
    invoke<KeychainKeyStatus>('keychain_delete', { envVar }),
  validateModel: (role: string) =>
    invoke<ModelValidationResult>('validate_model', { role }),
};
