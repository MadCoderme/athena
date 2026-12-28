import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowUp,
  AtSign,
  CornerDownRight,
  FileText,
  Folder,
  Hash,
  Loader2,
  Paperclip,
  Square,
  X,
} from 'lucide-react';
import { formatTokens } from '../../lib/format';
import type {
  AttachmentInput,
  ContextRef,
  ResolvedAttachment,
  WorkspaceIndexItem,
} from '../../lib/types';
import { useAppStore } from '../../store/appStore';
import { SwarmStrip } from './SwarmStrip';

const SLASH_COMMANDS = [
  { cmd: '/plan', desc: 'Toggle plan-review mode before edits' },
  { cmd: '/steer ', desc: 'Queue mid-run guidance for next step' },
  { cmd: '/steer! ', desc: 'Interrupt active step & redirect now' },
  { cmd: '/btw ', desc: 'Ask ephemeral side-question (no context pollution)' },
  { cmd: '/compact', desc: 'Compact older turns into checkpoint.md' },
  { cmd: '/undo', desc: 'Roll back latest workspace snapshot' },
  { cmd: '/export', desc: 'Export conversation transcript to Markdown' },
  { cmd: '/clear', desc: 'Start a fresh session' },
  { cmd: '/reload', desc: 'Reload athena.toml from disk' },
];

export interface ComposerProps {
  externalPrompt?: string | null;
  onExternalPromptConsumed?: () => void;
}

