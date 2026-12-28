export type ThemeId = 'odyssey-light' | 'odyssey-dark';
export type ViewId = 'workspace' | 'monitor' | 'extensions' | 'settings';

export type BackendKind = 'local' | 'git_worktree';

export type ModelRole = 'scout' | 'coder' | 'escalate' | 'verify' | 'vision' | 'btw';

export type GraphNode = 'triage' | 'scout' | 'code' | 'verify' | 'repair' | 'escalate' | 'done';

export type BudgetKind = 'step_limit' | 'cost_limit';

export type RunStatus =
  | 'succeeded'
  | 'budget_exceeded'
  | 'limit_reached'
  | 'max_cycles_exceeded'
  | 'cancelled'
  | 'failed';

export type RiskTier = 'tier0' | 'tier1' | 'tier2';

export type SkillRiskLevel = 'low' | 'medium' | 'high';

export type SwarmWorkerStatus = 'running' | 'succeeded' | 'failed' | 'cancelled';

export interface ToolCallSummary {
  call_id: string;
  name: string;
  args_preview: string;
  read_only: boolean;
}

export interface TokenUsage {
  input: number;
  output: number;
  cache_read: number;
  cache_write: number;
  cost_usd: number;
}

export interface SessionUsage {
  total: TokenUsage;
  baseline_cost_usd: number;
  by_role: Array<[ModelRole, TokenUsage]>;
}

export interface SessionSummary {
  id: string;
  workspace: string;
  backend: BackendKind;
  task: string;
  status: RunStatus | null;
  snapshot_id: string | null;
  usage: SessionUsage;
  created_at: string;
  updated_at: string;
}

export type AgentEvent =
  | { type: 'session_started'; session_id: string; workspace: string; backend: BackendKind }
  | { type: 'graph_node_entered'; node: GraphNode; role: ModelRole; model: string }
  | { type: 'token_delta'; role: ModelRole; text: string; is_thinking: boolean }
  | { type: 'tool_batch_started'; calls: ToolCallSummary[]; parallel: boolean }
  | {
      type: 'tool_completed';
      call_id: string;
      name: string;
      duration_ms: number;
      truncated_chars: number;
      ok: boolean;
      summary: string;
    }
  | {
      type: 'diff_proposed';
      path: string;
      unified_diff: string;
      added: number;
      removed: number;
    }
  | {
      type: 'verifier_finished';
      command: string;
      passed: boolean;
      error_signature: string | null;
      minified_output: string;
    }
  | { type: 'escalation_triggered'; reason: string; from_role: ModelRole; to_role: ModelRole }
  | {
      type: 'provider_retry';
      role: ModelRole;
      model: string;
      status: number | null;
      delay_ms: number;
      attempt: number;
      max_attempts: number;
      reason: string;
    }
  | {
      type: 'step_timing';
      role: ModelRole;
      model: string;
      ttft_ms: number;
      total_ms: number;
      input_tokens: number;
      output_tokens: number;
      cached_tokens: number;
    }
  | { type: 'usage_updated'; usage: SessionUsage; est_saved_pct: number }
  | {
      type: 'context_compacted';
      before_tokens: number;
      after_tokens: number;
      checkpoint_path: string;
    }
  | { type: 'user_steered'; message: string }
  | { type: 'btw_answered'; question: string; answer: string; usage: TokenUsage }
  | { type: 'budget_reached'; kind: BudgetKind; current: string; limit: string }
  | { type: 'swarm_started'; topology: string; worker_ids: string[] }
  | {
      type: 'swarm_worker_updated';
      worker_id: string;
      label: string;
      status: SwarmWorkerStatus;
      step: number;
      max_steps: number;
      tokens: number;
      cost_usd: number;
      elapsed_ms: number;
    }
  | { type: 'swarm_merged'; conflicts: string[]; passed: boolean; summary: string }
  | {
      type: 'tool_groups_loaded';
      groups: string[];
      tool_count: number;
      schema_tokens_added: number;
    }
  | {
      type: 'run_completed';
      status: RunStatus;
      summary: string;
      active_duration_ms?: number;
    };

export interface LineRange {
  start: number;
  end: number;
}

export type ContextRef =
  | { type: 'file'; path: string; line_range?: LineRange }
  | { type: 'folder'; path: string }
  | { type: 'symbol'; path: string; name: string }
  | { type: 'git_diff'; staged: boolean }
  | { type: 'git_log'; count: number }
  | { type: 'last_verifier_errors' };

export interface AttachmentInput {
  path?: string;
  name?: string;
  mime_type?: string;
  base64_data?: string;
}

export interface ResolvedAttachment {
  id: string;
  name: string;
  mime_type: string;
  width?: number;
  height?: number;
  preview_data_url?: string;
  kind: 'image' | 'pdf' | 'text';
  path: string;
}

export interface WorkspaceInfo {
  root: string;
  name: string;
  git_branch: string | null;
  session_id: string;
  coder_label: string;
  baseline_model: string;
  lazy_loading: boolean;
  tools_summary: string;
  theme: ThemeId;
  custom_colors: CustomColors;
  missing_api_key: string | null;
  deep_link: string | null;
}

