// Reading one log line: its time (when it says one), its level, its message, and its fields when
// the line is JSON. Shared by the Logs panel's views and its merged timeline.

export type Level = 'fatal' | 'error' | 'warn' | 'info' | 'debug' | 'trace';

export interface Parsed {
  /** ms since the epoch, from the line itself; null when it says no time this can read */
  ts: number | null;
  level: Level | null;
  /** the line's message: a JSON line's `msg`/`message`, otherwise the line */
  message: string;
  /** a JSON line's fields */
  fields: Record<string, unknown> | null;
}

const LEVELS: Record<string, Level> = {
  fatal: 'fatal', crit: 'fatal', critical: 'fatal', panic: 'fatal', emerg: 'fatal', alert: 'fatal',
  error: 'error', err: 'error', severe: 'error',
  warn: 'warn', warning: 'warn',
  info: 'info', notice: 'info', information: 'info',
  debug: 'debug', fine: 'debug',
  trace: 'trace', finer: 'trace', finest: 'trace', verbose: 'trace',
};

/** pino/bunyan numeric levels */
function numericLevel(n: number): Level | null {
  if (n >= 60) return 'fatal';
  if (n >= 50) return 'error';
  if (n >= 40) return 'warn';
  if (n >= 30) return 'info';
  if (n >= 20) return 'debug';
  if (n >= 10) return 'trace';
  return null;
}

function levelOf(v: unknown): Level | null {
  if (typeof v === 'number') return numericLevel(v);
  if (typeof v !== 'string') return null;
  return LEVELS[v.trim().toLowerCase()] ?? null;
}

/** A level written in the text: one of the first words (`ERROR`, `[warn]`, `INFO:`), or after
 *  `level=` anywhere; glog's `W1207` below. A word in a path, an address or a name is not one. */
