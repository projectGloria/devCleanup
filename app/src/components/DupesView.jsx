import { Icon } from './Icon.jsx';
import { useDeferredValue, useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { confirm } from '@tauri-apps/plugin-dialog';
import { bytes } from '../lib/format.js';
import { ScanProgress, duration } from './ScanProgress.jsx';
import { VirtualList } from './VirtualList.jsx';
import { MIN_SIZES } from '../hooks/useDupes.js';

const KEEP_RULES = [
  ['oldest', 'Keep oldest'],
  ['newest', 'Keep newest'],
  ['shortest', 'Keep shortest path'],
];
const ROW_H = 38;
const date = (secs) => (secs ? new Date(secs * 1000).toLocaleDateString() : '');

function pickKeep(files, rule) {
  const sorted = [...files].sort((a, b) => {
    if (rule === 'newest') return b.modified - a.modified || a.path.length - b.path.length;
    if (rule === 'shortest') return a.path.length - b.path.length || a.modified - b.modified;
    return a.modified - b.modified || a.path.length - b.path.length;
  });
  return sorted[0];
}

function buildSelection(groups, rule) {
  const pre = new Set();
  for (const g of groups) {
    const keep = pickKeep(g.files, rule);
    for (const f of g.files) if (f.id !== keep.id) pre.add(f.id);
  }
  return pre;
}

/**
 * Exact duplicate files (same size, same bytes). Targets are chosen in the top bar
 * and scanned with the main Scan button. Extra copies go to the Recycle Bin, and
 * one copy of every group always stays.
 */
export function DupesView({ dupes, onToast, onRecycled, onBusyChange }) {
  const { minBytes, setMinBytes, live, result, cancel, clear } = dupes;
  const [keepRule, setKeepRule] = useState('oldest');
  const [query, setQuery] = useState('');
  const [chosen, setChosen] = useState(() => new Set());
  const [busy, setBusy] = useState(false);

  // Apply the active keep rule whenever a new scan finishes.
  useEffect(() => {
    if (result?.groups?.length) {
      setChosen(buildSelection(result.groups, keepRule));
    } else {
      setChosen(new Set());
    }
    // Only reset selection when a new scan result arrives, not on keepRule edits (handled below).
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [result]);

  const applyKeepRule = (rule) => {
    setKeepRule(rule);
    if (result?.groups?.length) setChosen(buildSelection(result.groups, rule));
  };

  const toggle = (id) =>
    setChosen((s) => {
      const n = new Set(s);
      if (!n.delete(id)) n.add(id);
      return n;
    });

  const groups = result?.groups ?? [];
  const dQuery = useDeferredValue(query);
  const visibleGroups = useMemo(() => {
    const q = dQuery.trim().toLowerCase();
    if (!q) return groups;
    return groups.filter((g) => g.files.some((f) => f.path.toLowerCase().includes(q)));
  }, [groups, dQuery]);

  // Flatten groups into fixed-height rows so thousands of duplicate groups stay smooth.
  const rows = useMemo(() => {
    const out = [];
    for (let gi = 0; gi < visibleGroups.length; gi++) {
      const g = visibleGroups[gi];
      out.push({ kind: 'header', group: g, key: `h:${gi}` });
      for (const f of g.files) out.push({ kind: 'file', group: g, file: f, key: `f:${f.id}` });
    }
    return out;
  }, [visibleGroups]);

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
      `Move ${chosen.size.toLocaleString()} duplicate file(s) (${bytes(chosenBytes)}) to the Recycle Bin?\nYou can restore them from the Recycle Bin.`,
      { title: 'Recycle duplicates', kind: 'warning' },
    );
    if (!ok) return;
    setBusy(true);
    onBusyChange?.(true);
    try {
      const rep = await invoke('recycle_duplicates', { scanId: result.scanId, ids: [...chosen] });
      onRecycled(rep.bytes, rep.recycled);
      onToast(
        `Moved ${rep.recycled.toLocaleString()} file(s), ${bytes(rep.bytes)}, to the Recycle Bin` +
          (rep.errors.length ? ` · ${rep.errors.length} skipped: ${rep.errors[0]}` : ''),
      );
      clear();
      setChosen(new Set());
    } catch (e) {
      onToast(String(e));
    } finally {
      setBusy(false);
      onBusyChange?.(false);
    }
  };

  const sizeSelect = (
    <label className="filter-field">
      <Icon name="file" />
      <select
        value={minBytes}
        disabled={!!live || busy}
        onChange={(e) => setMinBytes(Number(e.target.value))}
        aria-label="Minimum file size"
      >
        {MIN_SIZES.map(([v, l]) => (
          <option key={v} value={v}>
            Files ≥ {l}
          </option>
        ))}
      </select>
    </label>
  );

  const progress = live && (
    <ScanProgress
      title="Looking for duplicate files"
      phase={live.phase}
      pct={live.steps ? live.step / live.steps : null}
      meterLabel={live.steps ? `Step ${Math.min(live.step + 1, live.steps)} / ${live.steps}` : undefined}
      current={live.current}
      verb={live.step === 0 ? 'Reading' : 'Comparing'}
      onCancel={cancel}
      cancelLabel={live.step >= 2 && live.found > 0 ? 'Stop & show results' : 'Stop here'}
      stats={[
        ['folder', live.step === 0 ? 'Folders read' : 'Files checked', live.dirs.toLocaleString()],
        ['file', live.step === 0 ? 'Files listed' : live.step >= 2 ? 'Confirmed copies' : 'Possible copies', live.found.toLocaleString()],
        ['drive', live.step === 0 ? 'Listed size' : live.step >= 2 ? 'Confirmed waste' : 'Possible waste', bytes(live.bytes)],
        ['clock', 'Elapsed', duration(Date.now() - live.startedAt)],
      ]}
    />
  );

  if (!result) {
    return (
      <div className="caches-intro wide">
        <Icon name="layers" className="view-icon" />
        <p>
          Find files with exactly the same contents. Pick drives or folders above, then click <b>Scan</b>. Each match
          is verified byte for byte, extra copies go to the Recycle Bin, and one copy always stays.
        </p>
        {progress || <div className="dupe-actions">{sizeSelect}</div>}
      </div>
    );
  }

  return (
    <>
      <div className="filters dupe-toolbar">
        {sizeSelect}
        {groups.length > 0 && (
          <>
            <div className="filter-field search">
              <Icon name="search" />
              <input
                type="search"
                placeholder="Filter duplicates by name or path…"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </div>
            <label className="filter-field">
              <Icon name="layers" />
              <select value={keepRule} onChange={(e) => applyKeepRule(e.target.value)} aria-label="Which copy to keep">
                {KEEP_RULES.map(([v, l]) => (
                  <option key={v} value={v}>
                    {l}
                  </option>
                ))}
              </select>
            </label>
            {chosen.size > 0 && (
              <button className="btn ghost" disabled={busy} onClick={() => setChosen(new Set())}>
                <Icon name="close" /> Clear selection
              </button>
            )}
          </>
        )}
      </div>
      {progress}
      {!live && (
        <VirtualList
          items={rows}
          rowHeight={ROW_H}
          empty={
            <span className="icon-label">
              <Icon name={query ? 'search' : 'check'} />{' '}
              {query
                ? 'No duplicate files match that filter.'
                : result.cancelled
                  ? 'Stopped early before any duplicates were confirmed.'
                  : 'No duplicates found.'}
            </span>
          }
          renderRow={(row, top) => {
            if (row.kind === 'header') {
              const g = row.group;
              const warn = g.files.every((f) => chosen.has(f.id));
              return (
                <div key={row.key} className="dupe-vhead" style={{ top, height: ROW_H }}>
                  <Icon name="layers" /> <b>{g.files.length} copies</b> · {bytes(g.bytes)} each
                  <span className="dim"> · {bytes(g.bytes * (g.files.length - 1))} wasted</span>
                  {warn && (
                    <span className="err icon-label">
                      <Icon name="warning" /> Every copy selected — keep at least one
                    </span>
                  )}
                </div>
              );
            }
            const f = row.file;
            const sel = chosen.has(f.id);
            return (
              <label key={row.key} className={`dupe-vrow ${sel ? 'sel' : ''}`} style={{ top, height: ROW_H }}>
                <input type="checkbox" checked={sel} onChange={() => toggle(f.id)} />
                <span className="path" title={f.path}>
                  {f.path}
                </span>
                <span className={`dupe-badge ${sel ? 'rm' : 'keep'}`}>{sel ? 'Recycle' : 'Keep'}</span>
                <span className="r dim">{date(f.modified)}</span>
                <button
                  className="icon"
                  title="Show in Explorer"
                  onClick={(e) => {
                    e.preventDefault();
                    invoke('reveal', { path: f.path });
                  }}
                >
                  <Icon name="external" />
                </button>
              </label>
            );
          }}
        />
      )}
      <footer className="bar">
        <span className="dim icon-label">
          <Icon name="info" />{' '}
          {result.cancelled && groups.length > 0 && (
            <>
              <b>Stopped early</b> ·{' '}
            </>
          )}
          {query
            ? `${visibleGroups.length.toLocaleString()} of ${groups.length.toLocaleString()} groups`
            : `${groups.length.toLocaleString()} groups`}{' '}
          · {bytes(wasted)} in extra copies · {KEEP_RULES.find(([v]) => v === keepRule)?.[1].toLowerCase()}
        </span>
        <button className="btn danger" disabled={busy || !!live || chosen.size === 0 || allPicked > 0} onClick={recycle}>
          <Icon name={busy ? 'activity' : 'trash'} />
          {busy ? 'Working…' : `Recycle ${chosen.size.toLocaleString()} · ${bytes(chosenBytes)}`}
        </button>
      </footer>
    </>
  );
}
