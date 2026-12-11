// The Utils panel's cron explainer: a cron expression checked field by field, read back in
// words, and its next runs. Five fields (Unix, Kubernetes CronJob) or six with seconds first
// (Spring, Quartz); `@daily` and the other shorthands; names (JAN, MON-FRI); steps on ranges.

interface Spec {
  unit: string;
  min: number;
  max: number;
  names?: string[];
  /** how values are named in words: one, several (empty where the names say it: Mon, Jan) */
  words: [string, string];
  /** what a step counts: every 15 minutes, every 2 days */
  steps: string;
}

const MONTHS = ['JAN', 'FEB', 'MAR', 'APR', 'MAY', 'JUN', 'JUL', 'AUG', 'SEP', 'OCT', 'NOV', 'DEC'];
const DAYS = ['SUN', 'MON', 'TUE', 'WED', 'THU', 'FRI', 'SAT'];
const SECOND: Spec = { unit: 'second', min: 0, max: 59, words: ['second', 'seconds'], steps: 'seconds' };
const MINUTE: Spec = { unit: 'minute', min: 0, max: 59, words: ['minute', 'minutes'], steps: 'minutes' };
const HOUR: Spec = { unit: 'hour', min: 0, max: 23, words: ['hour', 'hours'], steps: 'hours' };
const DOM: Spec = { unit: 'day-of-month', min: 1, max: 31, words: ['day', 'days'], steps: 'days' };
// month names start at 1: JAN is 1
const MONTH: Spec = { unit: 'month', min: 1, max: 12, names: ['', ...MONTHS], words: ['', ''], steps: 'months' };
// 7 is Sunday too, as Unix cron and Spring read it
const DOW: Spec = { unit: 'day-of-week', min: 0, max: 7, names: [...DAYS, 'SUN'], words: ['', ''], steps: 'days of the week' };

export interface Field {
  raw: string;
  values: Set<number>;
  /** written as `*` or `?`: for the day fields this decides whether both must match or either */
  star: boolean;
}

export interface Cron {
  seconds?: Field;
  minute: Field;
  hour: Field;
  dom: Field;
  month: Field;
  dow: Field;
  /** the shorthand it was written as, if any */
  macro?: string;
}

const MACROS: Record<string, string> = {
  '@yearly': '0 0 1 1 *',
  '@annually': '0 0 1 1 *',
  '@monthly': '0 0 1 * *',
  '@weekly': '0 0 * * 0',
  '@daily': '0 0 * * *',
  '@midnight': '0 0 * * *',
  '@hourly': '0 * * * *',
};

function num(s: string, spec: Spec): number {
  const named = s ? (spec.names?.indexOf(s.toUpperCase()) ?? -1) : -1;
  if (named >= 0) return named;
  if (!/^\d+$/.test(s)) throw new Error(`${spec.unit}: "${s}" is not a number${spec.names ? ' or a name' : ''}`);
  const n = Number(s);
  if (n < spec.min || n > spec.max) throw new Error(`${spec.unit}: ${n} is out of range (${spec.min}–${spec.max})`);
  return n;
}

