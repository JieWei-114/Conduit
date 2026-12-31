/** What an answer is to be, written once and ticked or crossed each time: used by HTTP, gRPC, Send
 *  many and the steps of a flow. */
import { BigNumber, parseJson, stringifyJson } from './json';

/** An answer from any of them, as checks read it. */
export interface Answer {
  /** something answered */
  ok: boolean;
  /** and what it answered is a success by its own status (2xx or 3xx, gRPC OK) */
  good: boolean;
  /** `200`, or a gRPC status number; empty where there is none (a query) */
  code: string;
  /** the status in words, or why there was no answer */
  label: string;
  headers: Record<string, string>;
  body: string;
  /** the body is not whole */
  cut: boolean;
  ms: number;
  /** it answered only that no answer came from the service: it may still have been carried out */
  lost?: boolean;
  /** rows a query returned */
  rows?: number;
  /** and there were more, not counted */
  more?: boolean;
}

export type CheckWhat = 'status' | 'json' | 'text' | 'header' | 'time' | 'rows';
export type CheckOp = 'is' | 'not' | 'has' | 'over' | 'under' | 'there' | 'gone';
export interface Check {
  what: CheckWhat;
  /** the JSON path or the header's name */
  path: string;
  op: CheckOp;
  value: string;
}

export const WHAT: Record<CheckWhat, string> = { status: 'Status', json: 'JSON field', text: 'Body', header: 'Header', time: 'Time in ms', rows: 'Number of rows' };
export const OP: Record<CheckOp, string> = { is: 'is', not: 'is not', has: 'contains', over: 'is over', under: 'is under', there: 'is there', gone: 'is not there' };
/** The comparisons that make sense for each. */
export const OPS: Record<CheckWhat, CheckOp[]> = {
  status: ['is', 'not'],
  json: ['is', 'not', 'has', 'over', 'under', 'there', 'gone'],
  text: ['has', 'is', 'not'],
  header: ['is', 'not', 'has', 'there', 'gone'],
  time: ['under', 'over'],
  rows: ['is', 'not', 'over', 'under'],
};
export const needsPath = (c: Check) => c.what === 'json' || c.what === 'header';
export const needsValue = (c: Check) => c.op !== 'there' && c.op !== 'gone';
/** Whether it is filled in enough to be checked; half written, it is passed over. */
export const isSet = (c: Check) => (!needsPath(c) || !!c.path.trim()) && (!needsValue(c) || c.value.trim() !== '');

/** A check as a sentence: `data.status is ok`. */
export const checkText = (c: Check) => `${needsPath(c) ? c.path.trim() : WHAT[c.what]} ${OP[c.op]}${needsValue(c) ? ` ${c.value.trim()}` : ''}`;

/** The value at `path` (`a.b[0].c`, a leading `$.` allowed), as Extract reads one; `undefined`
 *  when there is none. */
