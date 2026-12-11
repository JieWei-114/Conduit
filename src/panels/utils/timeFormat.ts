// Reading and writing times for the Utils panel (Timestamp, JWT, Cron): a Unix number whatever
// its unit, and a time shown as the team reads it, with its UTC offset and how far from now.

export type TimeUnit = 's' | 'ms' | 'us' | 'ns';

export const UNIT_NAMES: Record<TimeUnit, string> = { s: 'seconds', ms: 'milliseconds', us: 'microseconds', ns: 'nanoseconds' };
const PER_MS: Record<TimeUnit, number> = { s: 1 / 1000, ms: 1, us: 1000, ns: 1_000_000 };

/** The unit a Unix number is most likely in, from how many digits its whole part has: up to 11 is
 *  seconds (to the year 5138), 12–14 milliseconds, 15–17 microseconds, more nanoseconds. A length
 *  test alone read `1700000000.5` as milliseconds. */
export function guessUnit(whole: string): TimeUnit {
  const digits = whole.replace(/^[-+]/, '').replace(/^0+(?=\d)/, '').length;
  return digits <= 11 ? 's' : digits <= 14 ? 'ms' : digits <= 17 ? 'us' : 'ns';
}

/** A Unix number (sign and decimals allowed) as milliseconds since the epoch, with the unit it
 *  was read in (`unit`, or guessed). Null when `text` is not such a number. Whole numbers go
 *  through BigInt, so a 19-digit nanosecond time keeps its digits down to the millisecond. */
export function readUnix(text: string, unit: TimeUnit | 'auto' = 'auto'): { ms: number; unit: TimeUnit; guessed: boolean } | null {
  const t = text.trim().replace(/_/g, '');
  const m = /^([-+]?\d+)(?:\.(\d+))?$/.exec(t);
  if (!m) return null;
  const u = unit === 'auto' ? guessUnit(m[1]) : unit;
  let ms: number;
  if (!m[2] && (u === 'us' || u === 'ns')) {
    ms = Number(BigInt(m[1]) / BigInt(PER_MS[u])) + Number(BigInt(m[1]) % BigInt(PER_MS[u])) / PER_MS[u];
  } else {
    ms = Number(t) / PER_MS[u];
  }
  return { ms, unit: u, guessed: unit === 'auto' };
}

const pad = (n: number, w = 2) => String(Math.abs(n)).padStart(w, '0');

/** `+08:00` for a time in this machine's zone (the offset of that date, so summer time counts). */
export function offsetOf(d: Date): string {
  const off = -d.getTimezoneOffset();
  return `${off < 0 ? '-' : '+'}${pad(Math.trunc(off / 60))}:${pad(off % 60)}`;
}

/** The local time as `2026-08-17 18:00:00 +08:00`, milliseconds shown only when there are some. */
export function localStamp(d: Date): string {
  const ms = d.getMilliseconds() ? `.${pad(d.getMilliseconds(), 3)}` : '';
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}${ms} ${offsetOf(d)}`;
}

/** The UTC time as `2026-08-17 10:00:00Z`, the same shape as [`localStamp`]. */
export function utcStamp(d: Date): string {
  const ms = d.getUTCMilliseconds() ? `.${pad(d.getUTCMilliseconds(), 3)}` : '';
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}${ms}Z`;
}

/** This machine's zone name, e.g. Asia/Kuala_Lumpur, when the browser knows it. */
export function zoneName(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone ?? '';
  } catch {
    return '';
  }
}

/** How far `ms` is from `now`, as people say it: `in 3h 12m`, `2 days ago`, `just now`. */
export function relative(ms: number, now: number): string {
  const diff = ms - now;
  const a = Math.abs(diff);
  const s = Math.round(a / 1000);
  if (s < 5) return 'just now';
  const MIN = 60, HOUR = 3600, DAY = 86400;
  const plural = (n: number, w: string) => `${n} ${w}${n === 1 ? '' : 's'}`;
  let span: string;
  if (s < MIN) span = `${s}s`;
  else if (s < HOUR) span = `${Math.floor(s / MIN)}m${s % MIN ? ` ${s % MIN}s` : ''}`;
  else if (s < DAY) span = `${Math.floor(s / HOUR)}h${Math.floor((s % HOUR) / MIN) ? ` ${Math.floor((s % HOUR) / MIN)}m` : ''}`;
  else if (s < 60 * DAY) span = plural(Math.floor(s / DAY), 'day');
  else if (s < 365 * DAY) span = plural(Math.floor(s / (30 * DAY)), 'month');
  else span = plural(Math.floor(s / (365.25 * DAY)), 'year');
  return diff > 0 ? `in ${span}` : `${span} ago`;
}
