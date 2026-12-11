import { describe, expect, it } from 'vitest';
import { randomText } from './random';

describe('random values', () => {
  it('gives n bytes in each encoding, as openssl rand does', () => {
    expect(randomText('hex', 32)).toMatch(/^[0-9a-f]{64}$/);
    expect(atob(randomText('base64', 32)).length).toBe(32);
    const url = randomText('base64url', 32);
    expect(url).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(randomText('hex', 32)).not.toBe(randomText('hex', 32));
  });

  it('makes passwords from the set asked, every character as likely as another', () => {
    expect(randomText('password', 24)).toMatch(/^[A-Za-z0-9]{24}$/);
    expect(randomText('password-symbols', 200)).toMatch(/[^A-Za-z0-9]/);
    // a generator that only ever gives 255: past 248 (the last whole multiple of 62) it is drawn
    // again, so a biased byte never becomes a character
    let calls = 0;
    const biased = (b: Uint8Array) => {
      calls++;
      b.fill(calls < 3 ? 255 : 0);
    };
    expect(randomText('password', 4, biased)).toBe('AAAA');
    expect(calls).toBe(3);
  });

  it('refuses a size it cannot give', () => {
    for (const n of [0, -1, 1.5, 5000]) expect(() => randomText('hex', n)).toThrow();
  });
});
