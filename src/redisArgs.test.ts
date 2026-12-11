import { describe, expect, it } from 'vitest';
import { tokenize } from './redisArgs';

describe('tokenize', () => {
  it('splits on spaces and groups quoted words', () => {
    expect(tokenize('SET  k   "a b"')).toEqual(['SET', 'k', 'a b']);
    expect(tokenize("HSET h f 'x y'")).toEqual(['HSET', 'h', 'f', 'x y']);
    expect(tokenize('GET pre"fix"')).toEqual(['GET', 'prefix']);
  });

  it('takes a value with both kinds of quote, as redis-cli does', () => {
    expect(tokenize(`SET k "say \\"it's\\""`)).toEqual(['SET', 'k', `say "it's"`]);
    expect(tokenize(`SET k 'it\\'s "fine"'`)).toEqual(['SET', 'k', `it's "fine"`]);
  });

  it('reads escapes in double quotes and keeps backslashes in single ones', () => {
    expect(tokenize('SET k "a\\nb\\x41\\\\"')).toEqual(['SET', 'k', 'a\nbA\\']);
    expect(tokenize("SET k 'C:\\path\\n'")).toEqual(['SET', 'k', 'C:\\path\\n']);
  });
});
