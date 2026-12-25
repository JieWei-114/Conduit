import { describe, expect, it } from 'vitest';
import { dangerHint, scopeOf, splitArgs, targetDeleted } from './redisArgs';

describe('splitArgs', () => {
  it('splits on spaces and groups quoted words', () => {
    expect(splitArgs('SET  k   "a b"')).toEqual({ args: ['SET', 'k', 'a b'] });
    expect(splitArgs("HSET h f 'x y'")).toEqual({ args: ['HSET', 'h', 'f', 'x y'] });
    expect(splitArgs('GET pre"fix"')).toEqual({ args: ['GET', 'prefix'] });
  });

  it('takes a value with both kinds of quote, as redis-cli does', () => {
    expect(splitArgs(`SET k "say \\"it's\\""`)).toEqual({ args: ['SET', 'k', `say "it's"`] });
    expect(splitArgs(`SET k 'it\\'s "fine"'`)).toEqual({ args: ['SET', 'k', `it's "fine"`] });
  });

  it('reads escapes in double quotes and keeps backslashes in single ones', () => {
    expect(splitArgs('SET k "a\\nb\\x41\\\\"')).toEqual({ args: ['SET', 'k', 'a\nbA\\'] });
    expect(splitArgs("SET k 'C:\\path\\n'")).toEqual({ args: ['SET', 'k', 'C:\\path\\n'] });
  });

  it('refuses what redis-cli refuses instead of sending it cut short', () => {
    expect(splitArgs('SET qa:q "unterminated')).toEqual({ error: 'the double quote at column 10 is never closed' });
    expect(splitArgs("SET k 'open")).toEqual({ error: 'the single quote at column 7 is never closed' });
    expect(splitArgs('SET k "a"b')).toEqual({ error: 'the closing quote at column 9 must be followed by a space' });
    expect(splitArgs('SET k "a\\\\"')).toEqual({ args: ['SET', 'k', 'a\\'] });
  });
});

describe('what a batch acts on', () => {
  it('names every database for FLUSHALL, not the one in the URL', () => {
    expect(scopeOf('127.0.0.1:6381/3', [['FLUSHALL']])).toBe('every database of 127.0.0.1:6381');
    expect(scopeOf('127.0.0.1:6381/3', [['flushdb']])).toBe('127.0.0.1:6381/3');
    expect(scopeOf('127.0.0.1:6381', [['SELECT', '2'], ['DEL', 'k']])).toBe('127.0.0.1:6381 (this script switches database)');
  });
});

describe('a batch that deletes the target key', () => {
  const ok = (argv: string[], reply: unknown) => ({ argv, ok: true, reply });
  it('lets go of it when DEL removed every key it named, or GETDEL found it', () => {
    expect(targetDeleted([ok(['DEL', 'k'], 1)], 'k')).toBe(true);
    expect(targetDeleted([ok(['UNLINK', 'k', 'j'], 2)], 'k')).toBe(true);
    expect(targetDeleted([ok(['GETDEL', 'k'], 'v')], 'k')).toBe(true);
  });
  it('not when it cannot be sure which key went', () => {
    expect(targetDeleted([ok(['DEL', 'k', 'j'], 1)], 'k')).toBe(false);
    expect(targetDeleted([ok(['GETDEL', 'k'], null)], 'k')).toBe(false);
    expect(targetDeleted([{ argv: ['DEL', 'k'], ok: false }], 'k')).toBe(false);
    expect(targetDeleted([ok(['DEL', 'other'], 1)], 'k')).toBe(false);
  });
  it('not when a later command names it again (DEL k then SET k v leaves k there)', () => {
    expect(targetDeleted([ok(['DEL', 'k'], 1), ok(['SET', 'k', 'v'], 'OK')], 'k')).toBe(false);
    expect(targetDeleted([ok(['SET', 'k', 'v'], 'OK'), ok(['DEL', 'k'], 1)], 'k')).toBe(true);
  });
});

describe('the warning beside Run', () => {
  it('names every command that changes things, FLUSHALL with its reach', () => {
    expect(dangerHint('DEL')).toBe('DEL can delete, take out, block or reconfigure');
    expect(dangerHint('FLUSHALL')).toBe('FLUSHALL empties every database on the server, not only the one in use');
    // DEL was dropped from the hint when FLUSHALL came with it
    expect(dangerHint('DEL, FLUSHALL')).toBe(
      'FLUSHALL empties every database on the server, not only the one in use; DEL can delete, take out, block or reconfigure',
    );
  });
});
