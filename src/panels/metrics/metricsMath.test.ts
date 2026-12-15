import { describe, expect, it } from 'vitest';
import { History, capWithin, bucketsBetween, histogramQuantile, quantilesOver, ratePerSecond, rates, seriesKey } from './metricsMath';

describe('metrics arithmetic', () => {
  it('a counter’s rate, through a reset', () => {
    expect(ratePerSecond({ t: 0, v: 100 }, { t: 2000, v: 160 })).toBe(30);
    // restarted: it has counted 5 since
    expect(ratePerSecond({ t: 0, v: 100 }, { t: 1000, v: 5 })).toBe(5);
    expect(ratePerSecond({ t: 1000, v: 1 }, { t: 1000, v: 2 })).toBeNull();
    expect(rates([{ t: 0, v: 0 }, { t: 1000, v: 10 }, { t: 2000, v: 30 }]).map((p) => p.v)).toEqual([10, 20]);
  });

  it('histogram quantiles as PromQL computes them', () => {
    const b = [
      { le: 0.1, count: 50 },
      { le: 0.5, count: 90 },
      { le: 1, count: 100 },
      { le: Infinity, count: 100 },
    ];
    expect(histogramQuantile(0.5, b)).toBeCloseTo(0.1);
    expect(histogramQuantile(0.7, b)).toBeCloseTo(0.3);
    expect(histogramQuantile(0.95, b)).toBeCloseTo(0.75);
    // past the last finite bound: that bound
    expect(histogramQuantile(0.99, [{ le: 1, count: 1 }, { le: Infinity, count: 100 }])).toBe(1);
    expect(histogramQuantile(0.5, [{ le: Infinity, count: 0 }])).toBeNaN();
    expect(histogramQuantile(0.5, [{ le: 1, count: 3 }])).toBeNaN();
  });

  it('the buckets of the last interval, and one key per label set whatever their order', () => {
    expect(bucketsBetween([{ le: 1, count: 10 }, { le: Infinity, count: 12 }], [{ le: 1, count: 15 }, { le: Infinity, count: 20 }])).toEqual([
      { le: 1, count: 5 },
      { le: Infinity, count: 8 },
    ]);
    expect(seriesKey('x', { b: '2', a: '1' })).toBe(seriesKey('x', { a: '1', b: '2' }));
  });

  it('keeps the last scrapes in a fixed ring, lined up by scrape, with gaps where one was missed', () => {
    const h = new History(3);
    const a = seriesKey('a', {});
    const b = seriesKey('b', {});
    h.add(1000, [{ name: 'a', labels: {}, v: 1 }, { name: 'b', labels: {}, v: 10 }], 60_000);
    h.add(2000, [{ name: 'a', labels: {}, v: 2 }], 60_000);
    h.add(3000, [{ name: 'a', labels: {}, v: 3 }, { name: 'b', labels: {}, v: 30 }], 60_000);
    h.add(4000, [{ name: 'a', labels: {}, v: 4 }, { name: 'b', labels: {}, v: 40 }], 60_000);
    // the oldest scrape fell out; b's miss at 2000 is a gap
    expect(h.points(a)).toEqual([{ t: 2000, v: 2 }, { t: 3000, v: 3 }, { t: 4000, v: 4 }]);
    expect(h.points(b).map((p) => p.v)).toEqual([NaN, 30, 40]);
    expect(h.last(b)).toBe(40);
    expect(h.points(a, 2500).map((p) => p.t)).toEqual([3000, 4000]);
    // a gap breaks a counter's rate rather than bridging it
    expect(rates(h.points(b)).map((p) => p.v)).toEqual([NaN, 10]);
    // a series that says NaN is shown as NaN, not as a blank like a missed scrape
    h.add(5000, [{ name: 'a', labels: {}, v: NaN }], 60_000);
    expect(h.last(a)).toBeNaN();
    expect(h.last(b)).toBeUndefined();
  });

  it('resizes without losing the newest scrapes, and drops a series no scrape has had for the kept time', () => {
    const h = new History(4);
    for (let i = 1; i <= 4; i++) h.add(i * 1000, [{ name: 'a', labels: {}, v: i }], 60_000);
    h.resize(2);
    expect(h.points(seriesKey('a', {})).map((p) => p.v)).toEqual([3, 4]);
    h.resize(5);
    h.add(5000, [{ name: 'a', labels: {}, v: 5 }], 60_000);
    expect(h.points(seriesKey('a', {})).map((p) => p.v)).toEqual([3, 4, 5]);
    h.add(70_000, [{ name: 'c', labels: {}, v: 1 }], 60_000);
    expect(h.series.has(seriesKey('a', {}))).toBe(false);
    expect(h.series.has(seriesKey('c', {}))).toBe(true);
  });

  it('a histogram quantile over a window of scrapes, NaN where a bucket is missing', () => {
    const t = [0, 1000, 2000, 3000].map((x) => x);
    const pts = (vs: number[]) => vs.map((v, i) => ({ t: t[i], v }));
    const q = quantilesOver(
      0.5,
      [
        { le: 1, points: pts([0, 10, NaN, 30]) },
        { le: Infinity, points: pts([0, 10, 20, 30]) },
      ],
      2,
    );
    // 0→1000: what there is so far; 0→2000 has a missing bucket; 1000→3000: 20 observations, all ≤ 1
    expect(q.map((p) => p.t)).toEqual([1000, 2000, 3000]);
    expect(q[0].v).toBeCloseTo(0.5);
    expect(q[1].v).toBeNaN();
    expect(q[2].v).toBeCloseTo(0.5);
  });

  it('fits the scrapes kept to a memory budget, and a series taken into another ring keeps what it had', () => {
    // 128 MB at 8 bytes a value: an hour of 1 s scrapes for 4 000 series, 13 min for 20 000
    expect(capWithin(128 << 20, 4000, 3601)).toBe(3601);
    expect(capWithin(128 << 20, 20_000, 3601)).toBe(838);
    expect(capWithin(128 << 20, 1e9, 3601)).toBe(3);
    const browse = new History(2);
    const charted = new History(5);
    for (let i = 1; i <= 4; i++) {
      browse.add(i * 1000, [{ name: 'a', labels: {}, v: i }], 60_000);
      charted.add(i * 1000, [], 60_000);
    }
    const key = seriesKey('a', {});
    // the browsing ring kept the last 2; the chart starts with them, and keeps every scrape after
    charted.adopt(key, 'a', {}, browse.points(key));
    expect(charted.points(key).map((p) => p.v)).toEqual([NaN, NaN, 3, 4]);
    charted.add(5000, [{ name: 'a', labels: {}, v: 5 }], 60_000);
    expect(charted.points(key).map((p) => p.v)).toEqual([NaN, NaN, 3, 4, 5]);
  });
});