function field(raw: string, spec: Spec): Field {
  if (/[LW#]/i.test(raw.replace(/[A-Z]{3}/gi, (w) => (spec.names?.includes(w.toUpperCase()) ? '' : w)))) {
    throw new Error(`${spec.unit}: Quartz's L, W and # are not supported here`);
  }
  const values = new Set<number>();
  for (const tok of raw.split(',')) {
    if (!tok) throw new Error(`${spec.unit}: an empty item in "${raw}"`);
    const [range, stepText, extra] = tok.split('/');
    if (extra !== undefined) throw new Error(`${spec.unit}: "${tok}" has two steps`);
    let step = 1;
    if (stepText !== undefined) {
      if (!/^\d+$/.test(stepText) || Number(stepText) < 1) throw new Error(`${spec.unit}: the step in "${tok}" must be a whole number from 1`);
      step = Number(stepText);
    }
    let lo: number;
    let hi: number;
    if (range === '*' || range === '?') {
      lo = spec.min;
      hi = spec.unit === 'day-of-week' ? 6 : spec.max;
    } else if (range.includes('-')) {
      const [a, b] = range.split('-');
      lo = num(a, spec);
      hi = num(b, spec);
      if (lo > hi) throw new Error(`${spec.unit}: the range ${range} starts after it ends`);
    } else {
      lo = num(range, spec);
      // `5/15`: from 5 to the end, every 15
      hi = stepText !== undefined ? (spec.unit === 'day-of-week' ? 6 : spec.max) : lo;
    }
    for (let v = lo; v <= hi; v += step) values.add(spec.unit === 'day-of-week' && v === 7 ? 0 : v);
  }
  return { raw, values, star: raw === '*' || raw === '?' || raw.startsWith('*/') || raw.startsWith('?/') };
}

/** A cron expression read and checked; throws with what is wrong, naming the field. */
export function parseCron(expr: string): Cron {
  const text = expr.trim();
  const lower = text.toLowerCase();
  if (lower === '@reboot') throw new Error('@reboot runs once when the cron daemon starts: it has no schedule to show');
  if (lower.startsWith('@')) {
    const m = MACROS[lower];
    if (!m) throw new Error(`unknown shorthand ${text}: use @yearly, @monthly, @weekly, @daily, @midnight or @hourly`);
    return { ...parseCron(m), macro: lower };
  }
  const p = text.split(/\s+/);
  if (p.length !== 5 && p.length !== 6) {
    throw new Error(`expected 5 fields (minute hour day-of-month month day-of-week) or 6 with seconds first; got ${p.length}`);
  }
  const six = p.length === 6;
  const [s, mi, ho, dom, mo, dow] = six ? p : [undefined, ...p];
  return {
    seconds: six ? field(s!, SECOND) : undefined,
    minute: field(mi!, MINUTE),
    hour: field(ho!, HOUR),
    dom: field(dom!, DOM),
    month: field(mo!, MONTH),
    dow: field(dow!, DOW),
  };
}

function describeField(f: Field, spec: Spec): string {
  if (f.raw === '*' || f.raw === '?') return `every ${spec.unit}`;
  const name = (s: string) => {
    if (!spec.names || !/^\d+$/.test(s)) return s.toUpperCase().slice(0, 1) + s.toLowerCase().slice(1);
    const n = spec.names[Number(s)];
    return n ? n[0] + n.slice(1).toLowerCase() : s;
  };
  const items = f.raw.split(',').map((tok) => {
    const [range, step] = tok.split('/');
    const span = range === '*' || range === '?' ? '' : range.includes('-') ? range.split('-').map(name).join('–') : name(range);
    if (step) return `every ${step} ${spec.steps}${span ? (range.includes('-') ? ` in ${span}` : ` from ${span}`) : ''}`;
    return span;
  });
  if (items.some((i) => i.startsWith('every'))) return items.join(', ');
  const word = spec.words[f.values.size > 1 ? 1 : 0];
  return `${word ? `${word} ` : ''}${items.join(', ')}`;
}

/** The schedule in words, one part per field that narrows it, and the day rule when it matters. */
export function describeCron(c: Cron): string[] {
  const single = (f: Field) => f.values.size === 1 && /^\d+$/.test(f.raw);
  const lines: string[] = [];
  if (!c.seconds || single(c.seconds)) {
    if (single(c.minute) && single(c.hour)) {
      const sec = c.seconds && c.seconds.raw !== '0' ? `:${c.seconds.raw.padStart(2, '0')}` : '';
      lines.push(`at ${c.hour.raw.padStart(2, '0')}:${c.minute.raw.padStart(2, '0')}${sec}`);
    } else {
      if (c.seconds && c.seconds.raw !== '0') lines.push(describeField(c.seconds, SECOND));
      lines.push(describeField(c.minute, MINUTE));
      if (c.hour.raw !== '*') lines.push(describeField(c.hour, HOUR));
    }
  } else {
    lines.push(describeField(c.seconds, SECOND), describeField(c.minute, MINUTE));
    if (c.hour.raw !== '*') lines.push(describeField(c.hour, HOUR));
  }
  const domSet = !c.dom.star;
  const dowSet = !c.dow.star;
  if (domSet && dowSet) {
    lines.push(`on ${describeField(c.dom, DOM)} OR ${describeField(c.dow, DOW)} (either day matches)`);
  } else {
    if (domSet) lines.push(`on ${describeField(c.dom, DOM)}`);
    if (dowSet) lines.push(`on ${describeField(c.dow, DOW)}`);
  }
  if (c.month.raw !== '*' && c.month.raw !== '?') lines.push(`in ${describeField(c.month, MONTH)}`);
  return lines;
}

/** Whether a day matches: when both day fields are narrowed, either one is enough (Unix cron). */
function dayMatches(c: Cron, dom: number, dow: number): boolean {
  const a = c.dom.values.has(dom);
  const b = c.dow.values.has(dow);
  if (!c.dom.star && !c.dow.star) return a || b;
  return a && b;
}

/** The next `n` times the schedule fires after `from`, read in UTC or in this machine's zone.
 *  Fewer when it fires rarely (or never: `0 0 31 2 *`) within the next eight years. */
export function nextRuns(c: Cron, from: Date, n: number, utc: boolean): Date[] {
  const d = new Date(from.getTime());
  const g = {
    mo: () => (utc ? d.getUTCMonth() : d.getMonth()),
    day: () => (utc ? d.getUTCDate() : d.getDate()),
    dow: () => (utc ? d.getUTCDay() : d.getDay()),
    h: () => (utc ? d.getUTCHours() : d.getHours()),
    m: () => (utc ? d.getUTCMinutes() : d.getMinutes()),
    s: () => (utc ? d.getUTCSeconds() : d.getSeconds()),
  };
  // moves forward only: a summer-time change that would land earlier steps an hour on instead
  const move = (fn: () => void) => {
    const before = d.getTime();
    fn();
    if (d.getTime() <= before) d.setTime(before + 3_600_000);
  };
  const setH = (h: number, m: number, s: number) => (utc ? d.setUTCHours(h, m, s, 0) : d.setHours(h, m, s, 0));
  const setDay = (day: number) => (utc ? d.setUTCDate(day) : d.setDate(day));
  const setMonth = (mo: number) => (utc ? d.setUTCMonth(mo, 1) : d.setMonth(mo, 1));
  // the first candidate: the next whole second (with seconds) or minute
  if (c.seconds) d.setTime(Math.floor(d.getTime() / 1000) * 1000 + 1000);
  else move(() => (utc ? d.setUTCSeconds(60, 0) : d.setSeconds(60, 0)));
  const end = from.getTime() + 8 * 366 * 86_400_000;
  const out: Date[] = [];
  for (let i = 0; i < 200_000 && out.length < n && d.getTime() < end; i++) {
    if (!c.month.values.has(g.mo() + 1)) {
      move(() => {
        setMonth(g.mo() + 1);
        setH(0, 0, 0);
      });
    } else if (!dayMatches(c, g.day(), g.dow())) {
      move(() => {
        setDay(g.day() + 1);
        setH(0, 0, 0);
      });
    } else if (!c.hour.values.has(g.h())) {
      move(() => setH(g.h() + 1, 0, 0));
    } else if (!c.minute.values.has(g.m())) {
      move(() => setH(g.h(), g.m() + 1, 0));
    } else if (c.seconds && !c.seconds.values.has(g.s())) {
      d.setTime(d.getTime() + 1000);
    } else {
      out.push(new Date(d.getTime()));
      d.setTime(d.getTime() + (c.seconds ? 1000 : 60_000));
    }
  }
  return out;
}
