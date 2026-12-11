import { describe, expect, it } from 'vitest';
import { describeCron, nextRuns, parseCron } from './cron';
import { utcStamp } from './timeFormat';

const utcRuns = (expr: string, from: string, n = 5) => nextRuns(parseCron(expr), new Date(from), n, true).map(utcStamp);

describe('cron', () => {
  it('refuses values out of range, naming the field', () => {
    expect(() => parseCron('99 * * * *')).toThrow(/minute: 99 is out of range/);
    expect(() => parseCron('* 24 * * *')).toThrow(/hour/);
    expect(() => parseCron('* * 0 * *')).toThrow(/day-of-month/);
    expect(() => parseCron('* * * * 8')).toThrow(/day-of-week/);
    expect(() => parseCron('* * L * *')).toThrow(/Quartz/);
    expect(() => parseCron('* * *')).toThrow(/5 fields/);
  });

  it('reads names, steps on ranges, Sunday as 7, shorthands and a seconds field', () => {
    expect([...parseCron('0 9 * JAN-MAR MON-FRI').dow.values]).toEqual([1, 2, 3, 4, 5]);
    expect([...parseCron('0 9 * * 1-5/2').dow.values]).toEqual([1, 3, 5]);
    expect([...parseCron('0 9 * * 7').dow.values]).toEqual([0]);
    expect(parseCron('@daily').macro).toBe('@daily');
    expect(parseCron('*/10 * * * * *').seconds?.values.size).toBe(6);
  });

  it('gives the next runs, in UTC', () => {
    expect(utcRuns('*/15 9-10 * * MON-FRI', '2026-08-14T10:40:00Z', 3)).toEqual([
      '2026-08-14 10:45:00Z',
      '2026-08-17 09:00:00Z',
      '2026-08-17 09:15:00Z',
    ]);
    expect(utcRuns('@monthly', '2026-12-15T00:00:00Z', 2)).toEqual(['2027-01-01 00:00:00Z', '2027-02-01 00:00:00Z']);
    expect(utcRuns('30 * * * * *', '2026-01-01T00:00:00Z', 2)).toEqual(['2026-01-01 00:00:30Z', '2026-01-01 00:01:30Z']);
  });

  it('matches either day when both day fields are set, as Unix cron does', () => {
    // the 13th, or any Friday
    expect(utcRuns('0 0 13 * 5', '2026-08-01T00:00:00Z', 3)).toEqual(['2026-08-07 00:00:00Z', '2026-08-13 00:00:00Z', '2026-08-14 00:00:00Z']);
    expect(describeCron(parseCron('0 0 13 * 5')).join(' · ')).toMatch(/either day matches/);
  });

  it('gives no runs for a date that never comes', () => {
    expect(utcRuns('0 0 31 2 *', '2026-01-01T00:00:00Z')).toEqual([]);
  });
});
