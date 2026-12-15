import { describe, expect, it } from 'vitest';
import { keptParams, reopensByItself, sinceSeconds, slsWindowProblem } from './logSource';
import { isSensitiveHeader } from '../../lib/share';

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

describe('tabs open before a reload', () => {
  it('start again by themselves only for a file: an SLS query, a pod or a command waits for Restart', () => {
    expect(reopensByItself('file')).toBe(true);
    expect(reopensByItself('sls')).toBe(false);
    expect(reopensByItself('pod')).toBe(false);
    expect(reopensByItself('command')).toBe(false);
  });
  it('keep a command parameter on disk only when its name does not say credential', () => {
    expect(keptParams({ env: 'staging', token: 'abc', apiKey: 'k', db_password: 'p', since: '5m' }, isSensitiveHeader)).toEqual({
      env: 'staging',
      since: '5m',
    });
    // a word inside another word is not a credential: these stay after a reload
    expect(keptParams({ author: 'bob', keyword: 'shoes', monkey: 'm', sessionCount: '3' }, isSensitiveHeader)).toEqual({
      author: 'bob',
      keyword: 'shoes',
      monkey: 'm',
      sessionCount: '3',
    });
    expect(keptParams(undefined as unknown as Record<string, string>, isSensitiveHeader)).toEqual({});
  });
});
