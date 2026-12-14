import { Icon } from './Icon.jsx';
import { useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { bytes } from '../lib/format.js';
import { normPath } from '../lib/settings.js';

const KIND_LABEL = { projects: 'Project folders', caches: 'Global caches', cleanup: 'PC Cleanup', duplicates: 'Duplicates' };
const CHECKS = [0, 6, 12, 24, 72, 168];
const checkLabel = (h) => (h === 0 ? 'Never' : h < 24 ? `Every ${h} hours` : h === 24 ? 'Every day' : h === 168 ? 'Every week' : `Every ${h / 24} days`);

export function SettingsView({ settings, update, history, clearHistory, onToast, onCheckNow }) {
  const [autostart, setAutostart] = useState(null);
  useEffect(() => {
    invoke('get_autostart').then(setAutostart).catch(() => setAutostart(false));
  }, []);

  const toggleAutostart = async (on) => {
    try {
      await invoke('set_autostart', { enabled: on });
      setAutostart(on);
    } catch (e) {
      onToast(`Could not change the startup setting: ${e}`);
    }
  };

  const addExclude = async () => {
    const picked = await open({ directory: true, multiple: true, title: 'Folders devCleanup must never touch' });
    if (!picked) return;
    const list = Array.isArray(picked) ? picked : [picked];
    update((s) => ({ excludes: [...s.excludes, ...list.filter((p) => !s.excludes.some((e) => normPath(e) === normPath(p)))] }));
  };

  const totals = useMemo(() => {
    const by = {};
    let all = 0;
    for (const h of history) {
      by[h.kind] = (by[h.kind] ?? 0) + h.bytes;
      all += h.bytes;
    }
    return { by, all };
  }, [history]);

  return (
    <div className="settings">
      <section>
        <h2><Icon name="shield" /> Never touch</h2>
        <p className="dim">Project scans skip these folders and everything inside them.</p>
        <div className="chips">
          {settings.excludes.length === 0 && <span className="dim">No exclusions yet. You can also use the shield button on any result.</span>}
          {settings.excludes.map((p) => (
            <span key={p} className="chip">
              <Icon name="shield" /> <span className="chip-path">{p}</span>
              <button onClick={() => update((s) => ({ excludes: s.excludes.filter((e) => e !== p) }))} aria-label={`remove ${p}`}>
                <Icon name="close" />
              </button>
            </span>
          ))}
          <button className="chip add" onClick={addExclude}><Icon name="folderAdd" /> Add folder…</button>
        </div>
      </section>

      <section>
        <h2><Icon name="clock" /> Background checks</h2>
        <label className="setting">
          <input type="checkbox" checked={!!autostart} disabled={autostart === null} onChange={(e) => toggleAutostart(e.target.checked)} />
          <span>Start with Windows <small className="dim">(in the tray, without opening a window)</small></span>
        </label>
        <label className="setting">
          <input type="checkbox" checked={settings.closeToTray} onChange={(e) => update({ closeToTray: e.target.checked })} />
          <span>Closing the window keeps devCleanup in the tray</span>
        </label>
        <label className="setting">
          <input type="checkbox" checked={settings.scanOnLaunch} onChange={(e) => update({ scanOnLaunch: e.target.checked })} />
          <span>Scan the saved targets when the window opens</span>
        </label>
        <div className="setting">
          <span>Check for reclaimable space</span>
          <select value={settings.checkHours} onChange={(e) => update({ checkHours: Number(e.target.value) })}>
            {CHECKS.map((h) => <option key={h} value={h}>{checkLabel(h)}</option>)}
          </select>
          <span>and notify above</span>
          <select value={settings.notifyGb} onChange={(e) => update({ notifyGb: Number(e.target.value) })}>
            {[1, 2, 5, 10, 25].map((g) => <option key={g} value={g}>{g} GB</option>)}
          </select>
          <button className="btn ghost" onClick={onCheckNow}><Icon name="search" /> Check now</button>
        </div>
        <p className="dim">
          Checks measure safe global caches and PC Cleanup items, then send a notification. They never delete anything.
        </p>
      </section>

      <section>
        <h2><Icon name="broom" /> Space freed <b className="total">{bytes(totals.all)}</b></h2>
        <div className="history-totals">
          {Object.entries(KIND_LABEL).map(([k, l]) => (
            <span key={k}>{l} <b>{bytes(totals.by[k] ?? 0)}</b></span>
          ))}
        </div>
        <div className="history">
          {history.length === 0 && <span className="dim">Nothing cleaned yet.</span>}
          {history.slice(0, 50).map((h) => (
            <div key={h.at} className="history-row">
              <span className="dim">{new Date(h.at).toLocaleString()}</span>
              <span>{KIND_LABEL[h.kind] ?? h.kind}{h.count ? ` · ${h.count.toLocaleString()} items` : ''}</span>
              <span className="r size">{bytes(h.bytes)}</span>
            </div>
          ))}
        </div>
        {history.length > 0 && (
          <button className="link" onClick={clearHistory}><Icon name="trash" /> Clear history</button>
        )}
      </section>
    </div>
  );
}
