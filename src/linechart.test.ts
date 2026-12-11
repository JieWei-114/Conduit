import { describe, expect, it } from 'vitest';
import { needsDate, runsOf } from './LineChart';

describe('chart runs', () => {
  it('splits a line at a missing value and at a scrape that did not happen, and keeps a point on its own', () => {
    const p = (t: number, v: number) => ({ t, v });
    const runs = runsOf([p(0, 1), p(5, 2), p(10, NaN), p(15, 3), p(20, 4), p(60, 5)]);
    expect(runs).toEqual([[p(0, 1), p(5, 2)], [p(15, 3), p(20, 4)], [p(60, 5)]]);
    expect(runsOf([p(0, 7)])).toEqual([[p(0, 7)]]);
    expect(runsOf([p(0, NaN)])).toEqual([]);
  });
});

describe('chart times', () => {
  it('name the day once a chart spans more than 12 hours or crosses midnight', () => {
    const day = new Date(2026, 11, 10, 9, 0, 0).getTime();
    expect(needsDate(day, day + 60 * 60_000)).toBe(false);
    expect(needsDate(day, day + 13 * 3600_000)).toBe(true);
    const late = new Date(2026, 11, 10, 23, 30, 0).getTime();
    expect(needsDate(late, late + 60 * 60_000)).toBe(true);
  });
});
