import { Icon } from './Icon.jsx';

const clamp01 = (x) => Math.min(1, Math.max(0, x || 0));

export const duration = (ms) => {
  const s = Math.max(0, Math.round(ms / 1000));
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`;
};

/**
 * Shared live progress card for every scan (projects, caches, PC Cleanup) and for
 * cache cleaning. `pct` null draws an indeterminate striped bar; `current` is the
 * folder being read right now; `stats` are [icon, label, value, small?] tiles.
 */
export function ScanProgress({
  title,
  phase,
  pct,
  meterLabel,
  current,
  verb = 'Reading',
  stats,
  onCancel,
  cancelLabel = 'Stop here',
}) {
  const known = pct != null;
  const p = clamp01(pct);
  return (
    <section className="scan-progress" role="status" aria-live="polite">
      <header>
        <span className="pulse" />
        <b>{title}</b>
        {phase && <span className="phase">{phase}</span>}
        {onCancel && (
          <button
            className="btn ghost sp-cancel"
            onClick={onCancel}
            title="Stop scanning and show the results found so far"
          >
            <Icon name="stop" /> {cancelLabel}
          </button>
        )}
      </header>
      <div className={`del-meter sp-meter ${known ? '' : 'indeterminate'}`}>
        <i style={{ width: known ? `${p * 100}%` : '100%' }} />
        <span>{meterLabel ?? (known ? `${Math.floor(p * 100)}%` : 'Working…')}</span>
      </div>
      {/* rtl + <bdi>: overflow trims the START of the path, keeping the deepest
          (most informative) segments visible. */}
      <code className="current" title={current || undefined}>
        <bdi>{current ? `${verb} ${current}` : 'Starting…'}</bdi>
      </code>
      {stats?.length > 0 && (
        <dl className="del-stats" style={{ gridTemplateColumns: `repeat(${stats.length}, 1fr)` }}>
          {stats.map(([icon, label, value, small]) => (
            <div key={label}>
              <dt><Icon name={icon} /> {label}</dt>
              <dd>{value} {small && <small>{small}</small>}</dd>
            </div>
          ))}
        </dl>
      )}
    </section>
  );
}
