import { parseJson, stringifyJson } from './json';
import { execFileSync } from 'node:child_process';
import { describe, expect, it } from 'vitest';
import {
  fmtBytes,
  storedBytes,
  isSensitiveHeader,
  MASK,
  maskDeep,
  maskHeaders,
  maskHeaderValue,
  maskQuery,
  maskUrl,
  shellQuote,
} from './share';

const HOSTILE = [
  '',
  'plain',
  "it's",
  'a b\tc',
  '$(id) `id` $HOME ${x} !! * ? ~ ; | & > <',
  'line1\nline2',
  'cr\rlf\r\n',
  'back\\slash \\n literal',
  "mixed ' and \n and \\",
  '\x00x\x01\x1b[31m\x7f',
  '{"json": "value with \'quotes\'"}',
];

describe('shellQuote', () => {
  for (const shell of ['bash', 'zsh']) {
    it(`${shell} reads back exactly what was quoted`, () => {
      for (const s of HOSTILE) {
        if (s.includes('\x00')) continue;
        const out = execFileSync(shell, ['-c', `printf %s ${shellQuote(s)}`], { encoding: 'utf8' });
        expect(out).toBe(s);
      }
    });
  }

  it('never lets a newline end a continued command', () => {
    for (const s of HOSTILE) expect(shellQuote(s)).not.toMatch(/[\n\r]/);
  });
});

describe('isSensitiveHeader', () => {
  it('flags credential names', () => {
    for (const n of ['Authorization', 'x-api-key', 'Cookie', 'Set-Cookie', 'X-Auth-Token', 'client_secret', 'password', 'x-signature', 'sig', 'x-sig'])
      expect(isSensitiveHeader(n), n).toBe(true);
  });

  it('leaves ordinary names alone', () => {
    for (const n of ['content-type', 'accept', 'user-agent', 'x-request-id', 'signal', 'design'])
      expect(isSensitiveHeader(n), n).toBe(false);
  });

  it('judges whole words, as the store does: ordinary data names hold no credential', () => {
    // a word inside another word is not that word; a setting about a credential is not one
    for (const n of ['author', 'authorId', 'keyword', 'monkey', 'monkey-1', 'keys', 'sessionCount', 'token_count', 'auth_type', 'passport', 'password_policy'])
      expect(isSensitiveHeader(n), n).toBe(false);
    for (const n of ['key', 'X-Webhook-Key', 'apikey', 'accessToken', 'Session-Id', 'JSESSIONID', 'PHPSESSID', 'my_passwd', 'X-Hub-Signature-256', 'pass'])
      expect(isSensitiveHeader(n), n).toBe(true);
  });
});

describe('maskQuery', () => {
  it('blanks credential values and keeps the rest as written', () => {
    expect(maskQuery('a=1&token=abc&b=%20x')).toBe(`a=1&token=${MASK}&b=%20x`);
  });

  it('judges an encoded key by its decoded name', () => {
    expect(maskQuery('api%5Fkey=abc')).toBe(`api%5Fkey=${MASK}`);
    expect(maskQuery('access+token=abc')).toBe(`access+token=${MASK}`);
  });

  it('survives a malformed escape and a key without a value', () => {
    expect(maskQuery('%E0%A4%A=1&token')).toBe('%E0%A4%A=1&token');
  });
});

describe('maskUrl', () => {
  it('blanks the userinfo password and keeps the user', () => {
    expect(maskUrl('postgres://me:s3cret@db:5432/app')).toBe(`postgres://me:${MASK}@db:5432/app`);
  });

  it('blanks all of a password that itself holds an @', () => {
    const out = maskUrl('https://me:p@ss@host/path');
    expect(out).toBe(`https://me:${MASK}@host/path`);
    expect(out).not.toContain('ss@');
  });

  it('leaves a user without a password alone', () => {
    expect(maskUrl('ssh://git@host/repo')).toBe('ssh://git@host/repo');
  });

  it('does not take an @ in the path or query for userinfo', () => {
    expect(maskUrl('https://host/users/a:b@c')).toBe('https://host/users/a:b@c');
    expect(maskUrl('https://host/p?mail=a:b@c')).toBe('https://host/p?mail=a:b@c');
  });

  it('blanks credential query values but not the fragment', () => {
    expect(maskUrl('https://h/p?api_key=abc&x=1#token=keep')).toBe(`https://h/p?api_key=${MASK}&x=1#token=keep`);
  });
});

describe('header masking', () => {
  it('keeps the auth scheme word so the shape stays readable', () => {
    expect(maskHeaderValue('Authorization', 'Bearer abc.def')).toBe(`Bearer ${MASK}`);
    expect(maskHeaderValue('Authorization', 'Basic dXNlcjpw')).toBe(`Basic ${MASK}`);
    expect(maskHeaderValue('x-api-key', 'abc')).toBe(MASK);
    expect(maskHeaderValue('accept', 'text/plain')).toBe('text/plain');
  });

  it('masks a header map by name', () => {
    expect(maskHeaders({ cookie: 'sid=1', accept: 'x' })).toEqual({ cookie: MASK, accept: 'x' });
  });
});

describe('maskDeep', () => {
  it('keeps big integers as they are', () => {
    const v = parseJson('{"id":12345678901234567890,"token":"abc"}');
    expect(stringifyJson(maskDeep(v, [], true))).toBe('{"id":12345678901234567890,"token":"' + MASK + '"}');
  });
  it('masks secret values inside the data, keeping the JSON valid', () => {
    const out = maskDeep({ a: 'x hunter22 y', n: [{ b: 'hunter22' }], ok: true }, ['hunter22']) as any;
    expect(JSON.stringify(out)).not.toContain('hunter22');
    expect(out.ok).toBe(true);
    expect(out.a.startsWith('x ')).toBe(true);
  });

  it('blanks credential-named string fields only when asked', () => {
    expect(maskDeep({ token: 'abc', count: 3 }, [], true)).toEqual({ token: MASK, count: 3 });
    expect(maskDeep({ token: 'abc' }, [])).toEqual({ token: 'abc' });
  });
});

describe('storedBytes', () => {
  it('counts what a string takes in the data file, escaped twice, as the store writes it', () => {
    // the data file holds JSON.stringify of each panel's JSON.stringify'd value
    const onDisk = (s: string) => new TextEncoder().encode(JSON.stringify(JSON.stringify(s))).length - 2 - 4;
    for (const s of ['plain', 'a "quoted" \\ path', '订单 ü 😀', 'line\nbreak\ttab\u0001', ''])
      expect(storedBytes(s), JSON.stringify(s)).toBe(onDisk(s));
  });
});

describe('fmtBytes', () => {
  it('picks the unit', () => {
    expect(fmtBytes(0)).toBe('0 B');
    expect(fmtBytes(1023)).toBe('1023 B');
    expect(fmtBytes(1536)).toBe('1.5 KB');
    expect(fmtBytes(3 * 1048576)).toBe('3.0 MB');
  });
});
