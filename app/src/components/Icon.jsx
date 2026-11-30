const paths = {
  activity: 'M3 12h4l3-7 4 14 3-7h4',
  archive: 'M4 8h16v12H4zM3 4h18v4H3zM10 12h4',
  box: 'M3 7l9-4 9 4v10l-9 4-9-4zM3 7l9 4 9-4M12 11v10',
  broom: 'M15 10l5-6M8 11l5-2 4 3 1 5-8 4-5-6zM8 15l3 4M12 14l3 4',
  check: 'm5 12 4 4L19 6',
  checkSquare: 'm8 12 3 3L21 5M20 12v7H4V5h12',
  chevronDown: 'm6 9 6 6 6-6',
  chevronRight: 'm9 6 6 6-6 6',
  clock: 'M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM12 6v6l4 2',
  close: 'm6 6 12 12M18 6 6 18',
  collapse: 'm7 4 5 5 5-5M7 20l5-5 5 5',
  cpu: 'M6 6h12v12H6zM9 9h6v6H9zM9 3v3m6-3v3m-6 12v3m6-3v3M3 9h3m-3 6h3m12-6h3m-3 6h3',
  download: 'M12 3v12m-5-5 5 5 5-5M4 16v4h16v-4',
  drive: 'M6 4h12l3 10v6H3v-6zM3 14h18M7 17h.01M11 17h.01',
  expand: 'm7 8 5-5 5 5M7 16l5 5 5-5',
  external: 'M13 4h7v7m0-7-9 9M10 5H4v15h15v-6',
  file: 'M6 3h8l4 4v14H6zM14 3v5h4M9 12h6m-6 4h6',
  folder: 'M3 6h7l2 2h9v11H3z',
  folderAdd: 'M3 6h7l2 2h9v11H3zM12 11v5m-2.5-2.5h5',
  grid: 'M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z',
  heavy: 'M8 8a4 4 0 0 1 8 0m-9 0h10l4 12H3z',
  info: 'M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20zM12 11v6m0-10h.01',
  layers: 'm3 8 9-5 9 5-9 5zM3 12l9 5 9-5M3 16l9 5 9-5',
  maximize: 'M5 5h14v14H5z',
  minimize: 'M5 12h14',
  refresh: 'M20 7v5h-5m5 0a8 8 0 1 0-2 6',
  restore: 'M8 4h12v12h-4M4 8h12v12H4z',
  scan: 'M8 3H3v5m13-5h5v5M3 16v5h5m13-5v5h-5M3 12h18',
  search: 'M16 10a6 6 0 1 1-12 0 6 6 0 0 1 12 0zm-1.8 4.2L21 21',
  shield: 'M12 3l8 3v5c0 5-3 8-8 10-5-2-8-5-8-10V6zM9 12l2 2 4-4',
  stop: 'M6 6h12v12H6z',
  trash: 'M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7m4-7v7',
  warning: 'M12 3l10 18H2zM12 9v5m0 3h.01',
  wrench: 'M20 4a5 5 0 0 1-6 7L6 19a2 2 0 0 1-3-3l8-8a5 5 0 0 1 7-6l-3 3 2 2z',
};

export const TIER_ICONS = { safe: 'shield', rebuild: 'wrench', heavy: 'heavy' };

export function Icon({ name, className = '' }) {
  return (
    <svg
      className={`ui-icon ${className}`}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      <path d={paths[name]} />
    </svg>
  );
}
