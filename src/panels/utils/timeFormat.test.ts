import { describe, expect, it } from 'vitest';
import { readUnix, relative } from './timeFormat';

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
