import { Icon } from './Icon.jsx';
import { useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { bytes } from '../lib/format.js';
import { ConfirmDialog } from './ConfirmDialog.jsx';

const groups = [
  { kind: 'temp', icon: 'file', label: 'Temporary files', detail: 'User Temp older than 24 hours and Windows Temp older than seven days.' },
  { kind: 'installer', icon: 'download', label: 'Downloaded installers', detail: 'Review possible installers at least seven days old. Selected files move to the Recycle Bin.' },
  { kind: 'shaderCache', icon: 'cpu', label: 'Graphics cache', detail: 'DirectX cache files older than 24 hours. Games may take longer to load while shaders rebuild.' },
  { kind: 'recycleBin', icon: 'trash', label: 'Recycle Bin', detail: 'Empty all drives for the current user.' },
];

export function CleanupView({ cleaning, projectDeleting, onCleaning, onCleaned }) {
  const [scan, setScan] = useState(null);
  const [scanning, setScanning] = useState(false);
  const [selected, setSelected] = useState(() => new Set());
  const [confirming, setConfirming] = useState(false);
  const [result, setResult] = useState(null);
  const [error, setError] = useState(null);
  const chosen = scan?.items.filter((item) => selected.has(item.id)) ?? [];
  const installers = chosen.filter((item) => item.kind === 'installer');
  const toRecycle = installers.reduce((sum, item) => sum + item.size.bytes, 0);
  const permanent = chosen.filter((item) => item.kind !== 'installer');
  const toFree = permanent.reduce((sum, item) => sum + item.size.bytes, 0);
  const includesBin = chosen.some((item) => item.kind === 'recycleBin');
  const includesInstallers = installers.length > 0;
  const onlyInstallers = includesInstallers && permanent.length === 0;
  const onlyBin = includesBin && chosen.length === 1;
  const canSelectTemp = scan?.items.some((item) => item.kind === 'temp' && !selected.has(item.id));
  const busy = scanning || cleaning;

  const openRecycleBin = () => invoke('open_recycle_bin').catch((err) => setError(String(err)));

  const scanCleanup = async () => {
    setScanning(true);
    setError(null);
    setResult(null);
    setScan(null);
    setSelected(new Set());
    try {
      setScan(await invoke('scan_cleanup'));
    } catch (err) {
      setError(String(err));
    } finally {
      setScanning(false);
    }
  };

  const clean = async () => {
    setConfirming(false);
    onCleaning(true);
    setError(null);
    setSelected(new Set());
    try {
      const report = await invoke('run_cleanup', { scanId: scan.scanId, ids: chosen.map((item) => item.id) });
      setResult(report);
      onCleaned();
      try {
        setScan(await invoke('scan_cleanup'));
      } catch (err) {
        setScan(null);
        setError(String(err));
      }
    } catch (err) {
      setScan(null);
      setError(String(err));
    } finally {
      onCleaning(false);
    }
  };

  const toggle = (id, checked) => {
    setSelected((previous) => {
      const next = new Set(previous);
      if (checked) next.add(id);
      else next.delete(id);
      return next;
    });
  };

  const summary = (
    <>
      {error && <p className="err" role="alert"><Icon name="warning" /> {error}</p>}
      {result && (
        <div className="cleanup-result" role="status">
          {(result.files > 0 || !result.recycled) && (
            <p><Icon name="check" /> <strong>Deleted {result.files.toLocaleString()} items · {bytes(result.freed)} freed</strong></p>
          )}
          {result.recycled > 0 && (
            <p>
              <Icon name="archive" /> <strong>Moved {result.recycled.toLocaleString()} to the Recycle Bin</strong>{' '}
              <button className="btn ghost" onClick={openRecycleBin}><Icon name="external" /> Open Recycle Bin</button>
            </p>
          )}
          {result.errors.length > 0 && (
            <details>
              <summary><Icon name="warning" /> {result.errors.length} cleanup {result.errors.length === 1 ? 'issue' : 'issues'}</summary>
              <ul>{result.errors.slice(0, 10).map((message, i) => <li key={i}>{message}</li>)}</ul>
              {result.errors.length > 10 && <p>Showing the first 10 issues.</p>}
            </details>
          )}
        </div>
      )}
    </>
  );

  if (!scan) {
    return (
      <div className="caches-intro">
        <Icon name="broom" className="view-icon" />
        <p>Preview old temporary files, downloaded installers, the DirectX shader cache, and the Recycle Bin.</p>
        {summary}
        <button className="btn primary" disabled={busy} onClick={scanCleanup}>
          <Icon name={scanning ? 'activity' : 'scan'} />
          {scanning ? 'Scanning…' : 'Scan for cleanup'}
        </button>
      </div>
    );
  }

  return (
    <>
      <div className="cache-list">
        {summary}
        {scan.notices.length > 0 && (
          <div className="cleanup-result dim">{scan.notices.map((notice) => <p key={notice}><Icon name="info" /> {notice}</p>)}</div>
        )}
        {scan.items.length === 0 && <div className="empty"><span className="icon-label"><Icon name="broom" /> No eligible cleanup items found.</span></div>}
        {groups.map(({ kind, icon, label, detail }) => {
          const items = scan.items.filter((item) => item.kind === kind).sort((a, b) => b.size.bytes - a.size.bytes);
          if (!items.length) return null;
          const conflict = (kind === 'installer' && includesBin) || (kind === 'recycleBin' && includesInstallers);
          return (
            <section key={kind} className="cleanup-section" aria-label={label}>
              <div className="cleanup-group">
                <div>
                  <h2 className="icon-label"><Icon name={icon} /> {label}</h2>
                  <p className="dim">{conflict ? 'Move installers and empty the Recycle Bin in separate runs.' : detail}</p>
                </div>
                {kind === 'recycleBin' && <button className="btn ghost" onClick={openRecycleBin}><Icon name="external" /> Open Recycle Bin</button>}
              </div>
              {items.map((item) => (
                <div key={item.id} className={`cache cleanup-item ${selected.has(item.id) ? 'sel' : ''}`}>
                  <input
                    type="checkbox"
                    id={`cleanup-item-${item.id}`}
                    checked={selected.has(item.id)}
                    disabled={busy || conflict}
                    onChange={(event) => toggle(item.id, event.target.checked)}
                  />
                  <label className="main" htmlFor={`cleanup-item-${item.id}`}>
                    <div className="name"><Icon name={icon} /> <b>{item.name}</b></div>
                    <div className="path" title={item.path}>
                      {item.path}
                      {kind !== 'installer' && ` · ${item.size.files.toLocaleString()} ${kind === 'recycleBin' ? 'items' : 'files'}`}
                    </div>
                  </label>
                  <div className="cleanup-item-actions">
                    {kind === 'installer' && (
                      <button
                        className="btn ghost"
                        aria-label={`Show ${item.name} in Explorer`}
                        onClick={() => invoke('reveal', { path: item.path }).catch((err) => setError(String(err)))}
                      >
                        <Icon name="external" /> Show in Explorer
                      </button>
                    )}
                    <span className="r size">{bytes(item.size.bytes)}</span>
                  </div>
                </div>
              ))}
            </section>
          );
        })}
      </div>
      <footer className="bar">
        <div className="cleanup-bar-actions">
          <button className="btn ghost" disabled={busy} onClick={scanCleanup}><Icon name="refresh" /> Scan again</button>
          <button className="btn ghost" disabled={busy || !canSelectTemp} onClick={() => setSelected((current) =>
            new Set([...current, ...scan.items.filter((item) => item.kind === 'temp').map((item) => item.id)]))}>
            <Icon name="checkSquare" /> Select temporary files
          </button>
          {chosen.length > 0 && <button className="btn ghost" disabled={busy} onClick={() => setSelected(new Set())}><Icon name="close" /> Clear selection</button>}
        </div>
        <div className="cleanup-bar-actions">
          {permanent.length > 0 && <span className="icon-label"><Icon name="drive" /> {bytes(toFree)} to free</span>}
          {includesInstallers && <span className="icon-label"><Icon name="trash" /> {bytes(toRecycle)} to Recycle Bin</span>}
          <button className={`btn ${onlyInstallers ? 'primary' : 'danger'}`} disabled={busy || projectDeleting || !chosen.length} onClick={() => setConfirming(true)}>
            <Icon name={cleaning ? 'activity' : onlyInstallers ? 'trash' : 'broom'} />
            {cleaning ? 'Cleaning…' : onlyInstallers ? 'Move to Recycle Bin' : 'Review cleanup'}
          </button>
        </div>
      </footer>
      {confirming && (
        <ConfirmDialog
          items={chosen.map((item) => ({
            id: item.id,
            path: item.name,
            bytes: item.size.bytes,
            restore: item.kind === 'installer' ? 'Move to Recycle Bin' : 'Delete permanently',
          }))}
          title={onlyInstallers ? 'Move installers to the Recycle Bin' : onlyBin ? 'Empty the Recycle Bin' : 'Review cleanup'}
          warning={onlyInstallers
            ? 'Restore moved installers from the Recycle Bin if you need them later. Moving them keeps their disk space in use.'
            : includesBin
              ? 'The Recycle Bin on all drives and any other selected files will be permanently deleted.'
              : includesInstallers
                ? 'Installers will move to the Recycle Bin. Temporary files and shader caches in this selection will be permanently deleted.'
                : 'Selected temporary files and shader caches will be permanently deleted.'}
          actionLabel={onlyInstallers ? 'Move to Recycle Bin' : onlyBin ? 'Empty Recycle Bin' : 'Confirm cleanup'}
          danger={!onlyInstallers}
          onConfirm={clean}
          onClose={() => setConfirming(false)}
        />
      )}
    </>
  );
}
