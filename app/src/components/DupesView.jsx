import { Icon } from './Icon.jsx';
import { useEffect, useMemo, useState } from 'react';
import { Channel, invoke } from '@tauri-apps/api/core';
import { open, confirm } from '@tauri-apps/plugin-dialog';
import { bytes } from '../lib/format.js';
import { ScanProgress, duration } from './ScanProgress.jsx';
import { normPath } from '../lib/settings.js';

const EMPTY = { steps: 0, step: 0, dirs: 0, found: 0, bytes: 0, phase: '', current: '' };
const MIN_SIZES = [
  [1 << 20, '1 MB'],
  [10 << 20, '10 MB'],
  [100 << 20, '100 MB'],
];
const date = (secs) => (secs ? new Date(secs * 1000).toLocaleDateString() : '');

/**
 * Exact duplicate files (same size, same bytes). Extra copies go to the Recycle Bin.
 * The oldest copy is kept by default, and the backend refuses to remove every copy
 * of a group.
 */
export function DupesView({ onToast, onRecycled }) {
  const [roots, setRoots] = useState([]);
  const [minBytes, setMinBytes] = useState(MIN_SIZES[0][0]);
  const [live, setLive] = useState(null);
  const [result, setResult] = useState(null); // { scanId, groups, cancelled }
  const [chosen, setChosen] = useState(() => new Set());
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    invoke('dupe_default_roots').then(setRoots).catch(() => {});
  }, []);

  const addFolder = async () => {
    const picked = await open({ directory: true, multiple: true, title: 'Choose folders to search' });
    if (!picked) return;
    const list = Array.isArray(picked) ? picked : [picked];
    setRoots((rs) => [...rs, ...list.filter((p) => !rs.some((r) => normPath(r) === normPath(p)))]);
  };

  const find = async () => {
    const startedAt = Date.now();
    setLive({ startedAt, ...EMPTY });
    const ch = new Channel();
    ch.onmessage = (snap) => setLive({ startedAt, ...snap });
    try {
      const res = await invoke('find_duplicates', { roots, minBytes, onProgress: ch });
      setResult(res);
      // Pre-select every copy except the oldest one in each group.
      const pre = new Set();
      for (const g of res.groups) {
        const keep = [...g.files].sort((a, b) => a.modified - b.modified)[0];
        for (const f of g.files) if (f.id !== keep.id) pre.add(f.id);
      }
      setChosen(pre);
    } catch (e) {
      onToast(`Duplicate search failed: ${e}`);
    } finally {
      setLive(null);
    }
  };

  const toggle = (id) =>
    setChosen((s) => {
      const n = new Set(s);
      if (!n.delete(id)) n.add(id);
      return n;
    });

  const groups = result?.groups ?? [];
  const sizeOf = useMemo(() => {
    const m = new Map();
    for (const g of groups) for (const f of g.files) m.set(f.id, g.bytes);
    return m;
  }, [groups]);
  const chosenBytes = [...chosen].reduce((n, id) => n + (sizeOf.get(id) ?? 0), 0);
  const wasted = groups.reduce((n, g) => n + g.bytes * (g.files.length - 1), 0);
  const allPicked = groups.filter((g) => g.files.every((f) => chosen.has(f.id))).length;

  const recycle = async () => {
    const ok = await confirm(
      `Move ${chosen.size} duplicate file(s) (${bytes(chosenBytes)}) to the Recycle Bin?\nYou can restore them from the Recycle Bin.`,
      { title: 'Recycle duplicates', kind: 'warning' },
    );
    if (!ok) return;
    setBusy(true);
    try {
      const rep = await invoke('recycle_duplicates', { scanId: result.scanId, ids: [...chosen] });
      onRecycled(rep.bytes, rep.recycled);
      onToast(
        `Moved ${rep.recycled} file(s), ${bytes(rep.bytes)}, to the Recycle Bin` +
          (rep.errors.length ? ` · ${rep.errors.length} skipped: ${rep.errors[0]}` : ''),
      );
      setResult(null);
      setChosen(new Set());
    } catch (e) {
      onToast(String(e));
    } finally {
      setBusy(false);
    }
  };

  const setup = (
    <div className="dupe-setup">
      <div className="chips">
        {roots.map((r) => (
          <span key={r} className="chip">
            <Icon name="folder" /> <span className="chip-path">{r}</span>
            <button onClick={() => setRoots((rs) => rs.filter((x) => x !== r))} aria-label={`remove ${r}`}><Icon name="close" /></button>
          </span>
        ))}
        <button className="chip add" onClick={addFolder}><Icon name="folderAdd" /> Add folder…</button>
      </div>
      <div className="dupe-actions">
        <label className="filter-field">
          <Icon name="file" />
          <select value={minBytes} onChange={(e) => setMinBytes(Number(e.target.value))} aria-label="Minimum file size">
            {MIN_SIZES.map(([v, l]) => <option key={v} value={v}>Files ≥ {l}</option>)}
          </select>
        </label>
        <button className="btn primary" disabled={roots.length === 0 || !!live || busy} onClick={find}>
          <Icon name="search" /> Find duplicates
        </button>
      </div>
    </div>
  );

  const progress = live && (
    <ScanProgress
      title="Looking for duplicate files"
      phase={live.phase}
      pct={live.steps ? live.step / live.steps : null}
      meterLabel={live.steps ? `Step ${Math.min(live.step + 1, live.steps)} / ${live.steps}` : undefined}
      current={live.current}
      verb={live.step === 0 ? 'Reading' : 'Comparing'}
      onCancel={() => invoke('cancel_duplicates')}
      stats={[
        ['folder', live.step === 0 ? 'Folders read' : 'Files checked', live.dirs.toLocaleString()],
        ['file', live.step === 0 ? 'Files listed' : 'Possible copies', live.found.toLocaleString()],
        ['drive', live.step === 0 ? 'Listed size' : 'Possible waste', bytes(live.bytes)],
        ['clock', 'Elapsed', duration(Date.now() - live.startedAt)],
      ]}
    />
  );

  if (!result) {
    return (
      <div className="caches-intro wide">
        <Icon name="layers" className="view-icon" />
        <p>
          Find files with exactly the same contents. Each file is compared byte for byte. Extra copies go to the
          Recycle Bin, and one copy of every file always stays.
        </p>
        {progress || setup}
      </div>
    );
  }

  return (
    <>
      <div className="filters">{setup}</div>
      {progress}
      <div className="cache-list">
        {groups.length === 0 && (
          <div className="empty"><span className="icon-label"><Icon name="check" /> No duplicates found{result.cancelled ? ' before you cancelled' : ''}.</span></div>
        )}
        {groups.map((g, gi) => (
          <section key={gi} className="dupe-group">
            <header>
              <Icon name="layers" /> <b>{g.files.length} copies</b> · {bytes(g.bytes)} each
              <span className="dim"> · {bytes(g.bytes * (g.files.length - 1))} wasted</span>
              {g.files.every((f) => chosen.has(f.id)) && (
                <span className="err icon-label"><Icon name="warning" /> Every copy selected — keep at least one</span>
              )}
            </header>
            {g.files.map((f) => (
              <label key={f.id} className={`cache dupe-file ${chosen.has(f.id) ? 'sel' : ''}`}>
                <input type="checkbox" checked={chosen.has(f.id)} onChange={() => toggle(f.id)} />
                <div className="main"><div className="path" title={f.path}>{f.path}</div></div>
                <span className="r dim">{date(f.modified)}</span>
                <button className="icon" title="Show in Explorer" onClick={(e) => { e.preventDefault(); invoke('reveal', { path: f.path }); }}>
                  <Icon name="external" />
                </button>
              </label>
            ))}
          </section>
        ))}
      </div>
      <footer className="bar">
        <span className="dim icon-label">
          <Icon name="info" /> {groups.length} groups · {bytes(wasted)} in extra copies · the oldest copy is kept by default
        </span>
        <button className="btn danger" disabled={busy || chosen.size === 0 || allPicked > 0} onClick={recycle}>
          <Icon name={busy ? 'activity' : 'trash'} />
          {busy ? 'Working…' : `Recycle ${chosen.size} · ${bytes(chosenBytes)}`}
        </button>
      </footer>
    </>
  );
}
