// The arithmetic of a metrics view: a counter's rate between two scrapes, and a histogram's
// quantiles from its buckets, as Prometheus computes them.

import type { Point } from '../../lib/types';

export type Labels = Record<string, string>;

/** One name and label set, as one key. */
export function seriesKey(name: string, labels: Labels): string {
  const ls = Object.keys(labels)
    .sort()
    .map((k) => `${k}=${JSON.stringify(labels[k])}`)
    .join(',');
  return `${name}{${ls}}`;
}

/** A counter's increase per second from `a` to `b`; a counter that went down was reset, and has
 *  counted `b.v` since. Null when no time passed. */
export function ratePerSecond(a: Point, b: Point): number | null {
  const dt = (b.t - a.t) / 1000;
  if (dt <= 0) return null;
  const inc = b.v >= a.v ? b.v - a.v : b.v;
  return inc / dt;
}

/** A counter's points as its rate per second between each two; NaN (a gap) next to a missed
 *  scrape. */
export function rates(points: Point[]): Point[] {
  const out: Point[] = [];
  for (let i = 1; i < points.length; i++) {
    const r = ratePerSecond(points[i - 1], points[i]);
    if (r != null) out.push({ t: points[i].t, v: Number.isNaN(points[i - 1].v) || Number.isNaN(points[i].v) ? NaN : r });
  }
  return out;
}

interface Bucket {
  /** the upper bound, `+Inf` as Infinity */
  le: number;
  /** observations up to it (cumulative) */
  count: number;
}

/** The `q` quantile (0..1) of a histogram's cumulative buckets, interpolated within the bucket it
 *  falls in, as PromQL's histogram_quantile: NaN with no observations; the highest finite bound
 *  when it falls in the +Inf bucket. */
export function histogramQuantile(q: number, buckets: Bucket[]): number {
  const b = [...buckets].sort((x, y) => x.le - y.le);
  if (!b.length || b[b.length - 1].le !== Infinity) return NaN;
  const total = b[b.length - 1].count;
  if (total <= 0) return NaN;
  const rank = q * total;
  let i = b.findIndex((x) => x.count >= rank);
  if (i < 0) i = b.length - 1;
  if (b[i].le === Infinity) return b.length > 1 ? b[b.length - 2].le : NaN;
  const lower = i === 0 ? 0 : b[i - 1].le;
  const below = i === 0 ? 0 : b[i - 1].count;
  const inBucket = b[i].count - below;
  if (inBucket <= 0) return b[i].le;
  return lower + (b[i].le - lower) * ((rank - below) / inBucket);
}

/** Two scrapes of the same buckets as the buckets of what happened between them (a reset counts
 *  from zero), so a quantile describes the last interval rather than all time. */
export function bucketsBetween(before: Bucket[], after: Bucket[]): Bucket[] {
  return after.map((a) => {
    const b = before.find((x) => x.le === a.le);
    return { le: a.le, count: b && a.count >= b.count ? a.count - b.count : a.count };
  });
}

/** A series kept by [`History`]: its values, one per scrape slot, NaN where a scrape did not
 *  have it. */
export interface KeptSeries {
  name: string;
  labels: Labels;
  values: Float64Array;
  /** when a scrape last had it, ms */
  seen: number;
}

/** The last `cap` scrapes of every series, in fixed memory: one ring of scrape times shared by
 *  all series, and a ring of values (8 bytes a point) per series, so every series' points line
 *  up by scrape and a missed scrape is a gap. Series no scrape has had for `keepMs` are dropped. */
export class History {
  cap: number;
  times: Float64Array;
  /** where the next scrape goes */
  next = 0;
  /** scrapes kept */
  len = 0;
  series = new Map<string, KeptSeries>();

  constructor(cap: number) {
    this.cap = Math.max(2, cap);
    this.times = new Float64Array(this.cap);
  }

  /** The physical slots of the kept scrapes, oldest first. */
  slots(): number[] {
    const out: number[] = [];
    for (let i = 0; i < this.len; i++) out.push((this.next - this.len + i + this.cap) % this.cap);
    return out;
  }

