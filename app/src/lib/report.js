import { invoke } from '@tauri-apps/api/core';
import { save } from '@tauri-apps/plugin-dialog';
import { bytes } from './format.js';

const csvCell = (v) => {
  const s = String(v ?? '');
  // Leading = + - @ would run as a formula in Excel.
  const safe = /^[=+\-@]/.test(s) ? `'${s}` : s;
  return /[",\n\r]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
};
const mdCell = (v) => String(v ?? '').replace(/\|/g, '\\|').replace(/\r?\n/g, ' ');
const iso = (secs) => (secs ? new Date(secs * 1000).toISOString().slice(0, 10) : '');

const COLUMNS = [
  ['Path', (it) => it.path],
  ['Kind', (it) => it.name],
  ['Ecosystem', (it) => it.ecosystem],
  ['Tier', (it) => it.tier],
  ['Bytes', (it) => it.bytes],
  ['Size', (it) => bytes(it.bytes)],
  ['Last touched', (it) => iso(it.modified)],
  ['Restore', (it) => it.restore],
];

export function toCsv(items) {
  const rows = [COLUMNS.map(([h]) => h), ...items.map((it) => COLUMNS.map(([, f]) => f(it)))];
  return `﻿${rows.map((r) => r.map(csvCell).join(',')).join('\r\n')}\r\n`;
}

export function toMarkdown(items) {
  const total = items.reduce((n, it) => n + it.bytes, 0);
  const cols = COLUMNS.filter(([h]) => h !== 'Bytes');
  return [
    '# devCleanup scan report',
    '',
    `${new Date().toLocaleString()} · ${items.length} items · ${bytes(total)} reclaimable`,
    '',
    `| ${cols.map(([h]) => h).join(' | ')} |`,
    `|${cols.map(() => ' --- ').join('|')}|`,
    ...items.map((it) => `| ${cols.map(([, f]) => mdCell(f(it))).join(' | ')} |`),
    '',
  ].join('\n');
}

/** Ask where to save, then write a CSV or Markdown report. Returns the path or null. */
export async function exportReport(items) {
  const stamp = new Date().toISOString().slice(0, 10);
  const path = await save({
    title: 'Export scan report',
    defaultPath: `devCleanup-report-${stamp}.csv`,
    filters: [
      { name: 'CSV (Excel)', extensions: ['csv'] },
      { name: 'Markdown', extensions: ['md'] },
    ],
  });
  if (!path) return null;
  const contents = path.toLowerCase().endsWith('.md') ? toMarkdown(items) : toCsv(items);
  await invoke('save_report', { path, contents });
  return path;
}
