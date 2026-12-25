import { parseCurl, type CurlRequest } from '../http/curl';
import { isSensitiveHeader } from '../../lib/share';

export interface LoadRequest {
  method: string;
  url: string;
  headers: [string, string][];
  body: string;
}

/** The requests written in the box, a blank line between two: an address, `POST` and an address,
 *  or a curl command. Lines of one address each are one request each. */
export function readRequests(text: string): LoadRequest[] | { error: string } {
  const out: LoadRequest[] = [];
  for (const block of text.split(/\n\s*\n/).map((b) => b.trim())) {
    if (!block) continue;
    if (/^curl\s/i.test(block)) {
      const c = parseCurl(block);
      if (!c || 'error' in c) return { error: c ? c.error : 'the curl command could not be read' };
      if (c.files?.length || c.bodyKind === 'multipart') return { error: 'a request that uploads files is not tested here' };
      out.push(whole(c));
      continue;
    }
    for (const line of block.split('\n').map((l) => l.trim())) {
      const m = /^(?:([A-Za-z]+)\s+)?(\S+)$/.exec(line);
      if (!m) return { error: `this line is no request: ${line.slice(0, 80)}` };
      const url = /^https?:\/\//i.test(m[2]) ? m[2] : /^[\w.-]+(:\d+)?(\/|$)/.test(m[2]) ? `http://${m[2]}` : '';
      if (!url) return { error: `this is no address: ${m[2].slice(0, 80)}` };
      out.push({ method: (m[1] ?? 'GET').toUpperCase(), url, headers: [], body: '' });
    }
  }
  return out.length ? out : { error: 'write a request first' };
}

const pairs = (kv: { key: string; value: string }[]) => kv.map((x) => `${encodeURIComponent(x.key)}=${encodeURIComponent(x.value)}`).join('&');

/** A curl command's parts put together again as what is sent. */
function whole(c: CurlRequest): LoadRequest {
  const headers = c.headers.map((h): [string, string] => [h.slice(0, h.indexOf(':')).trim(), h.slice(h.indexOf(':') + 1).trim()]);
  const has = (name: string) => headers.some(([k]) => k.toLowerCase() === name);
  if (c.auth) headers.push(['Authorization', c.auth.type === 'bearer' ? `Bearer ${c.auth.bearer}` : c.auth.type === 'basic' ? `Basic ${btoa(unescape(encodeURIComponent(`${c.auth.user}:${c.auth.pass}`)))}` : c.auth.raw]);
  if (!has('content-type') && c.bodyKind === 'json') headers.push(['Content-Type', 'application/json']);
  if (!has('content-type') && c.bodyKind === 'form') headers.push(['Content-Type', 'application/x-www-form-urlencoded']);
  const url = c.query.length ? `${c.url}${c.url.includes('?') ? '&' : '?'}${pairs(c.query)}` : c.url;
  return { method: c.method, url, headers, body: c.bodyKind === 'form' ? pairs(c.form ?? []) : (c.body ?? '') };
}

/** Whether a credential is written out in it, not named as a variable: such a text is not kept. */
export function holdsSecret(text: string): boolean {
  const r = readRequests(text);
  const told = (k: string, v: string) => isSensitiveHeader(k) && !!v && !v.includes('{{');
  // half written, it cannot be told apart: any word for one counts
  if (!Array.isArray(r)) return /authorization|bearer|cookie|passw|secret|token|api[-_]?key/i.test(text);
  return r.some(
    (x) =>
      x.headers.some(([k, v]) => told(k, v)) ||
      /^https?:\/\/[^/?#]*:[^/?#]*@/i.test(x.url) ||
      [...`${x.url.split('?')[1] ?? ''}&${x.body}`.matchAll(/([\w.-]+)["']?\s*[=:]\s*["']?([^"'&,}\s]+)/g)].some(([, k, v]) => told(k, v)),
  );
}

/** Whether sending it over and over may change something. */
export const changes = (r: LoadRequest) => !['GET', 'HEAD', 'OPTIONS'].includes(r.method);

export const ms = (n: number) => (n < 10 ? `${n.toFixed(1)} ms` : n < 10_000 ? `${Math.round(n).toLocaleString()} ms` : `${(n / 1000).toFixed(1)} s`);

/** `p95` of now against before: `12% slower`; empty when within what two equal tests differ by. */
export function against(now: number, before: number): string {
  if (!before || !now) return '';
  const by = Math.round((now / before - 1) * 100);
  return Math.abs(by) < 10 ? 'about the same' : by > 0 ? `${by}% slower` : `${-by}% faster`;
}
