import { describe, expect, it } from 'vitest';
import { entries, keyChange, LUA_EXAMPLES, luaNotes, tally } from './lua';

describe('luaNotes', () => {
  it('names a key written in the script, by line, and leaves comments and strings alone', () => {
    const s = "-- redis.call('GET', 'old')\nlocal x = \"redis.call\"\nredis.call('SET', 'stock', 1)\nredis.call('PUBLISH', 'news', 'x')\nredis.call('GET', KEYS[1])";
    expect(luaNotes(s, 1, 0).map((n) => [n.line, /'stock'/.test(n.text)])).toEqual([[3, true]]);
  });
  it('says which KEYS and ARGV are missing', () => {
    const notes = luaNotes("return redis.call('SET', KEYS[2], ARGV[1])", 1, 0);
    expect(notes.map((n) => n.text)).toEqual(['KEYS[2] is used, but only 1 key is given: it will be nil.', 'ARGV[1] is used, but no arguments are given: it will be nil.']);
  });
  it('has nothing to say about the examples', () => {
    for (const e of LUA_EXAMPLES) expect(luaNotes(e.script, entries(e.keys).length, entries(e.args).length), e.name).toEqual([]);
  });
});

describe('entries, tally, keyChange', () => {
  it('keeps an empty argument in the middle', () => {
    expect(entries('a\n\nb\n')).toEqual(['a', '', 'b']);
    expect(entries('')).toEqual([]);
  });
  it('counts equal replies', () => {
    expect(tally(['0', '1', '0'])).toEqual([{ reply: '0', n: 2 }, { reply: '1', n: 1 }]);
  });
  it('does not take a TTL counting down for a change', () => {
    const k = { type: 'string', ttl: 60, value: '1' };
    expect(keyChange(k, { ...k, ttl: 58 })).toBe('no change');
    expect(keyChange(k, { ...k, ttl: -1 })).toBe('expiry removed');
    expect(keyChange(k, { ...k, value: '2', ttl: 90 })).toBe('changed, expiry renewed');
    expect(keyChange(null, k)).toBe('created');
  });
});
