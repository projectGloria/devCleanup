import { useCallback, useState } from 'react';

// Settings and history live in the WebView's localStorage, which Tauri keeps in the
// app's own data folder, so they survive restarts and updates.
const KEY = 'devclean.settings.v1';
const HISTORY_KEY = 'devclean.history.v1';
const HISTORY_MAX = 500;

export const DEFAULT_SETTINGS = {
  roots: [],
  excludes: [], // "Never touch": folders the scanner neither enters nor reports
  scanOnLaunch: false,
  closeToTray: false,
  checkHours: 0, // 0 = no scheduled checks
  notifyGb: 2,
};

const read = (key, fallback) => {
  try {
    const raw = localStorage.getItem(key);
    return raw ? JSON.parse(raw) : fallback;
  } catch {
    return fallback;
  }
};

export function useSettings() {
  const [settings, setSettings] = useState(() => ({ ...DEFAULT_SETTINGS, ...read(KEY, {}) }));
  const update = useCallback((patch) => {
    setSettings((prev) => {
      const next = { ...prev, ...(typeof patch === 'function' ? patch(prev) : patch) };
      localStorage.setItem(KEY, JSON.stringify(next));
      return next;
    });
  }, []);
  return [settings, update];
}

/** History entries: { at: ms, kind: 'projects'|'caches'|'cleanup'|'duplicates', bytes, count }. */
export function useHistory() {
  const [history, setHistory] = useState(() => read(HISTORY_KEY, []));
  const record = useCallback((kind, bytes, count = 0) => {
    if (!(bytes > 0)) return;
    setHistory((prev) => {
      const next = [{ at: Date.now(), kind, bytes, count }, ...prev].slice(0, HISTORY_MAX);
      localStorage.setItem(HISTORY_KEY, JSON.stringify(next));
      return next;
    });
  }, []);
  const clear = useCallback(() => {
    localStorage.removeItem(HISTORY_KEY);
    setHistory([]);
  }, []);
  return { history, record, clear };
}

export const normPath = (p) => p.toLowerCase().replace(/[\\/]+$/, '');

/** True when `path` is `root` or inside it. */
export const isUnder = (path, root) => {
  const p = normPath(path);
  const r = normPath(root);
  return p === r || p.startsWith(`${r}\\`) || p.startsWith(`${r}/`);
};
