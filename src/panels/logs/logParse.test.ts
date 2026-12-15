import { describe, expect, it } from 'vitest';
import { filterOf, parseLine } from './logParse';

const utc = (s: string) => Date.parse(s);

describe('parseLine', () => {
  it("reads a Deployment pod's JSON line, which comes apart from its pod's name", () => {
    // the server once sent `pod | {json}` as the text: the JSON level and time were missed, error
    // lines landed in "no level" and the merged view sorted by arrival. It now sends the pod
    // apart; this is the line as the page reads it.
    const p = parseLine('{"time":"2026-12-07T13:37:04Z","level":"error","msg":"boom"}');
    expect(p).toMatchObject({ ts: utc('2026-12-07T13:37:04Z'), level: 'error', message: 'boom' });
    expect(parseLine('web-7d9f-abc | {"level":"error","msg":"boom"}').level).toBeNull();
  });

  it('reads a JSON line: its time, level, message and fields', () => {
    const p = parseLine('{"@timestamp":"2026-12-07T13:37:04.120Z","level":"warn","msg":"slow query","ms":812}');
    expect(p.ts).toBe(utc('2026-12-07T13:37:04.120Z'));
    expect(p.level).toBe('warn');
    expect(p.message).toBe('slow query');
    expect(p.fields?.ms).toBe(812);
  });

  it('reads the times logs write: ISO with a zone, a plain local one, epoch s/ms/ns, nested and numeric levels', () => {
    expect(parseLine('2026-12-07T13:37:04+08:00 INFO up').ts).toBe(utc('2026-12-07T05:37:04Z'));
    expect(parseLine('2026-12-07 13:37:04,5 ERROR boom').ts).toBe(new Date(2026, 11, 7, 13, 37, 4, 500).getTime());
    expect(parseLine('1796621736 started').ts).toBe(1796621736000);
    expect(parseLine('[1796621736123] started').ts).toBe(1796621736123);
    expect(parseLine('{"time":1796621736123456789,"level":50,"msg":"x"}')).toMatchObject({ ts: 1796621736123.4568, level: 'error' });
    expect(parseLine('{"ts":"1796621736","log":{"level":"debug"},"message":"m"}')).toMatchObject({ ts: 1796621736000, level: 'debug', message: 'm' });
  });

  it('reads levels in text, including glog; says nothing when there is no time or level', () => {
    expect(parseLine('W1207 13:37:04.000 x.go:12] careful').level).toBe('warn');
    expect(parseLine('[error] it broke').level).toBe('error');
    expect(parseLine('level=info msg=ok').level).toBe('info');
    expect(parseLine('just some words')).toEqual({ ts: null, level: null, message: 'just some words', fields: null });
    // an error word inside another word is not a level
    expect(parseLine('no errors here').level).toBeNull();
    // a JSON-looking line that is not JSON is text
    expect(parseLine('{not json}').fields).toBeNull();
  });
});

describe('parseLine, what is not a time or a level', () => {
  it('leaves counts, dates further along, offsets and words in paths alone', () => {
    expect(parseLine('1234567890 bytes').ts).toBeNull();
    expect(parseLine('6012345678 called').ts).toBeNull();
    expect(parseLine('GET /r?from=2025-01-01T00:00:00Z 200').ts).toBeNull();
    expect(parseLine('2026-12-07 13:37:04 -1234 rows').ts).toBe(new Date(2026, 11, 7, 13, 37, 4).getTime());
    expect(parseLine('2026-12-07t13:37:04z ok').ts).toBe(Date.parse('2026-12-07T13:37:04Z'));
    expect(parseLine('INFO 2026-12-07T13:37:04Z up').ts).toBe(Date.parse('2026-12-07T13:37:04Z'));
    expect(parseLine('GET /api/debug 200').level).toBeNull();
    expect(parseLine('mail info@x.com sent').level).toBeNull();
    expect(parseLine('done, no error found').level).toBeNull();
    expect(parseLine('ERROR: disk full').level).toBe('error');
    expect(parseLine('ts=1 level=warn msg=x').level).toBe('warn');
  });
});

describe('parseLine, a source’s zone', () => {
  it('reads a time without a zone in the zone the source writes, and leaves one with a zone alone', () => {
    expect(parseLine('2026-12-07 13:37:04 INFO x', 0).ts).toBe(Date.parse('2026-12-07T13:37:04Z'));
    expect(parseLine('2026-12-07 13:37:04 INFO x', 480).ts).toBe(Date.parse('2026-12-07T05:37:04Z'));
    expect(parseLine('2026-12-07T13:37:04Z INFO x', 480).ts).toBe(Date.parse('2026-12-07T13:37:04Z'));
    expect(parseLine('{"time":"2026-12-07 13:37:04"}', -300).ts).toBe(Date.parse('2026-12-07T18:37:04Z'));
  });
});

describe('filterOf', () => {
  it('includes, excludes, any case, and as a pattern', () => {
    const f = filterOf('order', 'health', false);
    expect(f.test('Order 1 paid')).toBe(true);
    expect(f.test('order health check')).toBe(false);
    expect(filterOf('^ERR', '', true).test('ERROR x')).toBe(true);
    const bad = filterOf('(', '', true);
    expect(bad.error).toBeTruthy();
    expect(bad.test('anything')).toBe(false);
  });
});

// What a log or a settings file could hold to freeze the window: random bytes, and the shapes the
// patterns look for, repeated without ever completing (which makes a backtracking pattern slow).
const nasty = [
  '2026-12-07T13:37:04'.repeat(5000),
  '['.repeat(100_000) + 'ERROR',
  '1765114624'.repeat(10_000),
  'level='.repeat(50_000),
  '{"time":'.repeat(20_000),
  'I1207 13:37:04 '.repeat(10_000) + '\u0000',
  ' '.repeat(200_000) + 'x',
  '2026-12-07 13:37:04.' + '9'.repeat(100_000),
  'a'.repeat(1 << 20),
];

function random(seed: number, n: number): string {
  let x = seed;
  const alphabet = '0123456789-:T Z.,[]{}"=levlWARNERRORinfo\\\n\té\u{1F600}';
  let s = '';
  for (let i = 0; i < n; i++) {
    x = (x * 1103515245 + 12345) & 0x7fffffff;
    s += [...alphabet][x % [...alphabet].length];
  }
  return s;
}

describe('hostile input', () => {
  it('reads any line quickly and without throwing', () => {
    for (const line of [...nasty, ...Array.from({ length: 2000 }, (_, i) => random(i + 1, 1 + (i % 400)))]) {
      const t0 = performance.now();
      expect(() => parseLine(line, 'local')).not.toThrow();
      expect(() => parseLine(line, 480)).not.toThrow();
      expect(performance.now() - t0, `${line.slice(0, 40)}… (${line.length})`).toBeLessThan(200);
    }
  });
});
