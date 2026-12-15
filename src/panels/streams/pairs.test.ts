import { describe, expect, it } from 'vitest';
import { parsePairs } from './pairs';

describe('headers and properties as typed', () => {
  it('reads name: value lines in order, a header name twice included', () => {
    expect(parsePairs('trace-id: abc\n\n x: 1 \ntrace-id: def', { what: 'Header', unique: false })).toEqual({
      pairs: [
        ['trace-id', 'abc'],
        ['x', '1'],
        ['trace-id', 'def'],
      ],
      problems: [],
    });
  });

  it('flags a line without a colon instead of dropping it from what is sent', () => {
    const r = parsePairs('source: conduit\nbroken line\n: no name', { what: 'Properties', unique: true });
    expect(r.pairs).toEqual([['source', 'conduit']]);
    expect(r.problems).toEqual(['Properties line 2 has no colon: write it as name: value', 'Properties line 3 has no name before its colon']);
  });

  it('flags a property named twice, since only one value can go', () => {
    expect(parsePairs('a: 1\na: 2', { what: 'Properties', unique: true }).problems).toEqual(['Properties line 2 names a again: each name takes one value']);
  });

  it('keeps a value with colons whole', () => {
    expect(parsePairs('url: http://x:1/a', { what: 'Header', unique: false }).pairs).toEqual([['url', 'http://x:1/a']]);
  });
});
