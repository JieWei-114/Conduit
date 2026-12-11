import { describe, expect, it } from 'vitest';
import { diffLines } from './lineDiff';

type Diff = NonNullable<ReturnType<typeof diffLines>>;
/** b rebuilt from a and the diff: what it keeps and adds, in order. */
const apply = (d: Diff) => d.filter((l) => l.op !== '-').map((l) => l.text);
const undo = (d: Diff) => d.filter((l) => l.op !== '+').map((l) => l.text);

describe('diffLines', () => {
  it('finds the fewest changes, numbering each side', () => {
    const d = diffLines(['a', 'b', 'c', 'd'], ['a', 'x', 'c', 'd', 'e'])!;
    expect(d.map((l) => l.op + l.text)).toEqual([' a', '-b', '+x', ' c', ' d', '+e']);
    expect(d[2]).toMatchObject({ op: '+', b: 2 });
    expect(d[3]).toMatchObject({ op: ' ', a: 3, b: 3 });
  });

  it('handles empty sides and identical ones', () => {
    expect(diffLines([], ['a'])).toEqual([{ op: '+', text: 'a', b: 1 }]);
    expect(diffLines(['a'], [])).toEqual([{ op: '-', text: 'a', a: 1 }]);
    expect(diffLines(['a', 'b'], ['a', 'b'])!.every((l) => l.op === ' ')).toBe(true);
    // too different to search: no diff rather than a huge one
    const many = (p: string) => Array.from({ length: 3000 }, (_, i) => `${p}${i}`);
    expect(diffLines(many('a'), many('b'))).toBeNull();
  });

  it('always rebuilds both sides, whatever the input', () => {
    for (let t = 0; t < 200; t++) {
      const rand = () => Array.from({ length: Math.floor(Math.random() * 12) }, () => 'abcd'[Math.floor(Math.random() * 4)]);
      const a = rand();
      const b = rand();
      const d = diffLines(a, b)!;
      expect(apply(d)).toEqual(b);
      expect(undo(d)).toEqual(a);
    }
  });
});

describe('hostile input', () => {
  it('diffs two large texts within its bound', () => {
    const a = Array.from({ length: 20_000 }, (_, i) => `k${i}=${i}`).join('\n');
    const b = Array.from({ length: 20_000 }, (_, i) => `k${i}=${i % 3 ? i : -i}`).join('\n');
    const t0 = performance.now();
    diffLines(a.split('\n'), b.split('\n'));
    expect(performance.now() - t0).toBeLessThan(2000);
  });
});
