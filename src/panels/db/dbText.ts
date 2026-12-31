import { plural } from '../../lib/text';

/** What a query came back with, as far as its one-line outcome needs. */
export interface ResultCounts {
  rowCount?: number;
  rows?: unknown[];
  totalRows?: number | null;
  affected?: number | null;
  truncated?: boolean;
  /** what a write that returns no rows did, when a count does not say it (MongoDB's $out, $merge) */
  wrote?: string | null;
}

/** What a query came to, in one line: "20 rows", "First 500 of 1234 rows", "3 rows affected". */
export function resultText(r: ResultCounts): string {
  if (r.wrote) return r.wrote;
  if (r.affected != null) return `${plural(r.affected, 'row')} affected`;
  const n = r.rowCount ?? r.rows?.length ?? 0;
  if (!r.truncated) return plural(n, 'row');
  return r.totalRows != null ? `First ${n} of ${r.totalRows} rows` : `First ${n} rows, more not fetched`;
}

/** A text cell a spreadsheet would run as a formula (`=1+1`, `@SUM(…)`, `-2+cmd…`) made plain text
 *  by a `'` in front. A number written as text (`-5`, `+60123456789`) runs nothing and stays. */
function notFormula(s: string): string {
  return /^[=+\-@\t\r]/.test(s) && !/^[+-]?(\d+\.?\d*|\.\d+)(e[+-]?\d+)?$/i.test(s) ? `'${s}` : s;
}

/** Rows as a CSV file's text. It starts with a UTF-8 byte order mark: without it Excel reads the
 *  file in the system's code page and shows Chinese, accents and emoji garbled. */
export function csvFile(rows: Record<string, unknown>[], cols: string[]): string {
  const esc = (v: unknown) => {
    const s = v == null ? '' : typeof v === 'object' ? JSON.stringify(v) : typeof v === 'string' ? notFormula(v) : String(v);
    return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
  };
  return '﻿' + [cols.map(esc).join(','), ...rows.map((r) => cols.map((c) => esc(r[c])).join(','))].join('\r\n');
}

/** Whether a MongoDB query is a mongosh script rather than the panel's JSON, which is an object. */
export function isMongoScript(query: string): boolean {
  const q = query.trim();
  return q !== '' && !/^[{[]/.test(q);
}

/** A connection URL without the quotes a `.env` or JSON line leaves around it (or at one end). A
 *  `key=value` string keeps its own quotes. The server does the same (db.rs, clean_url). */
export function cleanUrl(raw: string): string {
  const bare = raw.replace(/^[\s"'`]+|[\s"'`]+$/g, '');
  return /^[a-z0-9+.-]+:\/\//i.test(bare) ? bare : raw;
}

/** The times a query may be given, in seconds, as the server keeps them. */
const TIMEOUT_MIN_S = 1;
export const TIMEOUT_MAX_S = 1800;
export const TIMEOUT_DEFAULT_S = 60;

/** Why a Timeout field's text is not a time the server takes, or null when it is. */
export function timeoutProblem(t: string): string | null {
  const v = t.trim();
  if (!/^\d+$/.test(v)) return `Timeout is a whole number of seconds, ${TIMEOUT_MIN_S} to ${TIMEOUT_MAX_S}.`;
  const n = Number(v);
  if (n < TIMEOUT_MIN_S || n > TIMEOUT_MAX_S) return `Timeout is ${TIMEOUT_MIN_S} to ${TIMEOUT_MAX_S} seconds (half an hour).`;
  return null;
}

/** The drivers the panel knows. */
const DRIVERS = ['postgres', 'mysql', 'mongodb', 'clickhouse'] as const;
export type Driver = (typeof DRIVERS)[number];
export const isDriver = (d: unknown): d is Driver => (DRIVERS as readonly unknown[]).includes(d);

/** A tab's form as saved in the browser, made safe to draw: a field missing or of the wrong
 *  kind takes its default, and so does a driver the panel does not know (an older or hand-edited
 *  save), which would otherwise take the whole panel down where its example is drawn. */
export function savedForm<T extends { driver: Driver }>(defaults: T, saved: unknown): T {
  const out = { ...defaults };
  if (!saved || typeof saved !== 'object') return out;
  for (const k of Object.keys(defaults) as (keyof T)[]) {
    const v = (saved as Record<string, unknown>)[k as string];
    if (typeof v === typeof defaults[k]) out[k] = v as T[keyof T];
  }
  if (!isDriver(out.driver)) out.driver = defaults.driver;
  return out;
}

/** The last Run's outcome as the empty result says it after a restart. `text` is what was kept:
 *  the outcome line ("20 rows", "$out wrote …"), `cancelled` or `an error`. */
export function lastRunText(at: string, text: string): string {
  const what = text === 'an error' ? 'failed' : text;
  return `The last Run here (${new Date(at).toLocaleString()}): ${what}.`;
}
