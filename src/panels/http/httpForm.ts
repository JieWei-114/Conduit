/** An HTTP request as the panel's form holds it, and what is sent for it: used by Send, by Send many
 *  and by a flow's step, so all three send the same thing. */
import { AUTH_DEFAULTS, authHeader, type AuthState } from '../../components/AuthBox';
import type { Answer, Check, Fill } from '../../lib/checks';
import { fmtBytes } from '../../lib/share';
import type { AttemptError, AttemptLog } from '../../lib/types';
import { appendQuery } from '../../lib/url';
import { NO_REQUEST_VARS, resolve, usesVars, type Env, type RequestVars } from '../../lib/vars';

export const LS_SAVED = 'conduit.http.saved.v1';

/** A method name as HTTP allows it (a token): PURGE, PROPFIND, QUERY and the like are sent too. */
export const METHOD_RE = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
/** What Conduit's server takes in one request; files travel base64, a third larger. */
export const REQUEST_MAX = 48 * 1024 * 1024;

export type BodyKind = 'none' | 'json' | 'raw' | 'form' | 'multipart';

export interface KV {
  key: string;
  value: string;
}
export interface FileItem {
  field: string;
  name: string;
  contentB64: string;
  /** its content is not kept (a draft, History or a saved request): it must be picked again */
  missing?: boolean;
}

export interface HttpForm {
  method: string;
  url: string;
  query: KV[];
  headers: string; // extra headers, k: v per line
  auth: AuthState;
  bodyKind: BodyKind;
  body: string; // json/raw text
  form: KV[];
  files: FileItem[];
  timeoutMs: string;
  /** follow redirects (the default), or show the redirect itself */
  followRedirects: boolean;
  /** send even when the server's certificate cannot be verified */
  insecure: boolean;
  /** `{{name}}` variables, computed values and response extraction for this request. */
  vars: RequestVars;
  /** What the answer is to be: ticked or crossed after each send. */
  checks: Check[];
  /** The body was cut where it was kept (History, or a draft over 1 MB): its whole length in
   *  characters. It is not sent, nor saved, until the whole body is put back (pasted over all of
   *  it, or cleared and written again): an edit inside it keeps it cut. */
  bodyCut?: number;
}

export interface HttpResult {
  ok: boolean;
  status?: number;
  statusText?: string;
  headers?: Record<string, string>;
  bodyText?: string;
  truncated?: boolean;
  durationMs?: number;
  size?: number;
  error?: string;
  binary?: boolean;
  contentType?: string;
  bodyBase64?: string;
  /** false when the body was cut and the server did not say how long it is */
  sizeKnown?: boolean;
  /** bytes of the body read and shown (after decoding) */
  shownBytes?: number;
  /** the Content-Encoding undone to show the body, its decoded size, and whether that is all */
  decoded?: { encoding: string; bytes: number; complete: boolean };
  /** why a compressed body is shown as received, or only in part */
  decodeError?: string;
  /** why the body broke off after the part shown (the connection failed while it was counted) */
  bodyError?: string;
  /** where the request ended up, when redirects were followed */
  finalUrl?: string;
  redirects?: { status: number; url: string }[];
  /** why, when the request was sent and failed on the way */
  detail?: AttemptError;
  log?: AttemptLog;
  /** its variables as they were then, for its checks */
  fill?: Fill;
  /** the secret values this request was sent with, masked out of a copied log */
  secrets?: string[];
}


export const DEFAULTS: HttpForm = {
  method: 'GET',
  url: '',
  query: [],
  headers: '',
  auth: AUTH_DEFAULTS,
  bodyKind: 'none',
  body: '',
  form: [],
  files: [],
  timeoutMs: '15000',
  followRedirects: true,
  insecure: false,
  vars: NO_REQUEST_VARS,
  checks: [],
};


/** Merge saved partial into DEFAULTS, keeping nested objects complete. */
export function hydrate(saved: Partial<HttpForm>): HttpForm {
  return {
    ...DEFAULTS,
    ...saved,
    auth: { ...AUTH_DEFAULTS, ...(saved.auth ?? {}) },
    query: saved.query ?? [],
    form: saved.form ?? [],
    files: (saved.files ?? []).map((f) => (f.contentB64 ? f : { ...f, missing: true })),
    vars: { ...NO_REQUEST_VARS, ...(saved.vars ?? {}) },
    checks: saved.checks ?? [],
  };
}


