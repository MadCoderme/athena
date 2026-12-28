import { useMemo, useState } from 'react';
import { Columns2, Copy, ExternalLink, FileCode2, RotateCcw, Rows2 } from 'lucide-react';
import { buildSplitDiffRows, parseUnifiedDiff } from '../../lib/format';
import { useAppStore } from '../../store/appStore';

interface DiffBlockProps {
  path: string;
  unifiedDiff: string;
  added: number;
  removed: number;
}

export function DiffBlock({ path, unifiedDiff, added, removed }: DiffBlockProps) {
  const { dispatch, client } = useAppStore();
  const [split, setSplit] = useState(false);

  const rows = useMemo(() => parseUnifiedDiff(unifiedDiff), [unifiedDiff]);
  const splitRows = useMemo(() => (split ? buildSplitDiffRows(rows) : []), [rows, split]);

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(unifiedDiff);
      dispatch({ type: 'set_toast', toast: { text: `Copied diff for ${path}`, level: 'info' } });
    } catch {
      dispatch({ type: 'set_toast', toast: { text: 'Clipboard unavailable', level: 'warn' } });
    }
  };

  const handleOpen = async () => {
    try {
      const ed = await client.openInEditor(path);
      dispatch({ type: 'set_toast', toast: { text: `Opened ${path} in ${ed}`, level: 'info' } });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
    }
  };

  const handleRollback = async () => {
    try {
      const snap = await client.rollbackSession();
      dispatch({
        type: 'set_toast',
        toast: { text: `Rolled back to snapshot ${snap}`, level: 'info' },
      });
    } catch (err) {
      dispatch({ type: 'set_toast', toast: { text: String(err), level: 'warn' } });
    }
  };

  return (
    <div
      className="my-2 overflow-hidden rounded-[10px] border"
      style={{
        backgroundColor: 'var(--bg-elevated)',
        borderColor: 'var(--border-subtle)',
      }}
    >
      {/* Header */}
      <div
        className="flex flex-wrap items-center justify-between gap-2 border-b px-3 py-1.5"
        style={{
          backgroundColor: 'var(--bg-surface)',
          borderColor: 'var(--border-subtle)',
        }}
      >
        <div className="flex min-w-0 items-center gap-2">
          <FileCode2 size={13} strokeWidth={1.6} style={{ color: 'var(--accent)' }} />
          <span className="truncate font-mono text-xs font-medium">{path}</span>
          <span className="tabular-nums font-mono text-[11px]" style={{ color: 'var(--ok)' }}>
            +{added}
          </span>
          <span className="tabular-nums font-mono text-[11px]" style={{ color: 'var(--err)' }}>
            -{removed}
          </span>
        </div>

        <div className="flex items-center gap-1">
          <ActionBtn
            onClick={() => setSplit((v) => !v)}
            title={split ? 'Unified view' : 'Split view'}
            label={split ? 'Unified' : 'Split'}
            icon={split ? <Rows2 size={11} strokeWidth={1.6} /> : <Columns2 size={11} strokeWidth={1.6} />}
          />
          <ActionBtn
            onClick={handleCopy}
            title="Copy diff"
            label="Copy"
            icon={<Copy size={11} strokeWidth={1.6} />}
          />
          <ActionBtn
            onClick={handleOpen}
            title="Open in Editor"
            label="Open"
            icon={<ExternalLink size={11} strokeWidth={1.6} />}
          />
          <ActionBtn
            onClick={handleRollback}
            title="Rollback session snapshot"
            label="Rollback"
            icon={<RotateCcw size={11} strokeWidth={1.6} />}
          />
        </div>
      </div>

      {/* Body */}
      <div className="overflow-x-auto font-mono text-[11.5px] leading-[1.55]">
        {!split ? (
          <table className="w-full border-collapse">
            <tbody>
              {rows
                .filter((r) => r.kind !== 'meta')
                .map((r, i) => {
                  const bg =
                    r.kind === 'add'
                      ? 'var(--ok-bg)'
                      : r.kind === 'del'
                        ? 'var(--err-bg)'
                        : r.kind === 'hunk'
                          ? 'var(--bg-surface)'
                          : 'transparent';
                  const fg =
                    r.kind === 'add'
                      ? 'var(--ok)'
                      : r.kind === 'del'
                        ? 'var(--err)'
                        : r.kind === 'hunk'
                          ? 'var(--fg-muted)'
                          : 'var(--fg-primary)';
                  const prefix = r.kind === 'add' ? '+' : r.kind === 'del' ? '-' : ' ';
                  return (
                    <tr key={i} style={{ backgroundColor: bg, color: fg }}>
                      <td
                        className="tabular-nums w-9 select-none px-2 text-right opacity-50"
                        style={{ color: 'var(--fg-muted)' }}
                      >
                        {r.oldLine ?? ''}
                      </td>
                      <td
                        className="tabular-nums w-9 select-none px-2 text-right opacity-50"
                        style={{ color: 'var(--fg-muted)' }}
                      >
                        {r.newLine ?? ''}
                      </td>
                      <td className="whitespace-pre pr-3">
                        {r.kind === 'hunk' ? (
                          r.text
                        ) : (
                          <>
                            <span className="mr-1 select-none opacity-70">{prefix}</span>
                            {r.text}
                          </>
                        )}
                      </td>
                    </tr>
                  );
                })}
            </tbody>
          </table>
        ) : (
          <table className="w-full table-fixed border-collapse" data-testid="split-diff-table">
            <tbody>
              {splitRows.map((sr, i) =>
                sr.hunkText ? (
                  <tr
                    key={i}
                    style={{ backgroundColor: 'var(--bg-surface)', color: 'var(--fg-muted)' }}
                  >
                    <td colSpan={4} className="px-3 py-0.5">
                      {sr.hunkText}
                    </td>
                  </tr>
                ) : (
                  <tr key={i}>
                    <td
                      className="tabular-nums w-9 select-none border-r px-1.5 text-right opacity-50"
                      style={{
                        borderColor: 'var(--border-subtle)',
                        backgroundColor: sr.left?.kind === 'del' ? 'var(--err-bg)' : 'transparent',
                        color: 'var(--fg-muted)',
                      }}
                    >
                      {sr.left?.oldLine ?? ''}
                    </td>
                    <td
                      className="overflow-x-auto whitespace-pre border-r px-2"
                      style={{
                        borderColor: 'var(--border-subtle)',
                        backgroundColor: sr.left?.kind === 'del' ? 'var(--err-bg)' : 'transparent',
                        color: sr.left?.kind === 'del' ? 'var(--err)' : 'var(--fg-primary)',
                      }}
                    >
                      {sr.left?.text ?? ''}
                    </td>
                    <td
                      className="tabular-nums w-9 select-none border-r px-1.5 text-right opacity-50"
                      style={{
                        borderColor: 'var(--border-subtle)',
                        backgroundColor: sr.right?.kind === 'add' ? 'var(--ok-bg)' : 'transparent',
                        color: 'var(--fg-muted)',
                      }}
                    >
                      {sr.right?.newLine ?? ''}
                    </td>
                    <td
                      className="overflow-x-auto whitespace-pre px-2"
                      style={{
                        backgroundColor: sr.right?.kind === 'add' ? 'var(--ok-bg)' : 'transparent',
                        color: sr.right?.kind === 'add' ? 'var(--ok)' : 'var(--fg-primary)',
                      }}
                    >
                      {sr.right?.text ?? ''}
                    </td>
                  </tr>
                ),
              )}
            </tbody>
          </table>
        )}
      </div>
    </div>
  );
}

function ActionBtn({
  onClick,
  title,
  label,
  icon,
}: {
  onClick: () => void;
  title: string;
  label: string;
  icon: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={title}
      className="athena-transition flex items-center gap-1 rounded border px-1.5 py-0.5 text-[10.5px] font-medium hover:opacity-90"
      style={{
        backgroundColor: 'var(--bg-elevated)',
        borderColor: 'var(--border-subtle)',
        color: 'var(--fg-secondary)',
      }}
    >
      {icon}
      <span>{label}</span>
    </button>
  );
}
