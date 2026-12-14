import { Icon } from './Icon.jsx';
import { useState } from 'react';
import { Channel, invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { bytes } from '../lib/format.js';
import { ScanProgress, duration } from './ScanProgress.jsx';

const EMPTY = { steps: 0, step: 0, dirs: 0, found: 0, bytes: 0, phase: '', current: '' };
const KIND_ICON = ['folder', 'file', 'layers'];

/**
 * "What is taking space": measure a drive or folder once, then drill down level by
 * level. Read-only: the only actions are Reveal and adding a folder to the scan targets.
 */
export function UsageView({ drives, onAddTarget, onToast }) {
  const [live, setLive] = useState(null);
  // { root, trail: [{ name, index }], level }
  const [view, setView] = useState(null);

  const measure = async (root) => {
    const startedAt = Date.now();
    setLive({ startedAt, ...EMPTY });
    const ch = new Channel();
    ch.onmessage = (snap) => setLive({ startedAt, ...snap });
    try {
      const level = await invoke('measure_usage', { root, onProgress: ch });
      setView({ root, trail: [], level, cancelled: !!level.cancelled });
    } catch (e) {
      onToast(`Could not measure ${root}: ${e}`);
    } finally {
      setLive(null);
    }
  };

  const pickFolder = async () => {
    const dir = await open({ directory: true, title: 'Choose a folder to measure' });
    if (dir) measure(dir);
  };

  const go = async (trail) => {
    try {
      const level = await invoke('usage_children', { at: trail.map((t) => t.index) });
      setView((v) => ({ ...v, trail, level }));
    } catch (e) {
      onToast(String(e));
    }
  };

  const progress = live && (
    <ScanProgress
      title="Measuring space usage"
      phase={live.phase}
      pct={null}
      current={live.current}
      onCancel={() => invoke('cancel_usage')}
      stats={[
        ['folder', 'Folders read', live.dirs.toLocaleString()],
        ['file', 'Files', live.found.toLocaleString()],
        ['drive', 'Measured', bytes(live.bytes)],
        ['clock', 'Elapsed', duration(Date.now() - live.startedAt)],
      ]}
    />
  );

  const pickers = (
    <div className="usage-pick">
      {drives.map((d) => (
        <button key={d.path} className="btn" disabled={!!live} onClick={() => measure(d.path)}>
          <Icon name="drive" /> {d.path.slice(0, 2)} <small className="dim">{bytes(d.total - d.free)} used</small>
        </button>
      ))}
      <button className="btn ghost" disabled={!!live} onClick={pickFolder}>
        <Icon name="folderAdd" /> Folder…
      </button>
    </div>
  );

  if (!view) {
    return (
      <div className="caches-intro">
        <Icon name="grid" className="view-icon" />
        <p>
          See what is taking space on a drive or in a folder, biggest first. Measuring only reads; nothing is
          deleted here.
        </p>
        {progress || pickers}
      </div>
    );
  }

  const { level, trail } = view;
  const max = level.children[0]?.bytes || 1;
  return (
    <>
      <div className="filters usage-head">
        {pickers}
      </div>
      {progress}
      <nav className="crumbs" aria-label="Folder path">
        <button className="link" onClick={() => go([])} disabled={trail.length === 0}>
          <Icon name="drive" /> {view.root}
        </button>
        {trail.map((t, i) => (
          <span key={i}>
            <Icon name="chevronRight" />
            <button className="link" onClick={() => go(trail.slice(0, i + 1))} disabled={i === trail.length - 1}>
              {t.name}
            </button>
          </span>
        ))}
        <span className="dim crumb-total">
          {view.cancelled && <><b>Partial</b> · </>}
          {bytes(level.bytes)} · {level.files.toLocaleString()} files · {level.dirs.toLocaleString()} folders
        </span>
      </nav>
      <div className="cache-list usage-list">
        {trail.length > 0 && (
          <div className="usage-row up" onClick={() => go(trail.slice(0, -1))}>
            <Icon name="collapse" /> <span>Up one level</span>
          </div>
        )}
        {level.children.length === 0 && (
          <div className="empty"><span className="icon-label"><Icon name="folder" /> Nothing large here.</span></div>
        )}
        {level.children.map((c, i) => {
          const canOpen = c.kind === 0 && c.dirs + c.files > 0;
          const path = `${level.path.replace(/[\\/]+$/, '')}\\${c.name}`;
          return (
            <div
              key={`${c.name}:${i}`}
              className={`usage-row ${canOpen ? 'open' : ''}`}
              onClick={() => canOpen && go([...trail, { name: c.name, index: i }])}
              title={c.kind === 2 ? 'Files and folders smaller than 1 MB, combined' : path}
            >
              <Icon name={KIND_ICON[c.kind]} />
              <span className="usage-name">{c.name}</span>
              <span className="share" title={`${((c.bytes / (level.bytes || 1)) * 100).toFixed(1)}% of this folder`}>
                <i style={{ width: `${(c.bytes / max) * 100}%` }} />
              </span>
              <span className="r dim">{c.kind === 0 ? `${c.files.toLocaleString()} files` : ''}</span>
              <span className="r size">{bytes(c.bytes)}</span>
              <span className="usage-actions" onClick={(e) => e.stopPropagation()}>
                {c.kind !== 2 && (
                  <button className="icon" title="Show in Explorer" onClick={() => invoke('reveal', { path })}>
                    <Icon name="external" />
                  </button>
                )}
                {c.kind === 0 && (
                  <button className="icon" title="Add to scan targets" onClick={() => onAddTarget(path)}>
                    <Icon name="scan" />
                  </button>
                )}
              </span>
            </div>
          );
        })}
      </div>
      <footer className="bar">
        <span className="dim icon-label">
          <Icon name="info" /> Click a folder to open it. Use <Icon name="scan" /> to look for cleanable project output inside it.
        </span>
        <button className="btn ghost" disabled={!!live} onClick={() => measure(view.root)}>
          <Icon name="refresh" /> Re-measure
        </button>
      </footer>
    </>
  );
}
