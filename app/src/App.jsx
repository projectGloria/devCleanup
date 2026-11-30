import { Icon } from './components/Icon.jsx';
import { useEffect, useRef, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { confirm } from '@tauri-apps/plugin-dialog';
import { useScan } from './hooks/useScan.js';
import { useDrives } from './hooks/useDrives.js';
import { useDelete } from './hooks/useDelete.js';
import { TitleBar } from './components/TitleBar.jsx';
import { TargetBar } from './components/TargetBar.jsx';
import { ProjectsView } from './components/ProjectsView.jsx';
import { CachesView } from './components/CachesView.jsx';
import { CleanupView } from './components/CleanupView.jsx';
import { ConfirmDialog } from './components/ConfirmDialog.jsx';
import { DeletePanel } from './components/DeletePanel.jsx';
import { bytes } from './lib/format.js';
import appIcon from '../src-tauri/icons/32x32.png';

// Free-space re-read cadence while files are being removed. GetDiskFreeSpaceExW is a
// cheap kernel query, so twice a second is nothing — and it makes the drive meters move.
const DRIVE_POLL_MS = 500;

export default function App() {
  const [roots, setRoots] = useState([]);
  const [tab, setTab] = useState('projects');
  const [pending, setPending] = useState(null); // items awaiting confirmation
  const [panelHidden, setPanelHidden] = useState(false);
  const [toast, setToast] = useState(null);
  const [pcCleaning, setPcCleaning] = useState(false);
  const { items, scanId, progress, start, cancel, removeIds } = useScan();
  const { drives, baseline, refresh: refreshDrives } = useDrives();
  const { job, start: startDelete, clear: clearDelete } = useDelete();

  const deleting = job !== null && job.phase !== 'done';
  const deletingRef = useRef(false);
  deletingRef.current = deleting || pcCleaning;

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
        if (!deletingRef.current) return;
        if (prompting) {
          event.preventDefault();
          return;
        }
        prompting = true;
        try {
          const ok = await confirm(
            'A deletion is currently running in the background.\nClosing now will abort the cleanup. Are you sure you want to exit?',
            { title: 'Exit devClean?', kind: 'warning' },
          );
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
  }, []);

  const runDelete = (list) => {
    setPending(null);
    setPanelHidden(false);
    startDelete(list, {
      onStaged: removeIds,
      onDone: (ev) => {
        refreshDrives();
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
              {progress.status === 'cancelled' ? 'Cancelled · ' : ''}
              {progress.dirs.toLocaleString()} dirs in {(progress.ms / 1000).toFixed(2)}s ·{' '}
              <b>{bytes(total)}</b> reclaimable
            </>
          )}
          {progress.status === 'error' && <span className="err icon-label"><Icon name="warning" />{progress.error}</span>}
        </div>
      </TitleBar>

      <TargetBar
        roots={roots}
        setRoots={setRoots}
        drives={drives}
        baseline={baseline}
        scanning={scanning}
        onScan={() => {
          setTab('projects');
          start(roots);
        }}
        onCancel={cancel}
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
            busy={deleting || pcCleaning}
            onDelete={setPending}
          />
        </div>
        <div className="view" hidden={tab !== 'caches'}>
          <CachesView onToast={setToast} onCleaned={refreshDrives} />
        </div>
        <div className="view" hidden={tab !== 'cleanup'}>
          <CleanupView cleaning={pcCleaning} projectDeleting={deleting} onCleaning={setPcCleaning} onCleaned={refreshDrives} />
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