export interface CustomColors {
  accent?: string | null;
  cream?: string | null;
  bg?: string | null;
  surface?: string | null;
}

export interface WorkspaceIndexItem {
  kind: 'file' | 'folder' | 'symbol' | 'special';
  label: string;
  insert_text: string;
  detail: string;
  est_tokens: number;
  context_ref: ContextRef;
}

export interface PermissionRequestDto {
  tool_name: string;
  tier: RiskTier;
  action_summary: string;
  session_pattern: string | null;
  detail: string | null;
}

export interface SkillScanFindingDto {
  rule: string;
  severity: SkillRiskLevel;
  detail: string;
  file?: string;
}

export interface SkillTrustCardDto {
  id: string;
  name: string;
  source_repo: string;
  skill_path: string;
  commit_sha: string;
  trusted: boolean;
  risk_level: SkillRiskLevel;
  bundled_files: string[];
  has_scripts: boolean;
  findings: SkillScanFindingDto[];
}

export interface ExtensionTrustCardDto {
  id: string;
  name: string;
  version: string;
  description: string;
  source: string;
  format: string;
  commit_sha: string | null;
  trusted: boolean;
  permissions: {
    filesystem: string[];
    network: string[];
    env: string[];
  };
  components_summary: string[];
  est_context_tokens: number;
  risk_level: SkillRiskLevel;
  findings: SkillScanFindingDto[];
}

export interface UserQuestionDto {
  question: string;
  options: string[];
  allow_freeform: boolean;
}

export type HitlRequestEvent =
  | { type: 'permission'; request_id: string; req: PermissionRequestDto }
  | { type: 'skill_install'; request_id: string; card: SkillTrustCardDto }
  | { type: 'extension_install'; request_id: string; card: ExtensionTrustCardDto }
  | { type: 'ask_user'; request_id: string; req: UserQuestionDto }
  | { type: 'review_plan'; request_id: string; plan_md: string; plan_path: string }
  | { type: 'continue_budget'; request_id: string; kind: BudgetKind; current: string; limit: string };

export type HitlResponsePayload =
  | { type: 'permission'; decision: 'allow_once' | 'deny' }
  | { type: 'permission_session'; pattern: string }
  | { type: 'permission_deny_reason'; reason: string }
  | { type: 'ask_user'; selected_index: number | null; text: string }
  | { type: 'review_plan'; decision: 'approve' | 'edit_in_editor' | 'cancel' }
  | { type: 'review_plan_revise'; feedback: string }
  | { type: 'continue_budget'; proceed: boolean };

export interface TurnResultDto {
  session_id: string;
  status: RunStatus;
  summary: string;
  usage: SessionUsage;
  snapshot_id: string | null;
  active_duration_ms: number;
  hitl_wait_ms: number;
}

export interface BtwResultDto {
  answer: string;
  usage: TokenUsage;
  role: ModelRole;
}

export interface RoutingStatRowDto {
  language: string;
  model: string;
  runs: number;
  pass_rate: number;
  avg_cost_usd: number;
  avg_duration_ms: number;
  avg_repair_cycles: number;
  cache_hit_pct: number;
}

export interface BlobSummary {
  id: string;
  size_bytes: number;
  preview: string;
}

export interface TelemetrySnapshot {
  session_usage: SessionUsage;
  routing_stats: RoutingStatRowDto[];
  recommendations: string[];
  enabled_tool_groups: string[];
  active_tokens_est: number;
  compaction_max_tokens: number;
}

export interface SandboxSummary {
  id: string;
  path: string;
  branch: string;
  base_commit: string;
}

export interface LspServerStatusDto {
  language: string;
  command: string;
  pid: number | null;
  open_files: number;
  status: string;
  idle_secs: number;
}

export interface LessonEntryDto {
  id: string;
  scope: 'project' | 'global';
  triggers: string[];
  rule: string;
  evidence: string;
  confidence: number;
  times_applied: number;
  last_used?: string | null;
}

export interface ExtensionOrSkillCard {
  id: string;
  name: string;
  kind: 'extension' | 'skill';
  format: string;
  scope: 'project' | 'global';
  description: string;
  enabled: boolean;
  source: string;
  commit_sha: string | null;
  est_context_tokens: number;
}

export interface KeychainKeyStatus {
  env_var: string;
  label: string;
  configured: boolean;
  source: 'keychain' | 'dotenv' | 'env' | 'none';
  last4: string | null;
}

export interface ConfigPayload {
  toml: string;
  path: string;
  theme: string;
  custom_colors: CustomColors;
  config_json: Record<string, unknown>;
}

export interface ModelValidationResult {
  ok: boolean;
  role: string;
  model: string;
  latency_ms: number;
  message: string;
}

export interface SessionDetailDto {
  summary: SessionSummary;
  message_count: number;
  active_tokens_est: number;
  messages_json: unknown[];
  diffs: Array<{ path: string; unified_diff: string; added: number; removed: number }>;
}
