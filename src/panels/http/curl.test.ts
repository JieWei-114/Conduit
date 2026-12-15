import { describe, expect, it } from 'vitest';
import { parseCurl, shellWords, splitUrl, type CurlRequest } from './curl';

const req = (text: string) => {
  const r = parseCurl(text);
  if (!r || 'error' in r) throw new Error(`not parsed: ${JSON.stringify(r)}`);
  return r as CurlRequest;
};

describe('shellWords', () => {
  it("reads $'…' quoting, as Chrome's Copy as cURL writes a body with a quote or a newline", () => {
    expect(shellWords(`curl --data-raw $'{"a":"it\\'s"}\\n' -H $'x: \\x41\\u00e9'`)).toEqual(['curl', '--data-raw', `{"a":"it's"}\n`, '-H', 'x: Aé']);
  });

  it('joins adjacent quoted pieces and line continuations', () => {
    expect(shellWords(`curl 'a'"b"c \\\n  -H "x: \\"q\\""`)).toEqual(['curl', 'abc', '-H', 'x: "q"']);
  });
});

describe('splitUrl', () => {
  it('splits at the first ? and drops the fragment', () => {
    expect(splitUrl('https://h/p?a=1&next=/x?y=2#frag')).toEqual({ base: 'https://h/p', query: [{ key: 'a', value: '1' }, { key: 'next', value: '/x?y=2' }] });
    expect(splitUrl('https://h/p#top')).toEqual({ base: 'https://h/p', query: [] });
  });
});

describe('parseCurl', () => {
  it('reads attached short options and clusters: -XPOST, -sSLk', () => {
    const r = req(`curl -XPOST -sSLk https://h/x -d '{"a":1}'`);
    expect(r.method).toBe('POST');
    expect(r.followRedirects).toBe(true);
    expect(r.insecure).toBe(true);
    expect(r.bodyKind).toBe('json');
  });

  it('--json sets the JSON headers and keeps the body', () => {
    const r = req(`curl --json '{"a":1}' https://h/x`);
    expect(r.method).toBe('POST');
    expect(r.headers).toEqual(['Content-Type: application/json', 'Accept: application/json']);
    expect(r.body).toBe('{"a":1}');
  });

  it('joins several -d with & and reads a plain -d as form fields', () => {
    const r = req(`curl https://h/x -d a=1 -d 'b=two words' --data-urlencode 'c=x&y'`);
    expect(r.bodyKind).toBe('form');
    expect(r.form).toEqual([{ key: 'a', value: '1' }, { key: 'b', value: 'two words' }, { key: 'c', value: 'x&y' }]);
  });

  it('-G puts the data into the query of a GET', () => {
    const r = req(`curl -G https://h/search?x=0 -d q=cats --data-urlencode 'tag=a b'`);
    expect(r.method).toBe('GET');
    expect(r.query).toEqual([{ key: 'x', value: '0' }, { key: 'q', value: 'cats' }, { key: 'tag', value: 'a b' }]);
    expect(r.body).toBeUndefined();
  });

  it('-F makes a multipart body; a file is named to pick again', () => {
    const r = req(`curl https://h/up -F name=doc -F 'file=@/tmp/a.pdf;type=application/pdf'`);
    expect(r.method).toBe('POST');
    expect(r.bodyKind).toBe('multipart');
    expect(r.form).toEqual([{ key: 'name', value: 'doc' }]);
    expect(r.files).toEqual([{ field: 'file', name: 'a.pdf' }]);
    expect(r.notes.join()).toMatch(/a\.pdf/);
  });

  it('a file body is a note, not a gRPC-Web refusal', () => {
    const r = req(`curl https://h/x --data-binary @payload.json -H 'content-type: application/json'`);
    expect(r.notes.join()).toMatch(/payload\.json/);
    expect(parseCurl(`curl https://h/x -H 'content-type: application/grpc-web+proto' --data-binary @f`)).toEqual({ error: expect.stringMatching(/gRPC/) });
  });

  it('keeps an explicit Authorization header over -u, in either order, as curl does', () => {
    for (const cmd of [`curl https://h -H 'Authorization: Bearer tok' -u user:pass`, `curl https://h -u user:pass -H 'Authorization: Bearer tok'`]) {
      const r = req(cmd);
      expect(r.auth).toEqual({ type: 'bearer', bearer: 'tok' });
      expect(r.notes.join(' ')).toContain('-u is not used');
    }
    expect(req(`curl https://h -u user:pa:ss`).auth).toEqual({ type: 'basic', user: 'user', pass: 'pa:ss' });
  });

  it('reads cookies, --url, Bearer auth and -m', () => {
    const r = req(`curl --url https://h/x -b 'sid=1; t=2' -H 'Authorization: Bearer abc' -m 2.5`);
    expect(r.url).toBe('https://h/x');
    expect(r.headers).toEqual(['Cookie: sid=1; t=2']);
    expect(r.auth).toEqual({ type: 'bearer', bearer: 'abc' });
    expect(r.timeoutMs).toBe('2500');
  });

  it('keeps the type curl sends with a -d body that is not a form and names none', () => {
    const r = req(`curl https://h/x -d 'opaque text'`);
    expect(r.bodyKind).toBe('raw');
    expect(r.headers).toEqual(['Content-Type: application/x-www-form-urlencoded']);
    // one named in the command is kept as it is, not doubled
    const t = req(`curl https://h/x -H 'content-type: text/csv' -d 'a b'`);
    expect(t.headers).toEqual(['content-type: text/csv']);
  });

  it('keeps a raw body raw when its content type says so, and adds http:// to a bare host', () => {
    const r = req(`curl localhost:8080/x -H 'content-type: text/plain' -d 'a=1'`);
    expect(r.url).toBe('http://localhost:8080/x');
    expect(r.bodyKind).toBe('raw');
    expect(r.body).toBe('a=1');
  });
});
