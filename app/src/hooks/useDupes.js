import { useCallback, useRef, useState } from 'react';
import { Channel, invoke } from '@tauri-apps/api/core';

const EMPTY = { steps: 0, step: 0, dirs: 0, found: 0, bytes: 0, phase: '', current: '' };
export const MIN_SIZES = [
  [100 << 10, '100 KB'],
  [1 << 20, '1 MB'],
  [10 << 20, '10 MB'],
  [100 << 20, '100 MB'],
];

/**
 * Coordinates duplicate-file scanning so the top TargetBar Scan / Stop here button
 * drives the Duplicates tab directly without a second set of target pickers.
 */
export function useDupes(onToast) {
  const [minBytes, setMinBytes] = useState(MIN_SIZES[1][0]); // 1 MB default
  const [live, setLive] = useState(null);
  const [result, setResult] = useState(null); // { scanId, groups, cancelled }
  const minBytesRef = useRef(minBytes);
  minBytesRef.current = minBytes;

  const start = useCallback(
    async (roots) => {
      if (!roots || roots.length === 0) return;
      const startedAt = Date.now();
      setLive({ startedAt, ...EMPTY });
      const ch = new Channel();
      ch.onmessage = (snap) => setLive({ startedAt, ...snap });
      try {
        const res = await invoke('find_duplicates', {
          roots,
          minBytes: minBytesRef.current,
          onProgress: ch,
        });
        setResult(res);
      } catch (e) {
        onToast?.(`Duplicate search failed: ${e}`);
      } finally {
        setLive(null);
      }
    },
    [onToast],
  );

  const cancel = useCallback(() => invoke('cancel_duplicates'), []);
  const clear = useCallback(() => setResult(null), []);

  return {
    minBytes,
    setMinBytes,
    live,
    scanning: live !== null,
    result,
    start,
    cancel,
    clear,
  };
}
