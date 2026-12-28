import { useEffect, useRef, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import remarkGfm from 'remark-gfm';
import {
  ArrowDown,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Diamond,
  Download,
  Loader2,
  MessageCircleQuestion,
  X,
} from 'lucide-react';
import { formatTokens } from '../../lib/format';
import { type ToolRowState, type TranscriptItem, useAppStore } from '../../store/appStore';
import { DiffBlock } from './DiffBlock';

export function Transcript() {
  const { state, dispatch, client } = useAppStore();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [autoFollow, setAutoFollow] = useState(true);
  const [lightboxSrc, setLightboxSrc] = useState<string | null>(null);

  useEffect(() => {
    if (!autoFollow) return;
    const el = scrollRef.current;
    if (el) {
      el.scrollTop = el.scrollHeight;
    }
  }, [state.transcript, autoFollow]);

  const handleScroll = () => {
    const el = scrollRef.current;
    if (!el) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    setAutoFollow(distFromBottom < 64);
  };

  const jumpToLatest = () => {
    const el = scrollRef.current;
    if (el) el.scrollTop = el.scrollHeight;
    setAutoFollow(true);
  };

  const lastAssistantText = [...state.transcript]
    .reverse()
    .find((it) => it.kind === 'assistant' && it.text.trim().length > 0);

  const handleCopyLast = async () => {
    if (!lastAssistantText || lastAssistantText.kind !== 'assistant') return;
    try {
      await navigator.clipboard.writeText(lastAssistantText.text);
      dispatch({ type: 'set_toast', toast: { text: 'Copied last reply', level: 'info' } });
    } catch {
      dispatch({ type: 'set_toast', toast: { text: 'Clipboard unavailable', level: 'warn' } });
    }
  };

  const handleExport = async () => {
    try {
      const saved = await client.exportSession();
      dispatch({ type: 'set_toast', toast: { text: `Exported to ${saved}`, level: 'info' } });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'error' } });
    }
  };

  return (
    <div className="relative min-h-0 flex-1">
      <div
        ref={scrollRef}
        onScroll={handleScroll}
        className="h-full overflow-y-auto px-6 py-5"
      >
        <div className="mx-auto w-full max-w-[780px] space-y-4 pb-6">
          {state.transcript.map((item) => (
            <TranscriptRow
              key={item.id}
              item={item}
              expandedGlobal={state.expandedDetails}
              onZoomImage={setLightboxSrc}
              onCopyReply={handleCopyLast}
              onExport={handleExport}
            />
          ))}
        </div>
      </div>

      {!autoFollow && (
        <button
          type="button"
          onClick={jumpToLatest}
          className="athena-transition absolute right-6 bottom-3 flex items-center gap-1 rounded-full border px-3 py-1 text-xs font-medium shadow-sm hover:opacity-90"
          style={{
            backgroundColor: 'var(--bg-elevated)',
            borderColor: 'var(--border-subtle)',
            color: 'var(--accent)',
          }}
        >
          <ArrowDown size={12} strokeWidth={1.8} />
          Latest
        </button>
      )}

      {lightboxSrc && (
        <div
          role="dialog"
          aria-label="Image preview"
          onClick={() => setLightboxSrc(null)}
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-6"
        >
          <button
            type="button"
            aria-label="Close preview"
            onClick={() => setLightboxSrc(null)}
            className="absolute top-4 right-4 rounded-full bg-black/60 p-2 text-white"
          >
            <X size={18} />
          </button>
          <img
            src={lightboxSrc}
            alt="Zoomed attachment"
            className="max-h-full max-w-full rounded-lg border border-white/15 object-contain"
          />
        </div>
      )}
    </div>
  );
}