export function chars(n: number): string {
  return `${n.toLocaleString('en-US')} character${n === 1 ? '' : 's'}`;
}

/** Why `f` cannot be sent as it stands, or null. */
export function notReady(f: HttpForm): string | null {
  const url = f.url.trim();
  if (!url) return 'Enter a URL first.';
  if (schemeMissing(url)) return 'Start the URL with http:// or https://.';
  if (!METHOD_RE.test(f.method)) return 'The method is one word of letters, such as GET or PURGE.';
  if (!timeoutOk(f.timeoutMs)) return 'Timeout is a whole number of milliseconds, 1 or more.';
  if (f.bodyCut && sendsBody(f) && (f.bodyKind === 'json' || f.bodyKind === 'raw'))
    return `Only the first ${chars(f.body.length)} of this body (${f.bodyCut.toLocaleString('en-US')}) were kept: put the whole body back to send it.`;
  if (sendsBody(f) && f.bodyKind === 'multipart') {
    const missing = f.files.filter((x) => x.missing).map((x) => x.name);
    if (missing.length) return `Pick ${missing.join(', ')} again: file content is not kept.`;
    const size = f.files.reduce((n, x) => n + x.contentB64.length, 0) + f.body.length;
    if (size > REQUEST_MAX) return `The files come to ${fmtBytes((size * 3) / 4)}; Conduit sends at most about ${fmtBytes((REQUEST_MAX * 3) / 4)} in one request.`;
  }
  return null;
}

/** Whether `url` lacks a scheme; a `{{variable}}` at the start can hold one. */
export function schemeMissing(url: string): boolean {
  const u = url.trim();
  return !!u && !/^[a-z][a-z0-9+.-]*:\/\//i.test(u) && !u.startsWith('{{');
}

export function timeoutOk(t: string): boolean {
  return /^\d+$/.test(t.trim()) && Number(t) >= 1;
}


/** Whether `f` sends a body at all. */
export function sendsBody(f: HttpForm): boolean {
  return f.bodyKind !== 'none' && f.method !== 'GET' && f.method !== 'HEAD';
}

/**
 * The text fields `f` will actually send that may hold `{{name}}` references, keyed by how
 * an error should name them. Fields a send leaves out (another auth type's, a body on GET)
 * are not filled, so a stale reference there cannot block the request.
 */
export function templatesOf(f: HttpForm): Record<string, string> {
  const t: Record<string, string> = { URL: f.url, headers: f.headers };
  if (f.auth.type === 'bearer' || f.auth.type === 'oauth2') t['auth token'] = f.auth.bearer;
  if (f.auth.type === 'basic') {
    t['auth user'] = f.auth.basicUser;
    t['auth password'] = f.auth.basicPass;
  }
  if (f.auth.type === 'raw') t['auth value'] = f.auth.raw;
  f.query.forEach((q, i) => {
    t[`query param ${i + 1} name`] = q.key;
    t[`query param ${i + 1} value`] = q.value;
  });
  if (sendsBody(f) && (f.bodyKind === 'json' || f.bodyKind === 'raw')) t.body = f.body;
  if (sendsBody(f) && (f.bodyKind === 'form' || f.bodyKind === 'multipart'))
    f.form.forEach((q, i) => {
      t[`form field ${i + 1} name`] = q.key;
      t[`form field ${i + 1} value`] = q.value;
    });
  return t;
}

/** `f` with the fields `templatesOf(f)` named replaced by their filled values in `r`. */
export function applyRendered(f: HttpForm, r: Record<string, string>): HttpForm {
  const v = (key: string, fallback: string) => r[key] ?? fallback;
  return {
    ...f,
    url: v('URL', f.url),
    headers: v('headers', f.headers),
    body: v('body', f.body),
    auth: {
      ...f.auth,
      bearer: v('auth token', f.auth.bearer),
      basicUser: v('auth user', f.auth.basicUser),
      basicPass: v('auth password', f.auth.basicPass),
      raw: v('auth value', f.auth.raw),
    },
    query: f.query.map((q, i) => ({ key: v(`query param ${i + 1} name`, q.key), value: v(`query param ${i + 1} value`, q.value) })),
    form: f.form.map((q, i) => ({ key: v(`form field ${i + 1} name`, q.key), value: v(`form field ${i + 1} value`, q.value) })),
  };
}

