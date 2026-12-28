import { useCallback, useEffect, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { AlertTriangle, ExternalLink, HelpCircle, ShieldAlert, ShieldCheck } from 'lucide-react';
import type { HitlRequestEvent, HitlResponsePayload } from '../../lib/types';
import { useAppStore } from '../../store/appStore';

export function HitlDock() {
  const { state, dispatch, client } = useAppStore();
  const pending = state.pendingHitl;

  const [reasonMode, setReasonMode] = useState(false);
  const [reasonText, setReasonText] = useState('');
  const [reviseMode, setReviseMode] = useState(false);
  const [reviseText, setReviseText] = useState('');
  const [askText, setAskText] = useState('');

  useEffect(() => {
    setReasonMode(false);
    setReasonText('');
    setReviseMode(false);
    setReviseText('');
    setAskText('');
  }, [pending?.request_id]);

  const sendResponse = useCallback(
    async (payload: HitlResponsePayload) => {
      if (!pending) return;
      const reqId = pending.request_id;
      dispatch({ type: 'set_hitl', hitl: null });
      try {
        await client.respondHitl(reqId, payload);
      } catch (err) {
        dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
      }
    },
    [client, dispatch, pending],
  );

  // Keyboard accelerators (Y/A/N/E) when focus is outside input controls.
  useEffect(() => {
    if (!pending) return;
    if (
      pending.type !== 'permission' &&
      pending.type !== 'skill_install' &&
      pending.type !== 'extension_install' &&
      pending.type !== 'continue_budget'
    ) {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const tag = target?.tagName.toLowerCase();
      if (tag === 'input' || tag === 'textarea' || target?.isContentEditable) return;
      if (e.metaKey || e.ctrlKey || e.altKey) return;

      const k = e.key.toLowerCase();
      if (pending.type === 'continue_budget') {
        if (k === 'y') {
          e.preventDefault();
          void sendResponse({ type: 'continue_budget', proceed: true });
        } else if (k === 'n') {
          e.preventDefault();
          void sendResponse({ type: 'continue_budget', proceed: false });
        }
        return;
      }
      if (k === 'y') {
        e.preventDefault();
        void sendResponse({ type: 'permission', decision: 'allow_once' });
      } else if (k === 'n') {
        e.preventDefault();
        void sendResponse({ type: 'permission', decision: 'deny' });
      } else if (k === 'a' && pending.type === 'permission' && pending.req.session_pattern) {
        e.preventDefault();
        void sendResponse({ type: 'permission_session', pattern: pending.req.session_pattern });
      } else if (k === 'e') {
        e.preventDefault();
        setReasonMode(true);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [pending, sendResponse]);

  if (!pending) return null;

  return (
    <div className="mx-auto w-full max-w-[780px] px-6 pb-2">
      <div
        role="region"
        aria-label="Action required"
        className="rounded-[10px] border p-3.5 shadow-sm"
        style={{
          backgroundColor: 'var(--bg-elevated)',
          borderColor: accentBorderFor(pending),
        }}
      >
        {pending.type === 'permission' && (
          <PermissionCard
            pending={pending}
            reasonMode={reasonMode}
            reasonText={reasonText}
            onToggleReason={() => setReasonMode((v) => !v)}
            onChangeReason={setReasonText}
            onRespond={sendResponse}
          />
        )}

        {(pending.type === 'skill_install' || pending.type === 'extension_install') && (
          <TrustCard pending={pending} onRespond={sendResponse} />
        )}

        {pending.type === 'ask_user' && (
          <AskUserCard
            pending={pending}
            askText={askText}
            onChangeAskText={setAskText}
            onRespond={sendResponse}
          />
        )}

        {pending.type === 'review_plan' && (
          <PlanReviewCard
            pending={pending}
            reviseMode={reviseMode}
            reviseText={reviseText}
            onToggleRevise={() => setReviseMode((v) => !v)}
            onChangeRevise={setReviseText}
            onOpenInEditor={async () => {
              try {
                await client.openInEditor(pending.plan_path);
              } catch (err) {
                dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
              }
            }}
            onRespond={sendResponse}
          />
        )}

        {pending.type === 'continue_budget' && (
          <div>
            <div className="mb-1.5 flex items-center gap-2 text-xs font-semibold" style={{ color: 'var(--warn)' }}>
              <AlertTriangle size={14} strokeWidth={1.7} />
              <span>
                {pending.kind === 'step_limit' ? 'Step limit reached' : 'Cost budget reached'}
              </span>
            </div>
            <div className="mb-3 font-mono text-xs" style={{ color: 'var(--fg-secondary)' }}>
              Current: {pending.current} / Limit: {pending.limit}
            </div>
            <div className="flex flex-wrap gap-2">
              <HitlBtn
                variant="primary"
                label="[Y] Continue"
                onClick={() => void sendResponse({ type: 'continue_budget', proceed: true })}
              />
              <HitlBtn
                variant="neutral"
                label="[N] Stop & Summarize"
                onClick={() => void sendResponse({ type: 'continue_budget', proceed: false })}
              />
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

function accentBorderFor(ev: HitlRequestEvent): string {
  if (ev.type === 'permission') {
    return ev.req.tier === 'tier2' ? 'var(--err)' : 'var(--warn)';
  }
  if (ev.type === 'skill_install' || ev.type === 'extension_install') {
    return ev.card.risk_level === 'high' ? 'var(--err)' : 'var(--warn)';
  }
  if (ev.type === 'continue_budget') return 'var(--warn)';
  return 'var(--accent)';
}

function PermissionCard({
  pending,
  reasonMode,
  reasonText,
  onToggleReason,
  onChangeReason,
  onRespond,
}: {
  pending: Extract<HitlRequestEvent, { type: 'permission' }>;
  reasonMode: boolean;
  reasonText: string;
  onToggleReason: () => void;
  onChangeReason: (s: string) => void;
  onRespond: (p: HitlResponsePayload) => Promise<void>;
}) {
  const isT2 = pending.req.tier === 'tier2';
  return (
    <div>
      <div className="mb-1.5 flex items-center gap-2">
        <span
          className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase"
          style={{
            backgroundColor: isT2 ? 'var(--err-bg)' : 'var(--warn-bg)',
            color: isT2 ? 'var(--err)' : 'var(--warn)',
          }}
        >
          {isT2 ? 'TIER 2' : 'TIER 1'}
        </span>
        <span className="font-mono text-xs font-semibold" style={{ color: 'var(--fg-primary)' }}>
          {pending.req.tool_name}
        </span>
      </div>
      <div
        className="mb-2 rounded-md border px-2.5 py-1.5 font-mono text-xs"
        style={{
          backgroundColor: 'var(--bg-surface)',
          borderColor: 'var(--border-subtle)',
          color: 'var(--fg-primary)',
        }}
      >
        {pending.req.action_summary}
      </div>
      {pending.req.detail && (
        <div className="mb-2.5 text-xs" style={{ color: 'var(--fg-muted)' }}>
          {pending.req.detail}
        </div>
      )}

      {reasonMode ? (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void onRespond({
              type: 'permission_deny_reason',
              reason: reasonText.trim() || 'Denied by user',
            });
          }}
          className="flex gap-2"
        >
          <input
            type="text"
            autoFocus
            value={reasonText}
            onChange={(e) => onChangeReason(e.target.value)}
            placeholder="Explain why this action should be denied…"
            className="flex-1 rounded-md border px-2.5 py-1.5 text-xs outline-none"
            style={{
              backgroundColor: 'var(--bg-surface)',
              borderColor: 'var(--border-focus)',
              color: 'var(--fg-primary)',
            }}
          />
          <HitlBtn variant="danger" label="Deny" type="submit" />
          <HitlBtn variant="neutral" label="Cancel" onClick={onToggleReason} />
        </form>
      ) : (
        <div className="flex flex-wrap gap-2">
          <HitlBtn
            variant="primary"
            label="[Y] Allow once"
            onClick={() => void onRespond({ type: 'permission', decision: 'allow_once' })}
          />
          {pending.req.session_pattern && (
            <HitlBtn
              variant="soft"
              label="[A] Allow session"
              onClick={() =>
                void onRespond({
                  type: 'permission_session',
                  pattern: pending.req.session_pattern!,
                })
              }
            />
          )}
          <HitlBtn
            variant="danger"
            label="[N] Deny"
            onClick={() => void onRespond({ type: 'permission', decision: 'deny' })}
          />
          <HitlBtn variant="neutral" label="[E] Deny & explain" onClick={onToggleReason} />
        </div>
      )}
    </div>
  );
}

function TrustCard({
  pending,
  onRespond,
}: {
  pending: Extract<HitlRequestEvent, { type: 'skill_install' | 'extension_install' }>;
  onRespond: (p: HitlResponsePayload) => Promise<void>;
}) {
  const isHigh = pending.card.risk_level === 'high';
  const sha =
    pending.type === 'skill_install'
      ? pending.card.commit_sha.slice(0, 8)
      : pending.card.commit_sha?.slice(0, 8) ?? 'local';
  const source =
    pending.type === 'skill_install' ? pending.card.source_repo : pending.card.source;

  return (
    <div>
      <div className="mb-1.5 flex items-center gap-2">
        {isHigh ? (
          <ShieldAlert size={14} style={{ color: 'var(--err)' }} />
        ) : (
          <ShieldCheck size={14} style={{ color: 'var(--warn)' }} />
        )}
        <span className="text-xs font-semibold">{pending.card.name}</span>
        <span
          className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase"
          style={{
            backgroundColor: isHigh ? 'var(--err-bg)' : 'var(--warn-bg)',
            color: isHigh ? 'var(--err)' : 'var(--warn)',
          }}
        >
          {pending.card.risk_level} risk
        </span>
      </div>
      <div className="mb-2 font-mono text-[11px]" style={{ color: 'var(--fg-muted)' }}>
        {source} @ {sha}
      </div>
      {pending.type === 'extension_install' && (
        <div className="mb-2 flex flex-wrap gap-1.5 font-mono text-[10.5px]" style={{ color: 'var(--fg-secondary)' }}>
          {pending.card.permissions.filesystem.length > 0 && (
            <span>fs: {pending.card.permissions.filesystem.join(', ')}</span>
          )}
          {pending.card.permissions.network.length > 0 && (
            <span>net: {pending.card.permissions.network.join(', ')}</span>
          )}
          {pending.card.permissions.env.length > 0 && (
            <span>env: {pending.card.permissions.env.join(', ')}</span>
          )}
        </div>
      )}
      {pending.card.findings.length > 0 && (
        <div className="mb-2.5 space-y-1">
          {pending.card.findings.slice(0, 4).map((f, i) => (
            <div key={i} className="font-mono text-[11px]" style={{ color: 'var(--err)' }}>
              ! [{f.rule}] {f.detail}
            </div>
          ))}
        </div>
      )}
      <div className="flex flex-wrap gap-2">
        <HitlBtn
          variant="primary"
          label="Approve & Install"
          onClick={() => void onRespond({ type: 'permission', decision: 'allow_once' })}
        />
        <HitlBtn
          variant="danger"
          label="Reject"
          onClick={() => void onRespond({ type: 'permission', decision: 'deny' })}
        />
      </div>
    </div>
  );
}

function AskUserCard({
  pending,
  askText,
  onChangeAskText,
  onRespond,
}: {
  pending: Extract<HitlRequestEvent, { type: 'ask_user' }>;
  askText: string;
  onChangeAskText: (s: string) => void;
  onRespond: (p: HitlResponsePayload) => Promise<void>;
}) {
  return (
    <div>
      <div className="mb-2 flex items-center gap-2 text-xs font-semibold" style={{ color: 'var(--accent)' }}>
        <HelpCircle size={14} strokeWidth={1.7} />
        <span>Question from Athena</span>
      </div>
      <div className="mb-2.5 text-sm font-medium">{pending.req.question}</div>
      {pending.req.options.length > 0 && (
        <div className="mb-2.5 flex flex-wrap gap-2">
          {pending.req.options.map((opt, idx) => (
            <HitlBtn
              key={opt}
              variant="soft"
              label={opt}
              onClick={() =>
                void onRespond({ type: 'ask_user', selected_index: idx, text: opt })
              }
            />
          ))}
        </div>
      )}
      {pending.req.allow_freeform && (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!askText.trim()) return;
            void onRespond({ type: 'ask_user', selected_index: null, text: askText.trim() });
          }}
          className="flex gap-2"
        >
          <input
            type="text"
            value={askText}
            onChange={(e) => onChangeAskText(e.target.value)}
            placeholder="Other…"
            className="flex-1 rounded-md border px-2.5 py-1.5 text-xs outline-none"
            style={{
              backgroundColor: 'var(--bg-surface)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-primary)',
            }}
          />
          <HitlBtn variant="primary" label="Send" type="submit" />
        </form>
      )}
    </div>
  );
}

function PlanReviewCard({
  pending,
  reviseMode,
  reviseText,
  onToggleRevise,
  onChangeRevise,
  onOpenInEditor,
  onRespond,
}: {
  pending: Extract<HitlRequestEvent, { type: 'review_plan' }>;
  reviseMode: boolean;
  reviseText: string;
  onToggleRevise: () => void;
  onChangeRevise: (s: string) => void;
  onOpenInEditor: () => Promise<void>;
  onRespond: (p: HitlResponsePayload) => Promise<void>;
}) {
  return (
    <div>
      <div className="mb-2 flex items-center justify-between text-xs font-semibold" style={{ color: 'var(--accent)' }}>
        <span>Plan Review</span>
        <span className="font-mono text-[10.5px] font-normal" style={{ color: 'var(--fg-muted)' }}>
          {pending.plan_path}
        </span>
      </div>
      <div
        className="mb-3 max-h-48 overflow-y-auto rounded-md border p-3 text-xs leading-relaxed"
        style={{
          backgroundColor: 'var(--bg-surface)',
          borderColor: 'var(--border-subtle)',
        }}
      >
        <ReactMarkdown remarkPlugins={[remarkGfm]}>{pending.plan_md}</ReactMarkdown>
      </div>
      {reviseMode ? (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void onRespond({
              type: 'review_plan_revise',
              feedback: reviseText.trim() || 'Please revise.',
            });
          }}
          className="flex gap-2"
        >
          <input
            type="text"
            autoFocus
            value={reviseText}
            onChange={(e) => onChangeRevise(e.target.value)}
            placeholder="Describe requested changes to the plan…"
            className="flex-1 rounded-md border px-2.5 py-1.5 text-xs outline-none"
            style={{
              backgroundColor: 'var(--bg-surface)',
              borderColor: 'var(--border-focus)',
              color: 'var(--fg-primary)',
            }}
          />
          <HitlBtn variant="primary" label="Send Revision" type="submit" />
          <HitlBtn variant="neutral" label="Cancel" onClick={onToggleRevise} />
        </form>
      ) : (
        <div className="flex flex-wrap gap-2">
          <HitlBtn
            variant="primary"
            label="Approve & Execute"
            onClick={() => void onRespond({ type: 'review_plan', decision: 'approve' })}
          />
          <HitlBtn variant="soft" label="Revise" onClick={onToggleRevise} />
          <button
            type="button"
            onClick={() => void onOpenInEditor()}
            className="athena-transition flex items-center gap-1 rounded-md border px-2.5 py-1 text-xs font-medium hover:opacity-90"
            style={{
              backgroundColor: 'var(--bg-surface)',
              borderColor: 'var(--border-subtle)',
              color: 'var(--fg-secondary)',
            }}
          >
            <ExternalLink size={11} />
            Open in Editor
          </button>
          <HitlBtn
            variant="danger"
            label="Cancel"
            onClick={() => void onRespond({ type: 'review_plan', decision: 'cancel' })}
          />
        </div>
      )}
    </div>
  );
}

function HitlBtn({
  variant,
  label,
  onClick,
  type = 'button',
}: {
  variant: 'primary' | 'soft' | 'danger' | 'neutral';
  label: string;
  onClick?: () => void;
  type?: 'button' | 'submit';
}) {
  const styles: Record<typeof variant, React.CSSProperties> = {
    primary: {
      backgroundColor: 'var(--accent)',
      color: 'var(--accent-fg)',
      borderColor: 'var(--accent)',
    },
    soft: {
      backgroundColor: 'var(--accent-soft)',
      color: 'var(--accent)',
      borderColor: 'transparent',
    },
    danger: {
      backgroundColor: 'var(--err-bg)',
      color: 'var(--err)',
      borderColor: 'var(--err)',
    },
    neutral: {
      backgroundColor: 'var(--bg-surface)',
      color: 'var(--fg-secondary)',
      borderColor: 'var(--border-subtle)',
    },
  };
  return (
    <button
      type={type}
      onClick={onClick}
      className="athena-transition rounded-md border px-2.5 py-1 text-xs font-medium hover:opacity-90"
      style={styles[variant]}
    >
      {label}
    </button>
  );
}