export function pick(doc: unknown, path: string): unknown {
  let at = doc;
  const steps = path.trim().replace(/^\$?\.?/, '');
  if (!steps) return at;
  for (const part of steps.split('.')) {
    const [, field, indexes] = /^([^[]*)(.*)$/.exec(part)!;
    const keys: (string | number)[] = [...(field ? [field] : []), ...[...indexes.matchAll(/\[(\d+)\]/g)].map((m) => Number(m[1]))];
    for (const k of keys) {
      if (at === null || typeof at !== 'object' || at instanceof BigNumber || !Object.prototype.hasOwnProperty.call(at, k)) return undefined;
      at = (at as Record<string | number, unknown>)[k];
    }
  }
  return at;
}

/** A value as it is compared and shown: text without its quotes, a 64-bit number whole. */
export const valueText = (v: unknown): string => (typeof v === 'string' ? v : v instanceof BigNumber ? v.text : v !== null && typeof v === 'object' ? stringifyJson(v) : String(v));

/** Two numbers of any size: -1, 0 or 1; NaN when either is not a number. */
function compare(a: string, b: string): number {
  if (/^-?\d+$/.test(a) && /^-?\d+$/.test(b)) {
    const [x, y] = [BigInt(a), BigInt(b)];
    return x < y ? -1 : x > y ? 1 : 0;
  }
  const [x, y] = [a.trim() === '' ? NaN : Number(a), b.trim() === '' ? NaN : Number(b)];
  return Number.isNaN(x) || Number.isNaN(y) ? NaN : x < y ? -1 : x > y ? 1 : 0;
}

export interface Judged {
  check: Check;
  ok: boolean;
  /** what it was instead */
  got: string;
  /** it cannot be told: what it asks about was not read whole, or never came */
  unsure?: boolean;
}

/** Fills the variables in a check's value; nothing when one of them has no value to compare with. */
export type Fill = (text: string) => string | undefined;

/** What a crossed check found, in words. */
const NO_VALUE = 'a variable in it has no value to compare with';
export const gotText = (j: Judged) => (j.got === 'not there' || j.got.startsWith('the body ') || j.got === 'no answer' || j.unsure || j.got === NO_VALUE ? `: ${j.got}` : `: got ${j.got.slice(0, 200) || 'nothing'}`);

/** Each check that is filled in, ticked or crossed. `fill` puts in the values of `{{variables}}`. */
export function judge(checks: Check[], a: Answer, fill: Fill = (t) => t): Judged[] {
  let doc: unknown;
  let noJson = '';
  const json = () => {
    if (doc === undefined && !noJson)
      try {
        doc = parseJson(a.body);
      } catch {
        noJson = a.cut ? 'the body is too long to read whole' : a.body.trim() ? 'the body is not JSON' : 'the body is empty';
      }
    return doc;
  };
  return checks.filter(isSet).map((check) => {
    if (!a.ok) return { check, ok: false, got: 'no answer', unsure: true };
    const want = needsValue(check) ? fill(check.value.trim()) : '';
    if (want === undefined) return { check, ok: false, got: NO_VALUE, unsure: true };
    let number = check.what === 'status' || check.what === 'time' || check.what === 'rows';
    let got: string | undefined;
    if (check.what === 'status') got = a.code;
    else if (check.what === 'time') got = String(Math.round(a.ms));
    else if (check.what === 'rows') got = a.rows === undefined ? undefined : String(a.rows);
    else if (check.what === 'text') got = a.body;
    else if (check.what === 'header') got = Object.entries(a.headers).find(([k]) => k.toLowerCase() === check.path.trim().toLowerCase())?.[1];
    else {
      const v = pick(json(), check.path);
      if (noJson) return { check, ok: false, got: noJson, unsure: a.cut };
      // rows left out of a query's answer may hold it
      if (v === undefined && a.cut) return { check, ok: false, got: 'not all of the rows were read', unsure: true };
      number = typeof v === 'number' || v instanceof BigNumber;
      got = v === undefined ? undefined : valueText(v);
    }
    if (check.op === 'there') return { check, ok: got !== undefined, got: got ?? 'not there' };
    if (check.op === 'gone') return { check, ok: got === undefined, got: got ?? 'not there' };
    if (got === undefined) return { check, ok: false, got: 'not there' };
    // only part of it was read: what is missing from that part may be in the rest
    if (check.what === 'text' && a.cut && (check.op !== 'has' || !got.includes(want))) return { check, ok: false, got: 'the body is too long to read whole', unsure: true };
    const by = compare(got, want);
    // a count that stopped at a limit is only known to be more than it says
    if (check.what === 'rows' && a.more && !(check.op === 'over' && by >= 0) && !(check.op === 'not' && by >= 0)) return { check, ok: false, got: `more than ${got}, not counted further`, unsure: !(by >= 0) };
    if (check.what === 'rows' && a.more) return { check, ok: true, got };
    // text that looks like a number is still text: "007" is not 7
    const same = got === want || (number && by === 0);
    const ok = check.op === 'is' ? same : check.op === 'not' ? !same : check.op === 'has' ? got.includes(want) : check.op === 'over' ? by > 0 : by < 0;
    return { check, ok, got };
  });
}

/** Whether an answer is a success: its status, unless a check says what the status is to be, and
 *  every check. */
export function passes(checks: Check[], a: Answer, fill?: Fill): boolean {
  const saysStatus = checks.some((c) => c.what === 'status' && isSet(c));
  return a.ok && (a.good || saysStatus) && judge(checks, a, fill).every((j) => j.ok);
}

/** What one of many copies came to: it succeeded, it was refused, or nobody can say (no answer, a
 *  gateway that gave up waiting, an answer too long to check): it may have been carried out. */
export function outcome(checks: Check[], a: Answer, fill?: Fill): 'won' | 'refused' | 'unknown' {
  if (passes(checks, a, fill)) return 'won';
  if (!a.ok || a.lost) return 'unknown';
  const all = judge(checks, a, fill);
  // one check surely failed: refused, whatever the others could not tell
  return !all.some((j) => !j.ok && !j.unsure) && all.some((j) => j.unsure) ? 'unknown' : 'refused';
}