/**
 * Request headers of `f`: the extra header lines, then its Authorization. Names are matched
 * without case, so one name is sent once: a later line replaces an earlier one, and the Auth
 * box replaces an Authorization line.
 */
export function headersOf(f: HttpForm): Record<string, string> {
  const out: Record<string, string> = {};
  const put = (k: string, v: string) => {
    for (const old of Object.keys(out)) if (old.toLowerCase() === k.toLowerCase()) delete out[old];
    out[k] = v;
  };
  for (const line of f.headers.split('\n')) {
    const i = line.indexOf(':');
    if (i > 0) put(line.slice(0, i).trim(), line.slice(i + 1).trim());
  }
  const a = authHeader(f.auth);
  if (a) put('authorization', a);
  return out;
}

/** The headers `f` sends: its own, plus a content type for a JSON or text body that names none
 *  (a server reading a body by its type would otherwise not read it at all). */
export function sentHeadersOf(f: HttpForm): Record<string, string> {
  const headers = headersOf(f);
  const named = Object.keys(headers).some((k) => k.toLowerCase() === 'content-type');
  if (sendsBody(f) && !named && f.bodyKind === 'json') headers['content-type'] = 'application/json';
  if (sendsBody(f) && !named && f.bodyKind === 'raw') headers['content-type'] = 'text/plain; charset=utf-8';
  return headers;
}


/** The URL of `f` with its query parameters appended. */
export function urlOf(f: HttpForm): string {
  const active = f.query.filter((q) => q.key);
  if (!active.length) return f.url;
  const qs = active.map((q) => `${encodeURIComponent(q.key)}=${encodeURIComponent(q.value)}`).join('&');
  return appendQuery(f.url, qs);
}


/** `f` with its `{{variables}}` filled in, and the secret values used. Throws naming what could not
 *  be filled; nothing is to be sent then. */
export async function fillHttp(f: HttpForm, env: Env | undefined, signal?: AbortSignal): Promise<{ form: HttpForm; secrets: string[] }> {
  const templates = templatesOf(f);
  if (!usesVars(Object.values(templates), f.vars)) return { form: f, secrets: [] };
  const { rendered, secrets } = await resolve(templates, f.vars, env, signal);
  return { form: applyRendered(f, rendered), secrets };
}

/** What `/api/http/send` takes for a form whose variables are filled in. */
export function httpRequest(out: HttpForm) {
  return {
    url: urlOf(out),
    method: out.method,
    headers: sentHeadersOf(out),
    bodyKind: out.bodyKind === 'json' ? 'raw' : out.bodyKind,
    body: out.body,
    form: out.form.filter((f) => f.key),
    files: out.files.filter((f) => f.field && f.name && !f.missing),
    timeoutMs: Number(out.timeoutMs) || 15000,
    followRedirects: out.followRedirects,
    insecure: out.insecure,
  };
}

/** The answer to an HTTP request as checks read it. */
export function httpAnswer(r: HttpResult & { ms?: number }): Answer {
  return {
    ok: r.ok,
    good: r.ok && (r.status ?? 0) >= 200 && (r.status ?? 0) < 400,
    code: r.ok ? String(r.status ?? '') : '',
    label: r.ok ? `${r.status} ${r.statusText ?? ''}`.trim() : (r.error ?? 'failed'),
    headers: r.headers ?? {},
    body: r.binary ? '' : (r.bodyText ?? ''),
    cut: !!r.truncated || !!r.bodyError,
    lost: [502, 503, 504].includes(r.status ?? 0),
    ms: r.ms ?? r.durationMs ?? 0,
  };
}

/** A method that is sent only to read. */
export const onlyReads = (method: string) => ['GET', 'HEAD', 'OPTIONS'].includes(method.toUpperCase());