  add(at: number, samples: { name: string; labels: Labels; v: number }[], keepMs: number) {
    const slot = this.next;
    this.times[slot] = at;
    for (const s of this.series.values()) s.values[slot] = NaN;
    for (const x of samples) {
      const key = seriesKey(x.name, x.labels);
      let s = this.series.get(key);
      if (!s) {
        s = { name: x.name, labels: x.labels, values: new Float64Array(this.cap).fill(NaN), seen: at };
        this.series.set(key, s);
      }
      s.values[slot] = x.v;
      s.seen = at;
    }
    this.next = (slot + 1) % this.cap;
    this.len = Math.min(this.len + 1, this.cap);
    for (const [k, s] of this.series) if (s.seen <= at - keepMs) this.series.delete(k);
  }

  /** A series' points, oldest first, from `since` (ms) on; NaN where a scrape missed it. */
  points(key: string, since = -Infinity): Point[] {
    const s = this.series.get(key);
    if (!s) return [];
    return this.slots()
      .filter((i) => this.times[i] > since)
      .map((i) => ({ t: this.times[i], v: s.values[i] }));
  }

  /** The latest scrape's value of a series, if that scrape had it: NaN when the series itself
   *  said NaN (a summary with nothing observed), undefined when the scrape did not have it (a gap
   *  is NaN in the ring too, told apart by when the series was last seen). */
  last(key: string): number | undefined {
    const s = this.series.get(key);
    if (!s || !this.len) return undefined;
    const slot = (this.next - 1 + this.cap) % this.cap;
    return s.seen === this.times[slot] ? s.values[slot] : undefined;
  }

  /** Start keeping a series this ring did not have, with the values `points` give for the
   *  scrapes it holds (matched by time; NaN where they have none). */
  adopt(key: string, name: string, labels: Labels, points: Point[]) {
    if (this.series.has(key)) return;
    const at = new Map(points.map((p) => [p.t, p.v]));
    const values = new Float64Array(this.cap).fill(NaN);
    let seen = -Infinity;
    for (const i of this.slots()) {
      const v = at.get(this.times[i]);
      if (v !== undefined) {
        values[i] = v;
        seen = Math.max(seen, this.times[i]);
      }
    }
    this.series.set(key, { name, labels, values, seen: Number.isFinite(seen) ? seen : this.times[(this.next - 1 + this.cap) % this.cap] });
  }

  /** The same scrapes in a ring of another size (the newest kept when it is smaller). */
  resize(cap: number) {
    cap = Math.max(2, cap);
    if (cap === this.cap) return;
    const slots = this.slots().slice(-cap);
    const times = new Float64Array(cap);
    slots.forEach((p, i) => (times[i] = this.times[p]));
    for (const s of this.series.values()) {
      const values = new Float64Array(cap).fill(NaN);
      slots.forEach((p, i) => (values[i] = s.values[p]));
      s.values = values;
    }
    this.times = times;
    this.cap = cap;
    this.len = slots.length;
    this.next = slots.length % cap;
  }
}

/** A histogram's quantile over a window of `window` scrapes, at each scrape that has one before
 *  it (over the scrapes there are, until there are a window's worth): `buckets` are its `_bucket`
 *  series' points (aligned by scrape), with their bounds. NaN where a bucket is missing at either
 *  end, or nothing was observed in the window. */
export function quantilesOver(q: number, buckets: { le: number; points: Point[] }[], window: number): Point[] {
  const times = buckets[0]?.points.map((p) => p.t) ?? [];
  const at = (i: number): Bucket[] | null => {
    const out: Bucket[] = [];
    for (const b of buckets) {
      const v = b.points[i]?.v;
      if (v == null || Number.isNaN(v)) return null;
      out.push({ le: b.le, count: v });
    }
    return out;
  };
  const out: Point[] = [];
  for (let i = 1; i < times.length; i++) {
    const before = at(Math.max(0, i - window));
    const after = at(i);
    out.push({ t: times[i], v: before && after ? histogramQuantile(q, bucketsBetween(before, after)) : NaN });
  }
  return out;
}

/** How many scrapes fit in `budgetBytes` for `series` series (8 bytes a value), between 3 (a
 *  value and a rate) and `most`. */
export function capWithin(budgetBytes: number, series: number, most: number): number {
  return Math.max(3, Math.min(most, Math.floor(budgetBytes / (8 * Math.max(1, series)))));
}
