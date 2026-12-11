import { describe, expect, it } from 'vitest';
import { parseLine } from './logparse';
import { diffLines } from './linediff';

// What a log or a settings file could hold to freeze the window: random bytes, and the shapes the
// patterns look for, repeated without ever completing (which makes a backtracking pattern slow).
const nasty = [
  '2026-12-07T13:37:04'.repeat(5000),
  '['.repeat(100_000) + 'ERROR',
  '1765114624'.repeat(10_000),
  'level='.repeat(50_000),
  '{"time":'.repeat(20_000),
  'I1207 13:37:04 '.repeat(10_000) + '\u0000',
  ' '.repeat(200_000) + 'x',
  '2026-12-07 13:37:04.' + '9'.repeat(100_000),
  'a'.repeat(1 << 20),
];

function random(seed: number, n: number): string {
  let x = seed;
  const alphabet = '0123456789-:T Z.,[]{}"=levlWARNERRORinfo\\\n\té\u{1F600}';
  let s = '';
  for (let i = 0; i < n; i++) {
    x = (x * 1103515245 + 12345) & 0x7fffffff;
    s += [...alphabet][x % [...alphabet].length];
  }
  return s;
}

describe('hostile input', () => {
  it('reads any line quickly and without throwing', () => {
    for (const line of [...nasty, ...Array.from({ length: 2000 }, (_, i) => random(i + 1, 1 + (i % 400)))]) {
      const t0 = performance.now();
      expect(() => parseLine(line, 'local')).not.toThrow();
      expect(() => parseLine(line, 480)).not.toThrow();
      expect(performance.now() - t0, `${line.slice(0, 40)}… (${line.length})`).toBeLessThan(200);
    }
  });

  it('diffs two large texts within its bound', () => {
    const a = Array.from({ length: 20_000 }, (_, i) => `k${i}=${i}`).join('\n');
    const b = Array.from({ length: 20_000 }, (_, i) => `k${i}=${i % 3 ? i : -i}`).join('\n');
    const t0 = performance.now();
    diffLines(a.split('\n'), b.split('\n'));
    expect(performance.now() - t0).toBeLessThan(2000);
  });
});