const LEVEL_WORD = /^[[(<]?(FATAL|CRIT(?:ICAL)?|PANIC|ERROR|ERR|SEVERE|WARN(?:ING)?|INFO|NOTICE|DEBUG|TRACE|VERBOSE)[\])>:,]*$/i;
const LEVEL_KEY = /\b(?:level|lvl|severity)=["']?([a-z]+)/i;

function textLevel(t: string): Level | null {
  const key = LEVEL_KEY.exec(t);
  if (key) return levelOf(key[1]);
  // the first word in any case; later ones only in capitals or in brackets (`… INFO …`, `[warn]`),
  // so `no error found` says no level
  const words = t.split(/\s+/).slice(0, 4);
  for (let i = 0; i < words.length; i++) {
    const m = LEVEL_WORD.exec(words[i]);
    if (m && (i === 0 || m[1] === m[1].toUpperCase() || /^[[(<]/.test(words[i]))) return levelOf(m[1]);
  }
  return null;
}
const GLOG = /^([IWEF])\d{4} \d{2}:\d{2}:\d{2}/;

const YEAR = 365.25 * 24 * 3600 * 1000;

/** Epoch seconds, milliseconds, micro- or nanoseconds, as ms; only a time from ten years ago to
 *  a year ahead, as a log's line would say, so a count or an id is not taken for one. */
function epoch(n: number): number | null {
  if (!Number.isFinite(n) || n <= 0) return null;
  const ms = n > 1e17 ? n / 1e6 : n > 1e14 ? n / 1e3 : n > 1e11 ? n : n * 1e3;
  const now = Date.now();
  return ms >= now - 10 * YEAR && ms <= now + YEAR ? ms : null;
}

/** An ISO 8601 time, or `2026-12-07 13:37:04[.123][Z|+08:00]` (a local time when no zone), at
 *  the start: a date further along is something the line talks about (a query, a payload). */
const DATE_TIME = /^(\d{4})-(\d{2})-(\d{2})[Tt ](\d{2}):(\d{2}):(\d{2})(?:[.,](\d{1,9}))?([Zz]|[+-]\d{2}:?\d{2})?(?=$|[\s\]|,;)])/;

/** How to read a time that names no zone: as this machine's local time (`local`), or at a fixed
 *  offset from UTC in minutes (0 for UTC, 480 for UTC+8), as the source writes it. */
export type Zone = 'local' | number;

function dateTime(s: string, zoneless: Zone = 'local'): number | null {
  const m = DATE_TIME.exec(s);
  if (!m) return null;
  const [, y, mo, d, h, mi, sec, frac, zone] = m;
  const ms = frac ? Number(frac.padEnd(3, '0').slice(0, 3)) : 0;
  let t: number;
  if (zone) {
    const z = zone === 'Z' || zone === 'z' ? 'Z' : zone.length === 5 ? `${zone.slice(0, 3)}:${zone.slice(3)}` : zone;
    t = Date.parse(`${y}-${mo}-${d}T${h}:${mi}:${sec}.${String(ms).padStart(3, '0')}${z}`);
  } else if (zoneless === 'local') {
    t = new Date(+y, +mo - 1, +d, +h, +mi, +sec, ms).getTime();
  } else {
    t = Date.UTC(+y, +mo - 1, +d, +h, +mi, +sec, ms) - zoneless * 60_000;
  }
  return Number.isFinite(t) ? t : null;
}

function timeOf(v: unknown, zoneless: Zone): number | null {
  if (typeof v === 'number') return epoch(v);
  if (typeof v === 'string') {
    if (/^\d{10,19}(\.\d+)?$/.test(v.trim())) return epoch(Number(v));
    return dateTime(v, zoneless);
  }
  return null;
}

const TIME_FIELDS = ['@timestamp', 'timestamp', 'time', 'ts', 'datetime', 'date', 't'];
const LEVEL_FIELDS = ['level', 'lvl', 'severity', 'log.level', 'loglevel', 'levelname'];
const MESSAGE_FIELDS = ['msg', 'message', 'log', 'text', 'event'];

function field(o: Record<string, unknown>, names: string[]): unknown {
  for (const n of names) {
    if (n in o) return o[n];
    // `log.level` written nested: { log: { level } }
    const [a, b] = n.split('.');
    if (b && o[a] && typeof o[a] === 'object') {
      const v = (o[a] as Record<string, unknown>)[b];
      if (v !== undefined) return v;
    }
  }
  return undefined;
}

/** What one line of a log says. */
/** What one line of a log says; a time that names no zone is read in `zoneless`. */
export function parseLine(text: string, zoneless: Zone = 'local'): Parsed {
  const t = text.trim();
  if (t.startsWith('{') && t.endsWith('}')) {
    try {
      const o = JSON.parse(t) as unknown;
      if (o && typeof o === 'object' && !Array.isArray(o)) {
        const fields = o as Record<string, unknown>;
        const msg = field(fields, MESSAGE_FIELDS);
        return {
          ts: timeOf(field(fields, TIME_FIELDS), zoneless),
          level: levelOf(field(fields, LEVEL_FIELDS)),
          message: typeof msg === 'string' ? msg : text,
          fields,
        };
      }
    } catch {
      /* not JSON after all: read as text */
    }
  }
  const glog = GLOG.exec(t);
  const level = glog ? ({ I: 'info', W: 'warn', E: 'error', F: 'fatal' } as const)[glog[1] as 'I'] : textLevel(t);
  // a time at the start (after a `[`, or after one short word such as the level): a date-time,
  // or epoch seconds or milliseconds followed by a space or a separator
  const head = t.replace(/^(?:[A-Za-z]{1,8}:?\s+)?\[?/, '');
  const lead = /^(\d{10}(?:\d{3})?(?:\.\d+)?)(?=$|[\s\]|,;:])/.exec(head);
  const ts = dateTime(head, zoneless) ?? (lead ? epoch(Number(lead[1])) : null);
  return { ts, level, message: text, fields: null };
}

/** Whether `text` passes the filters: it holds `include` (or matches it as a pattern) and does
 *  not hold `exclude`. A pattern that does not compile matches nothing, and says so. */
export function filterOf(include: string, exclude: string, regex: boolean): { test: (text: string) => boolean; error: string | null } {
  let inc: (s: string) => boolean = () => true;
  let exc: (s: string) => boolean = () => false;
  let error: string | null = null;
  const make = (p: string): ((s: string) => boolean) | null => {
    if (!regex) {
      const lower = p.toLowerCase();
      return (s) => s.toLowerCase().includes(lower);
    }
    try {
      const r = new RegExp(p, 'i');
      return (s) => r.test(s);
    } catch (e) {
      error = (e as Error).message;
      return null;
    }
  };
  if (include) inc = make(include) ?? (() => false);
  if (exclude) exc = make(exclude) ?? (() => false);
  return { test: (s) => inc(s) && !exc(s), error };
}
