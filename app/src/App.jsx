import { Icon } from './components/Icon.jsx';
import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { confirm } from '@tauri-apps/plugin-dialog';
import { useScan } from './hooks/useScan.js';
import { useDupes } from './hooks/useDupes.js';
import { useDrives } from './hooks/useDrives.js';
import { useDelete } from './hooks/useDelete.js';
import { TitleBar } from './components/TitleBar.jsx';
import { TargetBar } from './components/TargetBar.jsx';
import { ProjectsView } from './components/ProjectsView.jsx';
import { CachesView } from './components/CachesView.jsx';
import { CleanupView } from './components/CleanupView.jsx';
import { ConfirmDialog } from './components/ConfirmDialog.jsx';
import { DeletePanel } from './components/DeletePanel.jsx';
import { UsageView } from './components/UsageView.jsx';
import { DupesView } from './components/DupesView.jsx';
import { SettingsView } from './components/SettingsView.jsx';
import { useHistory, useSettings, isUnder, normPath } from './lib/settings.js';
import { bytes } from './lib/format.js';
import appIcon from '../src-tauri/icons/32x32.png';

// Free-space re-read cadence while files are being removed. GetDiskFreeSpaceExW is a
// cheap kernel query, so twice a second is nothing — and it makes the drive meters move.
const DRIVE_POLL_MS = 500;
const GB = 1024 ** 3;
const LAST_CHECK_KEY = 'devclean.lastCheck';
// Scheduled checks compare against the last run time, so a restart does not reset them.
const CHECK_TICK_MS = 10 * 60 * 1000;

