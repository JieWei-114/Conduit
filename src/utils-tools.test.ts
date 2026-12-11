import { describe, expect, it } from 'vitest';
import { describeCron, nextRuns, parseCron } from './cron';
import { jwtState, readJwt } from './jwt';
import { readUnix, relative, utcStamp } from './timefmt';

const utcRuns = (expr: string, from: string, n = 5) => nextRuns(parseCron(expr), new Date(from), n, true).map(utcStamp);

describe('Unix timestamps', () => {
  it('reads the unit from the size of the number, decimals and sign included', () => {
    expect(readUnix('1700000000')).toMatchObject({ ms: 1_700_000_000_000, unit: 's' });
    // a length test read this as milliseconds, in 1970
    expect(readUnix('1700000000.5')).toMatchObject({ ms: 1_700_000_000_500, unit: 's' });
    expect(readUnix('1700000000123')).toMatchObject({ ms: 1_700_000_000_123, unit: 'ms' });
    expect(readUnix('1700000000123456')).toMatchObject({ ms: 1_700_000_000_123.456, unit: 'us' });
    expect(readUnix('1700000000123456789')).toMatchObject({ ms: 1_700_000_000_123.4568, unit: 'ns' });
    expect(readUnix('-86400')).toMatchObject({ ms: -86_400_000, unit: 's' });
    expect(readUnix('2026-08-17')).toBeNull();
  });

  it('takes the unit it is told over its guess', () => {
    expect(readUnix('1700000000', 'ms')).toMatchObject({ ms: 1_700_000_000, unit: 'ms', guessed: false });
  });

  it('says how far a time is from now', () => {
    const now = 1_700_000_000_000;
    expect(relative(now + 3 * 3600_000 + 12 * 60_000, now)).toBe('in 3h 12m');
    expect(relative(now - 2 * 86400_000, now)).toBe('2 days ago');
    expect(relative(now + 1000, now)).toBe('just now');
  });
});

describe('JWT', () => {
  const b64url = (o: object) => btoa(JSON.stringify(o)).replace(/=+$/, '').replace(/\+/g, '-').replace(/\//g, '_');
  const token = (p: object) => `${b64url({ alg: 'HS256', typ: 'JWT' })}.${b64url(p)}.c2ln`;

  it('reads a token pasted with its header name', () => {
    const t = readJwt(`Authorization: Bearer ${token({ sub: 'u1', exp: 2000 })}`);
    expect(t.header.alg).toBe('HS256');
    expect(t.payload).toEqual({ sub: 'u1', exp: 2000 });
    expect(t.signature).toBe('c2ln');
  });

  it('says why a text is not a token', () => {
    expect(() => readJwt('a.b')).toThrow(/three parts/);
    expect(() => readJwt('a.b.c.d.e')).toThrow(/encrypted/);
    expect(() => readJwt(`${b64url({ alg: 'none' })}.bm90IGpzb24.`)).toThrow(/payload is not JSON/);
  });

  it('tells expired, valid and not yet valid apart by exp and nbf', () => {
    const now = 1_000_000_000;
    expect(jwtState({ exp: 999_999 }, now)).toEqual({ kind: 'expired', at: 999_999_000 });
    expect(jwtState({ exp: 1_000_001 }, now)).toEqual({ kind: 'valid', until: 1_000_001_000 });
    expect(jwtState({ nbf: 1_000_001, exp: 2_000_000 }, now)).toEqual({ kind: 'not-yet', from: 1_000_001_000 });
    expect(jwtState({}, now)).toEqual({ kind: 'valid', until: undefined });
  });
});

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
