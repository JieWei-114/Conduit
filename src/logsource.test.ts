import { describe, expect, it } from 'vitest';
import { sinceSeconds, slsWindowProblem } from './logsource';

describe("a pod source's since", () => {
  it('reads a number and a unit, minutes when it has none', () => {
    expect(sinceSeconds('')).toBe(0);
    expect(sinceSeconds('90s')).toBe(90);
    expect(sinceSeconds('15m')).toBe(900);
    expect(sinceSeconds('15')).toBe(900);
    expect(sinceSeconds(' 2h ')).toBe(7200);
    expect(sinceSeconds('1d')).toBe(86_400);
    expect(sinceSeconds('yesterday')).toBeNull();
    expect(sinceSeconds('-5m')).toBeNull();
  });
});

describe("an SLS source's custom window", () => {
  const w = (slsFrom: string, slsTo = '') => slsWindowProblem({ slsMinutes: 'custom', slsFrom, slsTo });
  it('needs a start before its end, at most 7 days long', () => {
    expect(slsWindowProblem({ slsMinutes: '60', slsFrom: '', slsTo: '' })).toBeNull();
    expect(w('')).toMatch(/starts/);
    expect(w('2026-12-09T03:10:00.000Z', '2026-12-09T03:25:00.000Z')).toBeNull();
    expect(w('2026-12-09T03:25:00.000Z', '2026-12-09T03:10:00.000Z')).toMatch(/before it ends/);
    expect(w('2026-11-01T00:00:00.000Z', '2026-12-09T00:00:00.000Z')).toMatch(/7 days/);
    expect(w(new Date(Date.now() - 60_000).toISOString())).toBeNull();
  });
});
