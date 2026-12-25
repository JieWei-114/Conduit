import { describe, expect, it } from 'vitest';
import { csvFile, lastRunText, resultText, savedForm, timeoutProblem } from './dbText';

describe('the DB panel’s text', () => {
  it('starts a CSV file with a byte order mark, so Excel reads it as UTF-8', () => {
    const csv = csvFile([{ name: '张三', note: 'a,"b"' }], ['name', 'note']);
    expect(csv.charCodeAt(0)).toBe(0xfeff);
    expect(csv.slice(1)).toBe('name,note\r\n张三,"a,""b"""');
  });

  it('keeps a text cell from running as a formula in a spreadsheet, and numbers as they are', () => {
    const row = { a: '=HYPERLINK("http://x")', b: '@SUM(A1)', c: '+1+1', d: '-2+3', e: -5, f: '-5', g: '+60123456789', h: '-1.5e3', i: 'a=b' };
    const csv = csvFile([row], Object.keys(row)).split('\r\n')[1];
    expect(csv).toBe(`"'=HYPERLINK(""http://x"")",'@SUM(A1),'+1+1,'-2+3,-5,-5,+60123456789,-1.5e3,a=b`);
  });

  it('tells a write by what it wrote, not as a SELECT that matched nothing', () => {
    expect(resultText({ wrote: '$out wrote 3 documents to s, replacing what it held', affected: 3 })).toMatch(/^\$out wrote/);
    expect(resultText({ affected: 1 })).toBe('1 row affected');
    expect(resultText({ rowCount: 500, truncated: true, totalRows: 1024 })).toBe('First 500 of 1024 rows');
  });

  it('takes a timeout of whole seconds within the server’s range only', () => {
    for (const ok of ['1', '60', ' 1800 ']) expect(timeoutProblem(ok), ok).toBeNull();
    for (const bad of ['', '0', '1801', '1.5', 'abc', '-3']) expect(timeoutProblem(bad), bad).not.toBeNull();
  });
});

describe('a tab form saved in the browser', () => {
  const defaults = { driver: 'postgres' as const, url: '', query: '', timeoutS: '60' };
  it('keeps what was saved', () => {
    expect(savedForm(defaults, { driver: 'mysql', url: 'mysql://h', query: 'SELECT 1', timeoutS: '5' })).toEqual({
      driver: 'mysql',
      url: 'mysql://h',
      query: 'SELECT 1',
      timeoutS: '5',
    });
  });
  it('takes the default for a driver the panel does not know (it took the whole panel down)', () => {
    expect(savedForm(defaults, { driver: 'oracle', url: 'x' })).toEqual({ ...defaults, url: 'x' });
  });
  it('takes the default for a field of the wrong kind, and for nothing saved', () => {
    expect(savedForm(defaults, { url: 5, query: null, timeoutS: 30 })).toEqual(defaults);
    expect(savedForm(defaults, null)).toEqual(defaults);
    expect(savedForm(defaults, 'junk')).toEqual(defaults);
  });
});

describe('the last Run, said after a restart', () => {
  const at = '2026-12-14T10:00:00Z';
  it('reads as a sentence whatever the outcome was', () => {
    expect(lastRunText(at, '1 row')).toMatch(/^The last Run here \(.+\): 1 row\.$/);
    expect(lastRunText(at, 'cancelled')).toMatch(/: cancelled\.$/);
    // "gave an error" read wrong
    expect(lastRunText(at, 'an error')).toMatch(/: failed\.$/);
  });
});