export default function App() {
  const [settings, updateSettings] = useSettings();
  const { history, record, clear: clearHistory } = useHistory();
  const roots = settings.roots;
  const setRoots = useCallback(
    (next) => updateSettings((s) => ({ roots: typeof next === 'function' ? next(s.roots) : next })),
    [updateSettings],
  );
  const [tab, setTab] = useState('projects');
  const [pending, setPending] = useState(null); // items awaiting confirmation
  const [panelHidden, setPanelHidden] = useState(false);
  const [toast, setToast] = useState(null);
  const [pcCleaning, setPcCleaning] = useState(false);
  const [cacheCleaning, setCacheCleaning] = useState(false);
  const [dupesRecycling, setDupesRecycling] = useState(false);
  const { items, scanId, progress, start, cancel, removeIds } = useScan();
  const dupes = useDupes(setToast);
  const { drives, baseline, refresh: refreshDrives } = useDrives();
  const { job, start: startDelete, clear: clearDelete } = useDelete();

  const deleting = job !== null && job.phase !== 'done';
  const deletingRef = useRef(false);
  deletingRef.current = deleting || pcCleaning || cacheCleaning || dupesRecycling;
  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const freedTotal = history.reduce((n, h) => n + h.bytes, 0);

  // Ask before quitting while something is being deleted. Shared by every exit path.
  const confirmExit = useCallback(
    () =>
      confirm('A cleanup is still running.\nClosing now stops it partway. Are you sure you want to exit?', {
        title: 'Exit devCleanup?',
        kind: 'warning',
      }),
    [],
  );

  // Measure-only check; it never deletes. `always` notifies even below the threshold.
  const runCheck = useCallback(async (always) => {
    try {
      const r = await invoke('quick_check');
      localStorage.setItem(LAST_CHECK_KEY, String(Date.now()));
      const total = r.caches + r.cleanup;
      if (always || total >= settingsRef.current.notifyGb * GB) {
        await invoke('notify', {
          title: total > 0 ? `${bytes(total)} can be cleaned` : 'Nothing to clean',
          body: `Global caches ${bytes(r.caches)} · PC Cleanup ${bytes(r.cleanup)}. Open devCleanup to review.`,
        });
      }
    } catch (e) {
      if (always) setToast(`Check failed: ${e}`);
    }
  }, []);

  useEffect(() => {
    if (!settings.checkHours) return;
    const due = () => {
      const last = Number(localStorage.getItem(LAST_CHECK_KEY)) || 0;
      if (Date.now() - last >= settings.checkHours * 3600 * 1000 && !deletingRef.current) runCheck(false);
    };
    due();
    const t = setInterval(due, CHECK_TICK_MS);
    return () => clearInterval(t);
  }, [settings.checkHours, runCheck]);

  // Tray menu: "Check" and "Quit" are decided here so Quit passes the same prompt.
  useEffect(() => {
    const subs = [
      listen('tray-check', () => runCheck(true)),
      listen('tray-quit', async () => {
        if (!deletingRef.current || (await confirmExit())) invoke('quit_app');
      }),
    ];
    return () => subs.forEach((p) => p.then((off) => off()));
  }, [runCheck, confirmExit]);

  // Auto-dismiss: a timer is an external side effect bound to the toast's lifetime.
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 6000);
    return () => clearTimeout(t);
  }, [toast]);

  // Poll free space only while a delete is running; keyed on the boolean, not on `job`,
  // so the 10 Hz progress updates don't tear down and recreate the interval.
  useEffect(() => {
    if (!deleting) return;
    const t = setInterval(refreshDrives, DRIVE_POLL_MS);
    return () => clearInterval(t);
  }, [deleting, refreshDrives]);

  // Single close path for TitleBar X, Alt+F4, and taskbar close.
  // Tauri's `onCloseRequested` calls `window.destroy()` when not prevented, which requires
  // `core:window:allow-destroy`. Using async plugin `confirm()` avoids blocking WebView2.
  useEffect(() => {
    const win = getCurrentWindow();
    let alive = true;
    let prompting = false;
    let unlisten;
    win
      .onCloseRequested(async (event) => {
        // Close-to-tray: hiding keeps running deletions alive, so no prompt is needed.
        if (settingsRef.current.closeToTray) {
          event.preventDefault();
          win.hide();
          return;
        }
        if (!deletingRef.current) return;
        if (prompting) {
          event.preventDefault();
          return;
        }
        prompting = true;
        try {
          const ok = await confirmExit();
          if (!ok) {
            event.preventDefault();
          }
        } finally {
          prompting = false;
        }
      })
      .then((fn) => (alive ? (unlisten = fn) : fn()));
    return () => {
      alive = false;
      unlisten?.();
    };
  }, [confirmExit]);

  // Scan the saved targets once at startup when the user asked for it.
  const launched = useRef(false);
  useEffect(() => {
    if (launched.current) return;
    launched.current = true;
    if (settings.scanOnLaunch && settings.roots.length > 0) start(settings.roots, settings.excludes);
  }, [settings, start]);

  const addExclude = (path) => {
    updateSettings((s) => ({
      excludes: s.excludes.some((e) => normPath(e) === normPath(path)) ? s.excludes : [...s.excludes, path],
    }));
    removeIds(items.filter((it) => isUnder(it.path, path)).map((it) => it.id));
    setToast(`Never touching ${path}. Manage the list in Settings.`);
  };

  const addTarget = (path) => {
    setRoots((rs) => (rs.some((r) => normPath(r) === normPath(path)) ? rs : [...rs, path]));
    setToast(`Added ${path} to scan targets`);
  };

  const runDelete = (list) => {
    setPending(null);
    setPanelHidden(false);
    startDelete(list, {
      onStaged: removeIds,
      onDone: (ev) => {
        refreshDrives();
        record('projects', ev.freed, list.length);
        setToast(
          `Freed ${bytes(ev.freed)}` +
            (ev.errors.length ? ` · ${ev.errors.length} item(s) locked or in use — close the app using them and rescan` : ''),
        );
      },
    });
  };

  const scanning = progress.status === 'scanning';
  const total = items.reduce((n, it) => n + it.bytes, 0);

  return (
    <div className="app">
      <TitleBar>
        <div className="brand">
          <img src={appIcon} width="20" height="20" alt="" />
          <h1>devCleanup</h1>
        </div>
        <div className="stats">
          {scanning && (
            <>
              <span className="pulse" /> {progress.dirs.toLocaleString()} dirs · {progress.found} found ·{' '}
              <b>{bytes(progress.bytes)}</b>
            </>
          )}
          {(progress.status === 'done' || progress.status === 'cancelled') && (
            <>
              <Icon name={progress.status === 'cancelled' ? 'stop' : 'check'} />
              {progress.status === 'cancelled' ? 'Stopped early · ' : ''}
              {progress.dirs.toLocaleString()} dirs in {(progress.ms / 1000).toFixed(2)}s ·{' '}
              <b>{bytes(total)}</b> reclaimable
            </>
          )}
          {progress.status === 'error' && <span className="err icon-label"><Icon name="warning" />{progress.error}</span>}
          {progress.status === 'idle' && freedTotal > 0 && (
            <span className="icon-label" title="Total space freed with devCleanup">
              <Icon name="broom" /> <b>{bytes(freedTotal)}</b> freed so far
            </span>
          )}
        </div>
      </TitleBar>

      <TargetBar
        roots={roots}
        setRoots={setRoots}
        drives={drives}
        baseline={baseline}
        scanning={tab === 'dupes' ? dupes.scanning : scanning}
        onScan={() => {
          if (tab === 'dupes') {
            dupes.start(roots);
          } else {
            setTab('projects');
            start(roots, settings.excludes);
          }
        }}
        onCancel={tab === 'dupes' ? dupes.cancel : cancel}
      />

      <nav className="tabs">
        <button className={tab === 'projects' ? 'on' : ''} onClick={() => setTab('projects')}>
          <Icon name="folder" /> Projects {items.length > 0 && <small>{items.length}</small>}
        </button>
        <button className={tab === 'caches' ? 'on' : ''} onClick={() => setTab('caches')}>
          <Icon name="archive" /> Global caches
        </button>
        <button className={tab === 'cleanup' ? 'on' : ''} onClick={() => setTab('cleanup')}>
          <Icon name="broom" /> PC Cleanup
        </button>
        <button className={tab === 'usage' ? 'on' : ''} onClick={() => setTab('usage')}>
          <Icon name="grid" /> Space usage
        </button>
        <button className={tab === 'dupes' ? 'on' : ''} onClick={() => setTab('dupes')}>
          <Icon name="layers" /> Duplicates
        </button>
        <button className={tab === 'settings' ? 'on' : ''} onClick={() => setTab('settings')}>
          <Icon name="wrench" /> Settings
        </button>
        {/* Minimized delete panel: a live pill that reopens it. */}
        {job && panelHidden && (
          <button className="del-pill" onClick={() => setPanelHidden(false)}>
            <i style={{ width: `${job.totalFiles ? Math.min(1, job.files / job.totalFiles) * 100 : 0}%` }} />
            <span className="icon-label">
              <Icon name={deleting ? 'activity' : 'check'} />
              {deleting ? `Deleting · ${bytes(job.freed)} freed` : `Freed ${bytes(job.freed)}`}
            </span>
          </button>
        )}
      </nav>

      <main className="content">
        {/* Switching tabs preserves the current results and selection. */}
        <div className="view" hidden={tab !== 'projects'}>
          <ProjectsView
            items={items}
            scanId={scanId}
            progress={progress}
            busy={deleting || pcCleaning || cacheCleaning}
            onDelete={setPending}
            onCancel={cancel}
            onExclude={addExclude}
            onToast={setToast}
          />
        </div>
        <div className="view" hidden={tab !== 'caches'}>
          <CachesView
            onToast={setToast}
            onCleaned={(freed, n) => {
              refreshDrives();
              record('caches', freed, n);
            }}
            onCleaningChange={setCacheCleaning}
          />
        </div>
        <div className="view" hidden={tab !== 'cleanup'}>
          <CleanupView cleaning={pcCleaning} projectDeleting={deleting} onCleaning={setPcCleaning}
            onCleaned={(freed) => {
              refreshDrives();
              record('cleanup', freed);
            }}
          />
        </div>
        <div className="view" hidden={tab !== 'usage'}>
          <UsageView drives={drives} onAddTarget={addTarget} onToast={setToast} />
        </div>
        <div className="view" hidden={tab !== 'dupes'}>
          <DupesView
            dupes={dupes}
            onToast={setToast}
            onBusyChange={setDupesRecycling}
            onRecycled={(freed, n) => {
              refreshDrives();
              record('duplicates', freed, n);
            }}
          />
        </div>
        <div className="view" hidden={tab !== 'settings'}>
          <SettingsView
            settings={settings}
            update={updateSettings}
            history={history}
            clearHistory={clearHistory}
            onToast={setToast}
            onCheckNow={() => runCheck(true)}
          />
        </div>
      </main>

      {pending && <ConfirmDialog items={pending} onConfirm={() => runDelete(pending)} onClose={() => setPending(null)} />}
      {job && !panelHidden && (
        <DeletePanel job={job} onHide={() => setPanelHidden(true)} onClose={clearDelete} />
      )}
      {/* Derived, not decided inside onDone: that closure was created at delete start and
          would read a stale `panelHidden`. The open panel already shows the result. */}
      {toast && !(job && !panelHidden) && (
        <div className="toast" onClick={() => setToast(null)}>
          <Icon name="info" /> {toast}
        </div>
      )}
    </div>
  );
}