export function Composer({ externalPrompt, onExternalPromptConsumed }: ComposerProps) {
  const { state, dispatch, client } = useAppStore();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const [text, setText] = useState('');
  const [chips, setChips] = useState<WorkspaceIndexItem[]>([]);
  const [attachments, setAttachments] = useState<
    Array<{ input: AttachmentInput; resolved: ResolvedAttachment }>
  >([]);
  const [isDragging, setIsDragging] = useState(false);
  const [elapsedSec, setElapsedSec] = useState(0);

  // Popover state (`@` mentions or `/` slash commands)
  const [popupMode, setPopupMode] = useState<'none' | 'mention' | 'slash'>('none');
  const [mentionQuery, setMentionQuery] = useState('');
  const [mentionItems, setMentionItems] = useState<WorkspaceIndexItem[]>([]);
  const [selectedIdx, setSelectedIdx] = useState(0);

  // Live elapsed timer when busy or /btw running.
  useEffect(() => {
    if (!state.isBusy && !state.btwInFlight) {
      setElapsedSec(0);
      return;
    }
    const start = state.turnStartMs ?? Date.now();
    const id = setInterval(() => {
      setElapsedSec((Date.now() - start) / 1000);
    }, 100);
    return () => clearInterval(id);
  }, [state.isBusy, state.btwInFlight, state.turnStartMs]);

  // Trigger `@` popover lookup cleanly whenever query updates.
  useEffect(() => {
    if (popupMode !== 'mention') return;
    let cancelled = false;
    (async () => {
      try {
        const items = await client.workspaceIndex(mentionQuery || undefined);
        if (!cancelled) {
          setMentionItems(items.slice(0, 12));
          setSelectedIdx(0);
        }
      } catch {
        if (!cancelled) setMentionItems([]);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [client, mentionQuery, popupMode]);

  const filteredSlash = useMemo(() => {
    if (popupMode !== 'slash') return [];
    const q = text.toLowerCase();
    return SLASH_COMMANDS.filter((c) => c.cmd.toLowerCase().startsWith(q));
  }, [popupMode, text]);

  const runTurn = useCallback(
    async (
      promptText: string,
      refs: ContextRef[],
      attList: Array<{ input: AttachmentInput; resolved: ResolvedAttachment }>,
    ) => {
      dispatch({
        type: 'push_user_turn',
        text: promptText,
        chips: chips.map((c) => ({ label: c.insert_text.trim(), est_tokens: c.est_tokens })),
        attachments: attList.map((a) => a.resolved),
      });
      dispatch({ type: 'set_busy', busy: true });

      try {
        await client.startTurn(
          {
            prompt: promptText,
            references: refs,
            attachments: attList.map((a) => a.input),
            planMode: state.planMode,
          },
          (ev) => dispatch({ type: 'apply_event', event: ev }),
        );
        const sessions = await client.listSessions(50);
        dispatch({ type: 'set_sessions', sessions });
      } catch (err) {
        dispatch({ type: 'push_notice', text: `Error: ${String(err)}`, level: 'error' });
        dispatch({ type: 'set_busy', busy: false });
      }
    },
    [chips, client, dispatch, state.planMode],
  );

  // Starter pills from WelcomeView trigger a turn directly.
  useEffect(() => {
    if (!externalPrompt) return;
    onExternalPromptConsumed?.();
    void runTurn(externalPrompt, [], []);
  }, [externalPrompt, onExternalPromptConsumed, runTurn]);

  const handleTextChange = (next: string) => {
    setText(next);
    const trimmedStart = next.trimStart();
    if (trimmedStart.startsWith('/') && !trimmedStart.includes(' ') && !trimmedStart.includes('\n')) {
      setPopupMode('slash');
      setSelectedIdx(0);
      return;
    }
    const atMatch = next.match(/(?:^|\s)@([^\s@]*)$/);
    if (atMatch) {
      setPopupMode('mention');
      setMentionQuery(atMatch[1] ?? '');
      return;
    }
    setPopupMode('none');
  };

  const acceptMention = (item: WorkspaceIndexItem) => {
    setChips((prev) =>
      prev.some((c) => c.insert_text === item.insert_text) ? prev : [...prev, item],
    );
    setText((prev) => prev.replace(/(?:^|\s)@([^\s@]*)$/, (m) => (m.startsWith(' ') ? ' ' : '')));
    setPopupMode('none');
    textareaRef.current?.focus();
  };

  const acceptSlash = (cmd: string) => {
    setText(cmd);
    setPopupMode('none');
    textareaRef.current?.focus();
  };

  const handleAttachInputs = async (inputs: AttachmentInput[]) => {
    if (inputs.length === 0) return;
    try {
      const resolved = await client.resolveAttachments(inputs);
      const paired = resolved.map((r, i) => ({ input: inputs[i] ?? { path: r.path }, resolved: r }));
      setAttachments((prev) => [...prev, ...paired]);
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  const handleFilesSelected = async (files: FileList | null) => {
    if (!files || files.length === 0) return;
    const inputs: AttachmentInput[] = [];
    for (const f of Array.from(files)) {
      if (f.type.startsWith('image/')) {
        const b64 = await fileToBase64(f);
        inputs.push({ name: f.name, mime_type: f.type, base64_data: b64 });
      } else {
        const maybePath = (f as File & { path?: string }).path;
        inputs.push({ name: f.name, mime_type: f.type, path: maybePath ?? f.name });
      }
    }
    await handleAttachInputs(inputs);
  };

  const handlePaste = async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const imgItems = Array.from(e.clipboardData.items).filter((it) => it.type.startsWith('image/'));
    if (imgItems.length === 0) return;
    e.preventDefault();
    const inputs: AttachmentInput[] = [];
    for (const it of imgItems) {
      const f = it.getAsFile();
      if (!f) continue;
      const b64 = await fileToBase64(f);
      inputs.push({ name: f.name || 'pasted.png', mime_type: f.type, base64_data: b64 });
    }
    await handleAttachInputs(inputs);
  };

  const handleSubmit = async (forceHardSteer = false) => {
    const raw = text.trim();
    if (!raw && chips.length === 0 && attachments.length === 0) return;
    setPopupMode('none');

    // Concurrent ephemeral `/btw <question>` (works both idle and busy!).
    if (raw.startsWith('/btw ')) {
      const question = raw.slice(5).trim();
      if (!question) return;
      setText('');
      dispatch({ type: 'set_btw_pending', question });
      try {
        const res = await client.runBtw(question);
        dispatch({ type: 'set_btw_done', question, answer: res.answer });
      } catch (err) {
        dispatch({ type: 'set_btw_failed', question, error: String(err) });
      }
      return;
    }

    // Immediate hard interrupt `/steer! <msg>` or `!! <msg>`
    if (raw.startsWith('/steer! ') || raw.startsWith('!! ')) {
      const msg = raw.replace(/^(\/steer!\s+|!!\s+)/, '').trim();
      if (!msg) return;
      setText('');
      const ok = await client.steerTurn(msg, true);
      if (ok) {
        dispatch({ type: 'set_queued_steer', message: null });
        dispatch({ type: 'push_notice', text: `↳ interrupting now: ${msg}`, level: 'steer' });
      }
      return;
    }

    // Soft steer `/steer <msg>` or `! <msg>`
    if (raw.startsWith('/steer ') || raw.startsWith('! ')) {
      const msg = raw.replace(/^(\/steer\s+|!\s+)/, '').trim();
      if (!msg) return;
      setText('');
      const ok = await client.steerTurn(msg, false);
      if (ok) {
        dispatch({ type: 'set_queued_steer', message: msg });
      }
      return;
    }

    // Local utility slash commands
    if (raw === '/plan') {
      setText('');
      dispatch({ type: 'toggle_plan' });
      return;
    }
    if (raw === '/compact') {
      setText('');
      try {
        const res = await client.compactSession();
        dispatch({
          type: 'push_notice',
          text: `compacted ${formatTokens(res.before_tokens)} → ${formatTokens(res.after_tokens)}`,
          level: 'info',
        });
      } catch (err) {
        dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
      }
      return;
    }
    if (raw === '/undo') {
      setText('');
      try {
        const snap = await client.rollbackSession();
        dispatch({ type: 'push_notice', text: `rolled back to ${snap}`, level: 'info' });
      } catch (err) {
        dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
      }
      return;
    }
    if (raw === '/export') {
      setText('');
      try {
        const saved = await client.exportSession();
        dispatch({ type: 'set_toast', toast: { text: `Exported to ${saved}`, level: 'info' } });
      } catch (err) {
        dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
      }
      return;
    }
    if (raw === '/clear') {
      setText('');
      const ws = await client.newSession();
      dispatch({ type: 'set_workspace', workspace: ws });
      return;
    }
    if (raw === '/reload') {
      setText('');
      try {
        const ws = await client.getWorkspaceInfo();
        dispatch({ type: 'set_workspace', workspace: ws });
        dispatch({ type: 'set_toast', toast: { text: 'Reloaded workspace config', level: 'info' } });
      } catch (err) {
        dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
      }
      return;
    }

    // If agent is busy, normal text submits mid-run steering!
    if (state.isBusy) {
      setText('');
      const ok = await client.steerTurn(raw, forceHardSteer);
      if (ok) {
        if (forceHardSteer) {
          dispatch({ type: 'push_notice', text: `↳ interrupting now: ${raw}`, level: 'steer' });
        } else {
          dispatch({ type: 'set_queued_steer', message: raw });
        }
      }
      return;
    }

    const refs = chips.map((c) => c.context_ref);
    const attCopy = [...attachments];
    setText('');
    setChips([]);
    setAttachments([]);
    await runTurn(raw, refs, attCopy);
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (popupMode === 'mention' && mentionItems.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setSelectedIdx((i) => (i + 1) % mentionItems.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setSelectedIdx((i) => (i - 1 + mentionItems.length) % mentionItems.length);
        return;
      }
      if (e.key === 'Tab' || e.key === 'Enter') {
        e.preventDefault();
        acceptMention(mentionItems[selectedIdx]);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setPopupMode('none');
        return;
      }
    }

    if (popupMode === 'slash' && filteredSlash.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setSelectedIdx((i) => (i + 1) % filteredSlash.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setSelectedIdx((i) => (i - 1 + filteredSlash.length) % filteredSlash.length);
        return;
      }
      if (e.key === 'Tab' || e.key === 'Enter') {
        e.preventDefault();
        acceptSlash(filteredSlash[selectedIdx].cmd);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setPopupMode('none');
        return;
      }
    }

    if (e.key === 'Escape' && state.isBusy) {
      e.preventDefault();
      void client.cancelTurn();
      return;
    }

    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      void handleSubmit(e.metaKey || e.ctrlKey);
    }
  };

  return (
    <div className="mx-auto w-full max-w-[780px] shrink-0 px-6 pb-4 pt-1">
      {/* Live Status Strip directly above composer */}
      <SwarmStrip />

      {(state.isBusy || state.btwInFlight) && (
        <div
          className="tabular-nums mb-1.5 flex items-center justify-between px-1 font-mono text-[11px]"
          style={{ color: 'var(--fg-muted)' }}
        >
          <span className="flex items-center gap-1.5">
            <Loader2 size={11} className="animate-spin" style={{ color: 'var(--accent)' }} />
            <span>
              {state.isBusy
                ? `${state.spinnerLabel || 'athena'} ${state.spinnerPhase} ${elapsedSec.toFixed(1)}s`
                : `btw running… ${elapsedSec.toFixed(1)}s`}
            </span>
          </span>
          {state.isBusy && (
            <button
              type="button"
              onClick={() => void client.cancelTurn()}
              className="flex items-center gap-1 rounded px-1.5 py-0.5 hover:opacity-80"
              style={{ color: 'var(--err)' }}
            >
              <Square size={9} fill="currentColor" />
              Stop
            </button>
          )}
        </div>
      )}

      {state.queuedSteer && (
        <div
          className="mb-1.5 flex items-center justify-between rounded-lg border px-2.5 py-1 text-[11px]"
          style={{
            backgroundColor: 'var(--warn-bg)',
            borderColor: 'var(--warn)',
            color: 'var(--warn)',
          }}
        >
          <span className="flex items-center gap-1.5 truncate">
            <CornerDownRight size={11} />
            <span className="truncate">queued for next step: &ldquo;{state.queuedSteer}&rdquo;</span>
          </span>
          <button
            type="button"
            aria-label="Clear queued steer"
            onClick={() => dispatch({ type: 'set_queued_steer', message: null })}
          >
            <X size={12} />
          </button>
        </div>
      )}

      {/* Floating Popovers anchored directly above composer */}
      <div className="relative">
        {popupMode === 'mention' && mentionItems.length > 0 && (
          <div
            role="listbox"
            aria-label="Context mentions"
            className="absolute right-0 bottom-full left-0 z-30 mb-1.5 max-h-60 overflow-y-auto rounded-[10px] border p-1 shadow-md"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
            }}
          >
            {mentionItems.map((it, idx) => (
              <button
                key={`${it.kind}-${it.label}`}
                type="button"
                role="option"
                aria-selected={idx === selectedIdx}
                onMouseDown={(e) => {
                  e.preventDefault();
                  acceptMention(it);
                }}
                className="flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs"
                style={{
                  backgroundColor: idx === selectedIdx ? 'var(--bg-hover)' : 'transparent',
                  color: idx === selectedIdx ? 'var(--accent)' : 'var(--fg-primary)',
                }}
              >
                {it.kind === 'folder' ? (
                  <Folder size={12} strokeWidth={1.6} />
                ) : it.kind === 'symbol' ? (
                  <Hash size={12} strokeWidth={1.6} />
                ) : (
                  <FileText size={12} strokeWidth={1.6} />
                )}
                <span className="truncate font-mono">{it.label}</span>
                <span className="tabular-nums ml-auto shrink-0 font-mono text-[10.5px]" style={{ color: 'var(--fg-muted)' }}>
                  {it.detail}
                </span>
              </button>
            ))}
          </div>
        )}

        {popupMode === 'slash' && filteredSlash.length > 0 && (
          <div
            role="listbox"
            aria-label="Slash commands"
            className="absolute right-0 bottom-full left-0 z-30 mb-1.5 max-h-60 overflow-y-auto rounded-[10px] border p-1 shadow-md"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              borderColor: 'var(--border-subtle)',
            }}
          >
            {filteredSlash.map((it, idx) => (
              <button
                key={it.cmd}
                type="button"
                role="option"
                aria-selected={idx === selectedIdx}
                onMouseDown={(e) => {
                  e.preventDefault();
                  acceptSlash(it.cmd);
                }}
                className="flex w-full items-center gap-3 rounded-md px-2.5 py-1.5 text-left text-xs"
                style={{
                  backgroundColor: idx === selectedIdx ? 'var(--bg-hover)' : 'transparent',
                }}
              >
                <span
                  className="w-20 shrink-0 font-mono font-medium"
                  style={{ color: idx === selectedIdx ? 'var(--accent)' : 'var(--fg-primary)' }}
                >
                  {it.cmd.trim()}
                </span>
                <span className="truncate text-[11px]" style={{ color: 'var(--fg-muted)' }}>
                  {it.desc}
                </span>
              </button>
            ))}
          </div>
        )}

        {/* Composer Card */}
        <div
          onDragOver={(e) => {
            e.preventDefault();
            setIsDragging(true);
          }}
          onDragLeave={() => setIsDragging(false)}
          onDrop={(e) => {
            e.preventDefault();
            setIsDragging(false);
            void handleFilesSelected(e.dataTransfer.files);
          }}
          className="athena-transition rounded-[14px] border p-2.5 focus-within:border-[var(--border-focus)]"
          style={{
            backgroundColor: 'var(--bg-elevated)',
            borderColor: isDragging ? 'var(--accent)' : 'var(--border-subtle)',
          }}
        >
          {/* Removable @ chips and attachment thumbnails */}
          {(chips.length > 0 || attachments.length > 0) && (
            <div className="mb-2 flex flex-wrap items-center gap-1.5 px-1">
              {chips.map((c) => (
                <span
                  key={c.insert_text}
                  className="tabular-nums flex items-center gap-1 rounded-md px-2 py-0.5 font-mono text-[11px]"
                  style={{
                    backgroundColor: 'var(--accent-soft)',
                    color: 'var(--accent)',
                  }}
                >
                  <FileText size={10} />
                  <span>{c.label}</span>
                  <span className="opacity-70">· {formatTokens(c.est_tokens)}t</span>
                  <button
                    type="button"
                    aria-label={`Remove ${c.label}`}
                    onClick={() =>
                      setChips((prev) => prev.filter((x) => x.insert_text !== c.insert_text))
                    }
                  >
                    <X size={10} />
                  </button>
                </span>
              ))}
              {attachments.map((att) => (
                <span
                  key={att.resolved.id}
                  className="flex items-center gap-1.5 rounded-md border px-1.5 py-0.5 font-mono text-[10.5px]"
                  style={{
                    backgroundColor: 'var(--bg-surface)',
                    borderColor: 'var(--border-subtle)',
                    color: 'var(--fg-secondary)',
                  }}
                >
                  {att.resolved.preview_data_url && (
                    <img
                      src={att.resolved.preview_data_url}
                      alt={att.resolved.name}
                      className="h-5 w-5 rounded object-cover"
                    />
                  )}
                  <span className="max-w-[140px] truncate">{att.resolved.name}</span>
                  {att.resolved.width && att.resolved.height && (
                    <span className="tabular-nums opacity-65">
                      {att.resolved.width}×{att.resolved.height}
                    </span>
                  )}
                  <button
                    type="button"
                    aria-label={`Remove ${att.resolved.name}`}
                    onClick={() =>
                      setAttachments((prev) => prev.filter((x) => x.resolved.id !== att.resolved.id))
                    }
                  >
                    <X size={10} />
                  </button>
                </span>
              ))}
            </div>
          )}

          <textarea
            ref={textareaRef}
            rows={2}
            value={text}
            onChange={(e) => handleTextChange(e.target.value)}
            onKeyDown={handleKeyDown}
            onPaste={(e) => void handlePaste(e)}
            placeholder={
              state.isBusy
                ? 'Type to steer mid-run, Ctrl+Enter to interrupt, or /btw <question>…'
                : 'Ask Athena… (@ to mention files/symbols, / for commands)'
            }
            aria-label="Prompt composer"
            className="max-h-40 min-h-[44px] w-full resize-none bg-transparent px-1 text-[13.5px] leading-relaxed outline-none placeholder:opacity-55"
            style={{ color: 'var(--fg-primary)' }}
          />

          <div className="mt-1.5 flex items-center justify-between px-0.5">
            <div className="flex items-center gap-1">
              <button
                type="button"
                aria-label="Add context mention"
                title="Mention file, folder, or symbol (@)"
                onClick={() => {
                  const next = text.endsWith(' ') || text.length === 0 ? `${text}@` : `${text} @`;
                  handleTextChange(next);
                  textareaRef.current?.focus();
                }}
                className="athena-transition flex h-7 w-7 items-center justify-center rounded-md hover:opacity-80"
                style={{ color: 'var(--fg-muted)' }}
              >
                <AtSign size={14} strokeWidth={1.6} />
              </button>
              <button
                type="button"
                aria-label="Attach file or image"
                title="Attach image or file"
                onClick={() => fileInputRef.current?.click()}
                className="athena-transition flex h-7 w-7 items-center justify-center rounded-md hover:opacity-80"
                style={{ color: 'var(--fg-muted)' }}
              >
                <Paperclip size={14} strokeWidth={1.6} />
              </button>
              <input
                ref={fileInputRef}
                type="file"
                multiple
                accept="image/png,image/jpeg,image/webp,application/pdf,.txt,.md,.ts,.tsx,.rs,.py,.json"
                className="hidden"
                onChange={(e) => {
                  void handleFilesSelected(e.target.files);
                  e.target.value = '';
                }}
              />
            </div>

            <div className="flex items-center gap-2">
              <span className="hidden text-[10.5px] sm:inline" style={{ color: 'var(--fg-muted)' }}>
                {state.isBusy ? 'Enter steer · Ctrl+Enter interrupt' : 'Shift+Enter newline'}
              </span>
              <button
                type="button"
                aria-label={state.isBusy ? 'Steer turn' : 'Send message'}
                onClick={() => void handleSubmit(false)}
                disabled={!text.trim() && chips.length === 0 && attachments.length === 0}
                className="athena-transition flex h-7 w-7 items-center justify-center rounded-lg disabled:opacity-35"
                style={{
                  backgroundColor: 'var(--accent)',
                  color: 'var(--accent-fg)',
                }}
              >
                <ArrowUp size={14} strokeWidth={2} />
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ''));
    reader.onerror = () => reject(reader.error ?? new Error('Failed to read file'));
    reader.readAsDataURL(file);
  });
}
