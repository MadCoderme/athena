import { Loader2, Zap } from 'lucide-react';
import { useAppStore } from '../../store/appStore';

export function SwarmStrip() {
  const { state } = useAppStore();
  const swarm = state.activeSwarm;
  if (!swarm || !swarm.active || swarm.workers.length === 0) return null;

  const totalCost = swarm.workers.reduce((sum, w) => sum + w.cost_usd, 0);

  return (
    <div
      className="tabular-nums mb-1.5 flex flex-wrap items-center gap-2 rounded-lg border px-3 py-1.5 font-mono text-[11px]"
      style={{
        backgroundColor: 'var(--bg-surface)',
        borderColor: 'var(--border-subtle)',
        color: 'var(--fg-secondary)',
      }}
    >
      <span className="flex items-center gap-1 font-semibold" style={{ color: 'var(--warn)' }}>
        <Zap size={11} strokeWidth={1.8} />
        swarm [{swarm.workers.length}]
      </span>
      {swarm.workers.map((w, idx) => (
        <span key={w.worker_id} className="flex items-center gap-1">
          {idx > 0 && <span style={{ color: 'var(--fg-muted)' }}>·</span>}
          <span
            style={{
              color:
                w.status === 'succeeded'
                  ? 'var(--ok)'
                  : w.status === 'failed'
                    ? 'var(--err)'
                    : 'var(--fg-primary)',
            }}
          >
            {w.worker_id}({w.label}{' '}
            {w.status === 'running' ? (
              <Loader2 size={10} className="inline animate-spin align-middle" />
            ) : w.status === 'succeeded' ? (
              '✓'
            ) : w.status === 'failed' ? (
              '✗'
            ) : (
              '⊘'
            )}
            {w.status === 'running' ? ` ${w.step}/${w.max_steps}` : ''})
          </span>
        </span>
      ))}
      <span className="ml-auto font-medium" style={{ color: 'var(--accent)' }}>
        ${totalCost.toFixed(3)}
      </span>
    </div>
  );
}