function TranscriptRow({
  item,
  expandedGlobal,
  onZoomImage,
  onCopyReply,
  onExport,
}: {
  item: TranscriptItem;
  expandedGlobal: boolean;
  onZoomImage: (src: string) => void;
  onCopyReply: () => void;
  onExport: () => void;
}) {
  switch (item.kind) {
    case 'user':
      return (
        <div
          className="rounded-r-lg border-l-2 px-4 py-3"
          style={{
            backgroundColor: 'var(--bg-surface)',
            borderColor: 'var(--accent)',
          }}
        >
          <div className="mb-1 text-[10.5px] font-semibold tracking-wide uppercase" style={{ color: 'var(--accent)' }}>
            you
          </div>
          <div className="whitespace-pre-wrap text-[14px] leading-relaxed" style={{ color: 'var(--fg-primary)' }}>
            {item.text}
          </div>
          {(item.chips.length > 0 || item.attachments.length > 0) && (
            <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
              {item.chips.map((c, idx) => (
                <span
                  key={`${c.label}-${idx}`}
                  className="tabular-nums rounded px-1.5 py-0.5 font-mono text-[10.5px]"
                  style={{
                    backgroundColor: 'var(--bg-elevated)',
                    color: 'var(--fg-secondary)',
                  }}
                >
                  {c.label} · {formatTokens(c.est_tokens)}t
                </span>
              ))}
              {item.attachments.map((att) =>
                att.preview_data_url ? (
                  <button
                    key={att.id}
                    type="button"
                    onClick={() => onZoomImage(att.preview_data_url!)}
                    className="overflow-hidden rounded border"
                    style={{ borderColor: 'var(--border-subtle)' }}
                  >
                    <img
                      src={att.preview_data_url}
                      alt={att.name}
                      className="h-12 w-12 object-cover"
                    />
                  </button>
                ) : (
                  <span
                    key={att.id}
                    className="rounded px-1.5 py-0.5 font-mono text-[10.5px]"
                    style={{
                      backgroundColor: 'var(--bg-elevated)',
                      color: 'var(--fg-secondary)',
                    }}
                  >
                    {att.name}
                  </span>
                ),
              )}
            </div>
          )}
        </div>
      );

    case 'assistant':
      return <AssistantBlock item={item} expandedGlobal={expandedGlobal} />;

    case 'tool_batch':
      return (
        <div className="space-y-1 pl-5">
          {item.tools.map((t) => (
            <ToolRow
              key={t.call_id}
              tool={t}
              expandedGlobal={expandedGlobal}
              onZoomImage={onZoomImage}
            />
          ))}
        </div>
      );

    case 'diff':
      return (
        <div className="pl-5">
          <DiffBlock
            path={item.path}
            unifiedDiff={item.unified_diff}
            added={item.added}
            removed={item.removed}
          />
        </div>
      );

    case 'btw':
      return (
        <div
          className="rounded-r-lg border-l-2 px-4 py-2.5"
          style={{
            backgroundColor: 'var(--accent-soft)',
            borderColor: 'var(--accent)',
          }}
        >
          <div className="mb-1 flex items-center gap-1.5 text-[11px] font-semibold" style={{ color: 'var(--accent)' }}>
            <MessageCircleQuestion size={12} strokeWidth={1.7} />
            <span>btw</span>
            <span className="font-normal opacity-75">· ephemeral (not in context)</span>
          </div>
          <div className="mb-1.5 text-xs font-medium" style={{ color: 'var(--fg-primary)' }}>
            {item.question}
          </div>
          {item.isPending ? (
            <div className="flex items-center gap-1.5 text-xs" style={{ color: 'var(--fg-muted)' }}>
              <Loader2 size={12} className="animate-spin" />
              Thinking…
            </div>
          ) : (
            <div className="text-xs leading-relaxed" style={{ color: 'var(--fg-secondary)' }}>
              <MarkdownProse content={item.answer} />
            </div>
          )}
        </div>
      );

    case 'notice': {
      const color =
        item.level === 'error'
          ? 'var(--err)'
          : item.level === 'warn' || item.level === 'steer'
            ? 'var(--warn)'
            : 'var(--fg-muted)';
      return (
        <div className="pl-5 font-mono text-[11px]" style={{ color }}>
          {item.text}
        </div>
      );
    }

    case 'turn_footer': {
      const costStr =
        item.cost_usd <= 0
          ? item.baseline_cost_usd > 0
            ? `free (~$${item.baseline_cost_usd.toFixed(2)} saved vs ${item.baseline_label})`
            : 'free'
          : `$${item.cost_usd.toFixed(3)}`;
      const allPass = item.verifiers.every((v) => v.passed);
      return (
        <div
          className="tabular-nums flex flex-wrap items-center justify-between gap-2 border-t pt-2 pl-5 font-mono text-[11px]"
          style={{
            borderColor: 'var(--border-subtle)',
            color: 'var(--fg-muted)',
          }}
        >
          <div className="flex flex-wrap items-center gap-2">
            {item.verifiers.length > 0 && (
              <span style={{ color: allPass ? 'var(--ok)' : 'var(--err)' }}>
                {allPass ? '✓' : '✗'} verify {item.verifiers.map((v) => v.command).join(' · ')}
              </span>
            )}
            <span>{formatTokens(item.tokens)} tok ({item.cache_pct.toFixed(0)}% cached)</span>
            <span>·</span>
            <span>{item.duration_secs.toFixed(1)}s</span>
            <span>·</span>
            <span>{costStr}</span>
            {item.status !== 'succeeded' && (
              <span style={{ color: 'var(--warn)' }}>· {item.status}</span>
            )}
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={onCopyReply}
              className="flex items-center gap-1 hover:opacity-80"
              style={{ color: 'var(--fg-muted)' }}
            >
              <Copy size={11} />
              Copy
            </button>
            <button
              type="button"
              onClick={onExport}
              className="flex items-center gap-1 hover:opacity-80"
              style={{ color: 'var(--fg-muted)' }}
            >
              <Download size={11} />
              Export
            </button>
          </div>
        </div>
      );
    }
  }
}

