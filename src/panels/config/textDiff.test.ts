import { describe, expect, it } from 'vitest';
import { MASK } from '../../lib/share';
import { shownDiff } from './textDiff';

const side = (text: string, maskedText: string) => ({ text, maskedText });

describe('the Config text diff', () => {
  it('counts a changed secret line as changed and shows it masked', () => {
    // diffed after masking, `db.url: postgres://u:p@db/x` and `…@db-prod/x` both read
    // `db.url: ••••` and showed as unchanged; the counts changed with Show secrets
    const a = side('name: api\ndb.url: postgres://u:p@db/x', `name: api\ndb.url: ${MASK}`);
    const b = side('name: api\ndb.url: postgres://u:p@db-prod/x', `name: api\ndb.url: ${MASK}`);
    const hid = shownDiff(a, b, false) as any[];
    const shown = shownDiff(a, b, true) as any[];
    expect(hid.map((l) => [l.op, l.text, !!l.hidden])).toEqual([
      [' ', 'name: api', false],
      ['-', `db.url: ${MASK}`, true],
      ['+', `db.url: ${MASK}`, true],
    ]);
    expect(shown.map((l) => l.op)).toEqual(hid.map((l) => l.op));
    expect(JSON.stringify(hid)).not.toContain('db-prod');
  });

  it('never falls back to the text as read when a side has no masked form', () => {
    expect(shownDiff(side('a', ''), { text: 'b' }, false)).toBe('unmasked');
    expect(shownDiff(side('a\nb', 'a'), side('a', 'a'), false)).toBe('unmasked');
    expect(shownDiff({ text: 'a' }, { text: 'b' }, true)).not.toBe('unmasked');
    expect(shownDiff(undefined, side('a', 'a'), false)).toBeUndefined();
  });
});
