import { describe, expect, it } from 'vitest';
import { healthRows, isHttpUrl } from './healthRows';

describe('health board lines', () => {
  it('keeps URLs and {{variable}} lines, and names every skipped line with why', () => {
    const r = healthRows('https://a/health\n\nexample.com/healthz\n{{base}}/ready\nftp://x/y\n  http://b  ');
    expect(r.urls).toEqual(['https://a/health', '{{base}}/ready', 'http://b']);
    expect(r.skipped).toEqual([
      { line: 3, text: 'example.com/healthz', why: 'no http:// or https:// at the start' },
      { line: 5, text: 'ftp://x/y', why: 'only http:// and https:// are checked' },
    ]);
  });

  it('checks a URL with a note after it, and says why a URL with a space is skipped', () => {
    const r = healthRows('https://x/health  # prod\nhttp://y/a b\nhttps://z/#frag');
    expect(r.urls).toEqual(['https://x/health', 'https://z/#frag']);
    expect(r.skipped).toEqual([{ line: 2, text: 'http://y/a b', why: 'a space inside the URL: write it as %20, or start a note after it with #' }]);
  });

  it('judges a filled-in line by its scheme', () => {
    expect(isHttpUrl('https://h:8443/x')).toBe(true);
    expect(isHttpUrl('h:8443/x')).toBe(false);
  });
});