function AssistantBlock({
  item,
  expandedGlobal,
}: {
  item: Extract<TranscriptItem, { kind: 'assistant' }>;
  expandedGlobal: boolean;
}) {
  const [showThinking, setShowThinking] = useState(false);
  const thinkVisible = expandedGlobal || showThinking;

  return (
    <div className="space-y-1.5">
      <div className="flex items-center gap-1.5 text-xs font-medium" style={{ color: 'var(--fg-secondary)' }}>
        <Diamond size={11} strokeWidth={2} style={{ color: 'var(--accent)' }} />
        <span>athena</span>
        {item.isStreaming && (
          <Loader2 size={11} className="ml-1 animate-spin" style={{ color: 'var(--accent)' }} />
        )}
      </div>

      {item.thinking && (
        <div className="pl-5">
          <button
            type="button"
            onClick={() => setShowThinking((v) => !v)}
            className="flex items-center gap-1 font-mono text-[11px] hover:opacity-80"
            style={{ color: 'var(--fg-muted)' }}
          >
            {thinkVisible ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
            <span>thinking ({item.thinking.length} chars)</span>
          </button>
          {thinkVisible && (
            <pre
              className="mt-1 whitespace-pre-wrap border-l pl-3 font-mono text-[11px] leading-relaxed italic"
              style={{
                borderColor: 'var(--border-subtle)',
                color: 'var(--fg-muted)',
              }}
            >
              {item.thinking}
            </pre>
          )}
        </div>
      )}

      {item.text && (
        <div className="pl-5 text-[14px] leading-[1.65]" style={{ color: 'var(--fg-primary)' }}>
          <MarkdownProse content={item.text} />
        </div>
      )}
    </div>
  );
}

function MarkdownProse({ content }: { content: string }) {
  return (
    <ReactMarkdown
      remarkPlugins={[remarkGfm]}
      components={{
        p: ({ children }) => <p className="mb-2.5 last:mb-0">{children}</p>,
        h1: ({ children }) => <h1 className="mt-4 mb-2 text-lg font-semibold tracking-tight">{children}</h1>,
        h2: ({ children }) => <h2 className="mt-3.5 mb-1.5 text-base font-semibold tracking-tight">{children}</h2>,
        h3: ({ children }) => <h3 className="mt-3 mb-1 text-sm font-semibold">{children}</h3>,
        ul: ({ children }) => <ul className="mb-2.5 list-disc space-y-1 pl-5">{children}</ul>,
        ol: ({ children }) => <ol className="mb-2.5 list-decimal space-y-1 pl-5">{children}</ol>,
        blockquote: ({ children }) => (
          <blockquote
            className="my-2 border-l-2 pl-3 italic"
            style={{ borderColor: 'var(--border-subtle)', color: 'var(--fg-secondary)' }}
          >
            {children}
          </blockquote>
        ),
        table: ({ children }) => (
          <div className="my-2.5 overflow-x-auto rounded-lg border" style={{ borderColor: 'var(--border-subtle)' }}>
            <table className="w-full border-collapse text-xs">{children}</table>
          </div>
        ),
        th: ({ children }) => (
          <th
            className="border-b px-3 py-1.5 text-left font-semibold"
            style={{
              backgroundColor: 'var(--bg-surface)',
              borderColor: 'var(--border-subtle)',
            }}
          >
            {children}
          </th>
        ),
        td: ({ children }) => (
          <td className="border-b px-3 py-1.5" style={{ borderColor: 'var(--border-subtle)' }}>
            {children}
          </td>
        ),
        a: ({ href, children }) => (
          <a
            href={href}
            target="_blank"
            rel="noreferrer"
            className="underline underline-offset-2"
            style={{ color: 'var(--accent)' }}
          >
            {children}
          </a>
        ),
        code: ({ className, children }) => {
          const isBlock = Boolean(className?.includes('language-'));
          const codeText = String(children).replace(/\n$/, '');
          if (!isBlock) {
            return (
              <code
                className="rounded px-1.5 py-0.5 font-mono text-[0.88em]"
                style={{
                  backgroundColor: 'var(--bg-surface)',
                  color: 'var(--fg-primary)',
                }}
              >
                {children}
              </code>
            );
          }
          const lang = className?.replace('language-', '') ?? '';
          return <CodeBlock lang={lang} code={codeText} />;
        },
        pre: ({ children }) => <>{children}</>,
      }}
    >
      {content}
    </ReactMarkdown>
  );
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(code);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Ignore clipboard failures in restricted contexts.
    }
  };

  return (
    <div
      className="my-2.5 overflow-hidden rounded-r-md border-l-2"
      style={{
        backgroundColor: 'var(--bg-surface)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      <div
        className="flex items-center justify-between px-3 py-1 font-mono text-[10.5px]"
        style={{ color: 'var(--fg-muted)' }}
      >
        <span>{lang || 'text'}</span>
        <button
          type="button"
          onClick={handleCopy}
          className="flex items-center gap-1 hover:opacity-80"
        >
          {copied ? <Check size={11} style={{ color: 'var(--ok)' }} /> : <Copy size={11} />}
          <span>{copied ? 'Copied' : 'Copy'}</span>
        </button>
      </div>
      <pre className="overflow-x-auto px-3 pb-2.5 font-mono text-[12px] leading-relaxed">
        <code>{code}</code>
      </pre>
    </div>
  );
}

function ToolRow({
  tool,
  expandedGlobal,
  onZoomImage,
}: {
  tool: ToolRowState;
  expandedGlobal: boolean;
  onZoomImage: (src: string) => void;
}) {
  const [localOpen, setLocalOpen] = useState(false);
  const open = expandedGlobal || localOpen;
  const statusIcon =
    tool.ok === undefined ? (
      <Loader2 size={10} className="inline animate-spin" />
    ) : tool.ok ? (
      <span style={{ color: 'var(--ok)' }}>✓</span>
    ) : (
      <span style={{ color: 'var(--err)' }}>✗</span>
    );

  const dur =
    tool.duration_ms !== undefined
      ? tool.duration_ms >= 1000
        ? `${(tool.duration_ms / 1000).toFixed(1)}s`
        : `${tool.duration_ms}ms`
      : '';

  return (
    <div>
      <button
        type="button"
        onClick={() => setLocalOpen((v) => !v)}
        className="tabular-nums flex w-full items-center gap-1.5 rounded px-1.5 py-0.5 text-left font-mono text-[11.5px] hover:opacity-90"
        style={{ color: 'var(--fg-muted)' }}
      >
        <span style={{ color: 'var(--fg-muted)' }}>·</span>
        <span className="font-medium" style={{ color: 'var(--fg-secondary)' }}>
          {tool.name}
        </span>
        {tool.args_preview && (
          <span className="truncate opacity-80">{tool.args_preview}</span>
        )}
        <span className="ml-auto flex shrink-0 items-center gap-1.5">
          {dur && <span>{dur}</span>}
          {statusIcon}
        </span>
      </button>

      {open && (tool.summary || tool.args_preview) && (
        <pre
          className="mt-1 ml-3 max-h-56 overflow-auto whitespace-pre-wrap border-l pl-3 font-mono text-[11px] leading-relaxed"
          style={{
            borderColor: 'var(--border-subtle)',
            color: tool.ok === false ? 'var(--err)' : 'var(--fg-muted)',
          }}
        >
          {tool.summary || tool.args_preview}
        </pre>
      )}

      {tool.screenshot_data_url && (
        <button
          type="button"
          onClick={() => onZoomImage(tool.screenshot_data_url!)}
          className="mt-1.5 ml-3 overflow-hidden rounded-lg border"
          style={{ borderColor: 'var(--border-subtle)' }}
        >
          <img
            src={tool.screenshot_data_url}
            alt="Browser screenshot"
            className="max-h-48 object-contain"
          />
        </button>
      )}
    </div>
  );
}
