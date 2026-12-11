import { describe, expect, it } from 'vitest';
import { jwtState, readJwt } from './jwt';

describe('JWT', () => {
  const b64url = (o: object) => btoa(JSON.stringify(o)).replace(/=+$/, '').replace(/\+/g, '-').replace(/\//g, '_');
  const token = (p: object) => `${b64url({ alg: 'HS256', typ: 'JWT' })}.${b64url(p)}.c2ln`;

  it('reads a token pasted with its header name', () => {
    const t = readJwt(`Authorization: Bearer ${token({ sub: 'u1', exp: 2000 })}`);
    expect(t.header.alg).toBe('HS256');
    expect(t.payload).toEqual({ sub: 'u1', exp: 2000 });
    expect(t.signature).toBe('c2ln');
  });

  it('says why a text is not a token', () => {
    expect(() => readJwt('a.b')).toThrow(/three parts/);
    expect(() => readJwt('a.b.c.d.e')).toThrow(/encrypted/);
    expect(() => readJwt(`${b64url({ alg: 'none' })}.bm90IGpzb24.`)).toThrow(/payload is not JSON/);
  });

  it('tells expired, valid and not yet valid apart by exp and nbf', () => {
    const now = 1_000_000_000;
    expect(jwtState({ exp: 999_999 }, now)).toEqual({ kind: 'expired', at: 999_999_000 });
    expect(jwtState({ exp: 1_000_001 }, now)).toEqual({ kind: 'valid', until: 1_000_001_000 });
    expect(jwtState({ nbf: 1_000_001, exp: 2_000_000 }, now)).toEqual({ kind: 'not-yet', from: 1_000_001_000 });
    expect(jwtState({}, now)).toEqual({ kind: 'valid', until: undefined });
  });
});
