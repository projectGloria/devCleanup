import { Icon } from './Icon.jsx';
import { useEffect, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';

/**
 * Replaces the native caption (window has `decorations: false`).
 * Dragging + double-click-to-maximize come from Tauri's built-in handler for
 * `data-tauri-drag-region`; it only fires when the attribute is on the element under
 * the cursor, so decorative text inside is made click-through in CSS.
 */
export function TitleBar({ children, onClose }) {
  const [maximized, setMaximized] = useState(false);

  // Window resize events are an external system; keep the restore/maximize glyph in sync.
  useEffect(() => {
    const win = getCurrentWindow();
    let alive = true;
    let unlisten;
    const sync = () => win.isMaximized().then((m) => alive && setMaximized(m));
    sync();
    // `onResized` resolves asynchronously: if StrictMode's dev double-mount (or a fast
    // unmount) runs cleanup first, unlisten as soon as the promise lands instead of leaking.
    win.onResized(sync).then((fn) => (alive ? (unlisten = fn) : fn()));
    return () => {
      alive = false;
      unlisten?.();
    };
  }, []);

  const win = () => getCurrentWindow();
  return (
    <header className="titlebar" data-tauri-drag-region>
      {children}
      <div className="caption">
        <button onClick={() => win().minimize()} aria-label="Minimize"><Icon name="minimize" /></button>
        <button onClick={() => win().toggleMaximize()} aria-label={maximized ? 'Restore' : 'Maximize'}>
          <Icon name={maximized ? 'restore' : 'maximize'} />
        </button>
        <button className="close" onClick={onClose ?? (() => win().close())} aria-label="Close"><Icon name="close" /></button>
      </div>
    </header>
  );
}
