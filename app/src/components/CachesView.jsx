import { Icon, TIER_ICONS } from './Icon.jsx';
import { useState } from 'react';
import { Channel, invoke } from '@tauri-apps/api/core';
import { bytes } from '../lib/format.js';
import { ConfirmDialog } from './ConfirmDialog.jsx';
import { ScanProgress, duration } from './ScanProgress.jsx';

// The last measurement is remembered so the tab opens with numbers. Cleaning works by
// cache id and re-reads every folder, so an old list cannot delete the wrong thing.
const SAVED_KEY = 'devclean.caches.v1';
const loadSaved = () => {
  try {
    return JSON.parse(localStorage.getItem(SAVED_KEY)) ?? null;
  } catch {
    return null;
  }
};
const ago = (ms) => {
  const m = Math.round((Date.now() - ms) / 60000);
  return m < 1 ? 'just now' : m < 60 ? `${m} min ago` : m < 1440 ? `${Math.round(m / 60)} h ago` : `${Math.round(m / 1440)} days ago`;
};

const EMPTY = { steps: 0, step: 0, dirs: 0, found: 0, bytes: 0, phase: '', current: '' };

/** Invoke a progress-streaming command; snapshots land in `setLive`. */
const withProgress = (cmd, args, setLive) => {
  const ch = new Channel();
  ch.onmessage = setLive;
  return invoke(cmd, { ...args, onProgress: ch });
};

export function CachesView({ onToast, onCleaned, onCleaningChange }) {
  // null = not detected yet; [] = detected, none found.
  const [saved] = useState(loadSaved);
  const [caches, setCaches] = useState(saved?.caches ?? null);
  const [measuredAt, setMeasuredAt] = useState(saved?.at ?? null);
  const [busy, setBusy] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [overrides, setOverrides] = useState(() => new Map());
  // Live snapshot of the running detect/clean: { kind, startedAt, ...Snapshot }.
  const [live, setLive] = useState(null);
  const begin = (kind) => {
    const startedAt = Date.now();
    setLive({ kind, startedAt, ...EMPTY });
    return (snap) => setLive({ kind, startedAt, ...snap });
  };

  const isSelected = (c) => overrides.get(c.id) ?? c.tier !== 'heavy';
  const chosen = (caches ?? []).filter(isSelected);
  const chosenBytes = chosen.reduce((n, c) => n + c.bytes, 0);

  // Detection runs on click, not on mount: sizing every cache costs a few seconds of
  // disk I/O the user didn't ask for yet.
  const measure = async () => {
    const list = await withProgress('list_caches', {}, begin('detect'));
    const at = Date.now();
    setCaches(list);
    setMeasuredAt(at);
    localStorage.setItem(SAVED_KEY, JSON.stringify({ at, caches: list }));
    setOverrides(new Map());
  };

  const detect = async () => {
    setBusy(true);
    try {
      await measure();
    } catch (e) {
      onToast(`Could not measure caches: ${e}`);
    } finally {
      setLive(null);
      setBusy(false);
    }
  };

  const clean = async () => {
    setBusy(true);
    onCleaningChange?.(true);
    try {
      const results = await withProgress('clean_caches', { ids: chosen.map((c) => c.id) }, begin('clean'));
      const freed = results.reduce((n, r) => n + r.freed, 0);
      const name = (id) => caches?.find((c) => c.id === id)?.name ?? id;
      const failed = results.filter((r) => r.errors.length > 0);
      onCleaned(freed, results.length);
      onToast(
        `Freed ${bytes(freed)} from caches` +
          (failed.length ? ` · ${failed.length} with problems: ${failed.map((r) => `${name(r.id)} (${r.errors[0]})`).join('; ')}` : ''),
      );
      onCleaningChange?.(false);
      await measure();
    } catch (e) {
      onToast(`Cache cleanup failed: ${e}`);
    } finally {
      onCleaningChange?.(false);
      setLive(null);
      setBusy(false);
    }
  };

  const progressCard = live && (
    <ScanProgress
      title={live.kind === 'clean' ? 'Cleaning caches' : 'Measuring caches'}
      phase={live.phase ? (live.kind === 'clean' ? `Running: ${live.phase}` : live.phase) : ''}
      pct={live.steps ? live.step / live.steps : null}
      meterLabel={live.steps ? `${live.step} / ${live.steps} caches` : undefined}
      current={live.current}
      verb={live.kind === 'clean' ? 'Cleaning' : 'Reading'}
      stats={
        live.kind === 'clean'
          ? [
              ['broom', 'Freed', bytes(live.bytes)],
              ['file', 'Files removed', live.found.toLocaleString()],
              ['clock', 'Elapsed', duration(Date.now() - live.startedAt)],
            ]
          : [
              ['folder', 'Folders read', live.dirs.toLocaleString()],
              ['archive', 'Caches found', live.found.toLocaleString()],
              ['drive', 'Total size', bytes(live.bytes)],
              ['clock', 'Elapsed', duration(Date.now() - live.startedAt)],
            ]
      }
    />
  );

  if (caches === null) {
    return (
      <div className="caches-intro">
        <Icon name="archive" className="view-icon" />
        <p>
          Global package-manager and toolchain caches (npm, pnpm, Cargo, NuGet, Gradle, pip, Go, Playwright…).
          Everything here re-downloads on demand.
        </p>
        {progressCard || (
          <button className="btn primary" onClick={detect} disabled={busy}>
            <Icon name="search" /> Detect caches
          </button>
        )}
      </div>
    );
  }

  return (
    <>
      {progressCard}
      <div className="cache-list">
        {caches.length === 0 && <div className="empty"><span className="icon-label"><Icon name="archive" /> No caches found.</span></div>}
        {caches.map((c) => (
          <label key={c.id} className={`cache ${isSelected(c) ? 'sel' : ''}`}>
            <input
              type="checkbox"
              checked={isSelected(c)}
              onChange={(e) => setOverrides((m) => new Map(m).set(c.id, e.target.checked))}
            />
            <div className="main">
              <div className="name">
                <span className={`badge ${c.tier}`}><Icon name={TIER_ICONS[c.tier]} />{c.tier}</span>
                <b>{c.name}</b>
                <span className="eco">{c.method}</span>
              </div>
              <div className="path">{c.note || c.paths.join(' · ')}</div>
            </div>
            <span className="r size">{bytes(c.bytes)}</span>
          </label>
        ))}
      </div>
      <footer className="bar">
        <button className="btn ghost" onClick={detect} disabled={busy}>
          <Icon name="refresh" /> Re-measure
        </button>
        {measuredAt && <span className="dim">Measured {ago(measuredAt)}</span>}
        <button className="btn danger" disabled={busy || chosen.length === 0} onClick={() => setConfirming(true)}>
          <Icon name={busy ? 'activity' : 'broom'} />
          {busy ? 'Working…' : `Clean ${bytes(chosenBytes)}`}
        </button>
      </footer>
      {confirming && (
        <ConfirmDialog
          items={chosen.map((c) => ({
            id: c.id,
            bytes: c.bytes,
            tier: c.tier,
            path: c.name,
            restore: c.note || c.method,
          }))}
          onConfirm={() => {
            setConfirming(false);
            clean();
          }}
          onClose={() => setConfirming(false)}
        />
      )}
    </>
  );
}
