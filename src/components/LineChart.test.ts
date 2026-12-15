import { describe, expect, it } from 'vitest';
import { valueRange } from './LineChart';

describe("a chart's y axis", () => {
  it('does not blow tiny jitter up to the full height', () => {
    // 100.01 to 100.03 once spanned the whole chart, a 0.02% wobble drawn as a wall
    const [lo, hi] = valueRange(100.01, 100.03);
    expect(hi - lo).toBeGreaterThan(1);
    expect((100.03 - 100.01) / (hi - lo)).toBeLessThan(0.05);
    expect(lo).toBeLessThan(100.01);
    expect(hi).toBeGreaterThan(100.03);
  });

  it('keeps a real change at full height, and gives a flat line at zero some room', () => {
    const [lo, hi] = valueRange(10, 90);
    expect([lo, hi]).toEqual([6, 94]);
    const [z0, z1] = valueRange(0, 0);
    expect(z0).toBeLessThan(0);
    expect(z1).toBeGreaterThan(0);
  });
});
