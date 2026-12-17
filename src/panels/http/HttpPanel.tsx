import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { SaveAs } from '../../components/SaveAs';
import { ConfirmButton } from '../../components/ConfirmButton';
import AuthBox, { AUTH_DEFAULTS, authHeader, type AuthState } from '../../components/AuthBox';
import { BodyView, BodyViewSeg, bodyViews, parseBody, type BodyViewKind } from '../../components/BodyView';
import { AttemptLogBar, CopyButton, OutcomeView, shareableLog } from '../../components/AttemptLog';
import type { AttemptError, AttemptLog } from '../../lib/types';
import { rowKeyDown, rowTabIndex } from '../../lib/rowNav';
import { RequestVarsBox } from '../../components/RequestVarsBox';
import { withoutSecretValues } from '../../components/VarList';
import { Empty, LongField, PanelHead, ReqTabs, Section, SEND_KEY, usePersist } from '../../components/ui';
import { EXAMPLES } from '../../lib/examples';
import { useExample } from '../../hooks/useExample';
import { aiBody, aiHeaders, aiSecrets, preparedVars, reportAiResult, secretRefs, useAiHeld, useAiPrepare, type AiTag, type PreparedVars } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { addFlags, tabScope, useFlagGuard, useFlagTabs } from '../../ai/AiFlags';
import {
  activeEnv,
  extractInto,
  type Extracted,
  maskSecrets,
  NO_REQUEST_VARS,
  previewVars,
  resolve,
  sentWithoutVars,
  usesVars,
  useEnvs,
  type RequestVars,
} from '../../lib/vars';
import { appendQuery } from '../../lib/url';
import { parseCurl, splitUrl, type CurlRequest } from './curl';
import { fmtBytes, isSensitiveHeader, MASK, maskDeep, maskHeaderValue, maskJsonBody, maskUrl, shellQuote, storedBytes } from '../../lib/share';
import { OPEN_HTTP, OPEN_REQUEST, type OpenHttp } from '../../lib/nav';

const LS_FORM = 'conduit.http.form.v2';
const LS_TABS = 'conduit.http.tabs.v1';
const LS_SAVED = 'conduit.http.saved.v1';
const LS_HISTORY = 'conduit.http.history.v1';
const HISTORY_MAX = 30;
/** What History keeps of a response body, and of a request body too long to send again from it. */
const SNAP_MAX = 20_000;
/** What the draft keeps of a request body across a reload, and History of one it can send again;
 *  a longer one is cut (see `bodyCut`). */
const DRAFT_BODY_MAX = 1024 * 1024;
/** What the request bodies of all History entries may take in the data file together (counted as
 *  it writes them, see `storedBytes`): past it, older entries' bodies are cut to SNAP_MAX. The tabs'
 *  draft bodies have as much again (DRAFT_BODIES_MAX), and History's response texts are at most
 *  30 × SNAP_MAX characters, so the HTTP panel stays well inside the 16 MB the store takes in one
 *  save, with room for every other panel. */
const HISTORY_BODIES_MAX = 4 * 1024 * 1024;
/** What the request bodies of all open tabs' drafts may take in the data file together: past it,
 *  the bodies of tabs other than the active one, last first, are cut (see `bodyCut`). */
const DRAFT_BODIES_MAX = 4 * 1024 * 1024;

const METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'];
/** A method name as HTTP allows it (a token): PURGE, PROPFIND, QUERY and the like are sent too. */
const METHOD_RE = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
/** What Conduit's server takes in one request; files travel base64, a third larger. */
const REQUEST_MAX = 48 * 1024 * 1024;
type BodyKind = 'none' | 'json' | 'raw' | 'form' | 'multipart';

interface KV {
  key: string;
  value: string;
}
interface FileItem {
  field: string;
  name: string;
  contentB64: string;
  /** its content is not kept (a draft, History or a saved request): it must be picked again */
  missing?: boolean;
}

interface HttpForm {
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
  /** The body was cut where it was kept (History, or a draft over 1 MB): its whole length in
   *  characters. It is not sent, nor saved, until the whole body is put back (pasted over all of
   *  it, or cleared and written again): an edit inside it keeps it cut. */
  bodyCut?: number;
}

interface HttpResult {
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
  /** the secret values this request was sent with, masked out of a copied log */
  secrets?: string[];
}

interface HttpHist {
  at: string;
  form: HttpForm;
  ok: boolean;
  status?: number;
  durationMs?: number;
  /**
   * the body (its first SNAP_MAX characters), or the error, and what the response said about
   * itself, so a restored entry reads as it did: why a failure failed, the status text, sizes,
   * the response headers and the record. All masked; the record's bodies are left out, being the
   * snapshot's text and the form's body already.
   */
  snapshot?: {
    text: string;
    truncated: boolean;
    detail?: AttemptError;
    log?: AttemptLog;
    statusText?: string;
    headers?: Record<string, string>;
    size?: number;
    sizeKnown?: boolean;
    cut?: boolean;
    binary?: boolean;
    contentType?: string;
    decoded?: HttpResult['decoded'];
    decodeError?: string;
    bodyError?: string;
  };
}

const DEFAULTS: HttpForm = {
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
};

const tryParse = parseBody;

function loadJson<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}

/** Merge saved partial into DEFAULTS, keeping nested objects complete. */
function hydrate(saved: Partial<HttpForm>): HttpForm {
  return {
    ...DEFAULTS,
    ...saved,
    auth: { ...AUTH_DEFAULTS, ...(saved.auth ?? {}) },
    query: saved.query ?? [],
    form: saved.form ?? [],
    files: (saved.files ?? []).map((f) => (f.contentB64 ? f : { ...f, missing: true })),
    vars: { ...NO_REQUEST_VARS, ...(saved.vars ?? {}) },
  };
}

/** Files as kept in storage: their names and fields, not their content (up to 25 MB each). */
function withoutFileContent(files: FileItem[]): FileItem[] {
  return files.map((f) => ({ field: f.field, name: f.name, contentB64: '', missing: true }));
}

/** `form` as kept without the user saving it: no auth, no secret variable values, no file content,
 *  and a body cut to `max` characters (marked, so it is not sent cut). */
function unsaved(form: HttpForm, max = DRAFT_BODY_MAX): HttpForm {
  return {
    ...form,
    ...cutBody(form, max),
    auth: AUTH_DEFAULTS,
    files: withoutFileContent(form.files),
    vars: { ...form.vars, vars: withoutSecretValues(form.vars.vars) },
  };
}

/** The body fields of `f` with its body cut to `max` characters, `bodyCut` holding the whole length. */
function cutBody(f: HttpForm, max: number): Pick<HttpForm, 'body' | 'bodyCut'> {
  if (f.body.length <= max) return { body: f.body, bodyCut: f.bodyCut };
  return { body: f.body.slice(0, max), bodyCut: f.bodyCut ?? f.body.length };
}

/** `sent` as History keeps it: like the draft, its body whole up to DRAFT_BODY_MAX so it can be
 *  sent again; a longer one, which could not be, only its first SNAP_MAX characters. */
function historyForm(sent: HttpForm): HttpForm {
  return unsaved(sent, sent.body.length > DRAFT_BODY_MAX ? SNAP_MAX : DRAFT_BODY_MAX);
}

/** `forms` (the first matters most) with their bodies within `budget` bytes of the data file
 *  together: the first keep theirs, a later one that does not fit is cut to SNAP_MAX characters
 *  (and says so, see `bodyCut`). */
function fitBodies(forms: HttpForm[], budget: number): HttpForm[] {
  let room = budget;
  return forms.map((f) => {
    const size = storedBytes(f.body);
    if (f.body.length <= SNAP_MAX || size <= room) {
      room = Math.max(0, room - size);
      return f;
    }
    const cut = { ...f, ...cutBody(f, SNAP_MAX) };
    room = Math.max(0, room - storedBytes(cut.body));
    return cut;
  });
}

/** `list` (newest first) with its request bodies within HISTORY_BODIES_MAX together. */
function fitHistory(list: HttpHist[]): HttpHist[] {
  const forms = fitBodies(list.map((h) => h.form), HISTORY_BODIES_MAX);
  return list.map((h, i) => (forms[i] === h.form ? h : { ...h, form: forms[i] }));
}

/** The request body a restored History entry's record shows: the text sent when the form holds it
 *  whole, else what was kept and why, never a cut, unfilled or left-over text passed off as sent. */
function keptRequestBody(f: HttpForm): string | null {
  if (!sendsBody(f)) return null;
  if (f.bodyKind === 'form' || f.bodyKind === 'multipart') return '(not kept in History: its fields are in the request form)';
  if (f.bodyCut) return `(not kept in History: ${chars(f.bodyCut)}, of which the request form holds the first ${chars(f.body.length)})`;
  const sent = sentWithoutVars(f.body);
  if (sent === null) return `(as written, before variables were filled in)\n${f.body}`;
  return sent || null;
}

/** A count of characters as the window says it: "20,000 characters". */
function chars(n: number): string {
  return `${n.toLocaleString('en-US')} character${n === 1 ? '' : 's'}`;
}

/** Why `f` cannot be sent as it stands, or null. */
function notReady(f: HttpForm): string | null {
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
function schemeMissing(url: string): boolean {
  const u = url.trim();
  return !!u && !/^[a-z][a-z0-9+.-]*:\/\//i.test(u) && !u.startsWith('{{');
}

function timeoutOk(t: string): boolean {
  return /^\d+$/.test(t.trim()) && Number(t) >= 1;
}

function hasAuth(a: AuthState): boolean {
  return !!(authHeader(a) || (a.type === 'oauth2' && (a.oauthClientId || a.oauthClientSecret)));
}

/** Whether `f` sends a body at all. */
function sendsBody(f: HttpForm): boolean {
  return f.bodyKind !== 'none' && f.method !== 'GET' && f.method !== 'HEAD';
}

/**
 * The text fields `f` will actually send that may hold `{{name}}` references, keyed by how
 * an error should name them. Fields a send leaves out (another auth type's, a body on GET)
 * are not filled, so a stale reference there cannot block the request.
 */
function templatesOf(f: HttpForm): Record<string, string> {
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
function applyRendered(f: HttpForm, r: Record<string, string>): HttpForm {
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
function headersOf(f: HttpForm): Record<string, string> {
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
function sentHeadersOf(f: HttpForm): Record<string, string> {
  const headers = headersOf(f);
  const named = Object.keys(headers).some((k) => k.toLowerCase() === 'content-type');
  if (sendsBody(f) && !named && f.bodyKind === 'json') headers['content-type'] = 'application/json';
  if (sendsBody(f) && !named && f.bodyKind === 'raw') headers['content-type'] = 'text/plain; charset=utf-8';
  return headers;
}

/** A file name for a downloaded body: the server's (Content-Disposition), else one from its type. */
function downloadName(headers: Record<string, string> | undefined, contentType: string | undefined): string {
  const cd = Object.entries(headers ?? {}).find(([k]) => k.toLowerCase() === 'content-disposition')?.[1] ?? '';
  const star = cd.match(/filename\*\s*=\s*(?:[\w-]+'[^']*')?([^;]+)/i);
  const plain = cd.match(/filename\s*=\s*"?([^";]+)"?/i);
  let name = '';
  try {
    name = star ? decodeURIComponent(star[1].trim().replace(/^"|"$/g, '')) : (plain?.[1].trim() ?? '');
  } catch {
    name = plain?.[1].trim() ?? '';
  }
  name = name.split(/[\\/]/).pop() ?? '';
  if (name) return name;
  const ct = (contentType ?? '').split(';')[0].trim();
  const ext: Record<string, string> = {
    'image/png': 'png', 'image/jpeg': 'jpg', 'image/gif': 'gif', 'image/webp': 'webp', 'image/svg+xml': 'svg', 'image/x-icon': 'ico',
    'application/pdf': 'pdf', 'application/zip': 'zip', 'application/gzip': 'gz', 'application/x-tar': 'tar', 'application/x-protobuf': 'pb',
    'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet': 'xlsx', 'application/vnd.openxmlformats-officedocument.wordprocessingml.document': 'docx',
    'application/vnd.ms-excel': 'xls', 'application/msword': 'doc', 'text/csv': 'csv', 'audio/mpeg': 'mp3', 'video/mp4': 'mp4', 'font/woff2': 'woff2',
    'application/wasm': 'wasm',
  };
  return `response.${ext[ct] ?? 'bin'}`;
}


/** The URL of `f` with its query parameters appended. */
function urlOf(f: HttpForm): string {
  const active = f.query.filter((q) => q.key);
  if (!active.length) return f.url;
  const qs = active.map((q) => `${encodeURIComponent(q.key)}=${encodeURIComponent(q.value)}`).join('&');
  return appendQuery(f.url, qs);
}

// ── Chrome-style request tabs: each tab is an independent request; history +
// saved requests are shared. Mirrors the gRPC panel.
interface HttpTab {
  id: number;
  form: HttpForm;
  /** set when the AI assistant prepared this request; its result is reported back */
  ai?: AiTag;
  /** opened from a webhook call: this scheme and host are where it arrived, to be changed */
  placeholder?: string;
}
/** Each form's JSON, worked out once per form: a form is replaced, never changed, on every edit,
 *  so telling which tabs have changes on each render costs no more than the tab that changed. */
const formTexts = new WeakMap<HttpForm, string>();
function formText(f: HttpForm): string {
  let text = formTexts.get(f);
  if (text === undefined) {
    text = JSON.stringify(f);
    formTexts.set(f, text);
  }
  return text;
}

/** The tabs as the draft kept them; `clean`: those that held nothing unsent when it was written
 *  (sent, saved or opened as they are), so closing one after a reload does not ask; `links`: the
 *  saved request each tab was opened from or saved as, by tab. */
function loadTabs(): { tabs: HttpTab[]; activeId: number; clean: number[]; links: Record<number, string> } {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_TABS) ?? 'null');
    if (raw && Array.isArray(raw.tabs) && raw.tabs.length) {
      const tabs: HttpTab[] = raw.tabs.map((t: any, i: number) => ({
        id: t.id ?? i + 1,
        form: hydrate(t.form ?? {}),
        ai: t.ai,
        ...(typeof t.placeholder === 'string' && t.placeholder ? { placeholder: t.placeholder } : {}),
      }));
      const activeId = tabs.some((t) => t.id === raw.activeId) ? raw.activeId : tabs[0].id;
      const clean = raw.tabs.filter((t: any) => t.clean === true).map((t: any, i: number) => t.id ?? i + 1);
      const links: Record<number, string> = Object.fromEntries(
        raw.tabs.flatMap((t: any, i: number) => (typeof t.saved === 'string' && t.saved ? [[t.id ?? i + 1, t.saved]] : [])),
      );
      return { tabs, activeId, clean, links };
    }
  } catch {
    /* fall through to migration */
  }
  // migrate a pre-tabs single form (LS_FORM), else start with one empty tab
  const old = loadJson<Partial<HttpForm>>(LS_FORM, {});
  return { tabs: [{ id: 1, form: hydrate(old) }], activeId: 1, clean: [], links: {} };
}

/** The form a parsed cURL command fills. */
function fromCurl(c: CurlRequest): Partial<HttpForm> {
  const auth: AuthState | undefined =
    c.auth?.type === 'bearer'
      ? { ...AUTH_DEFAULTS, type: 'bearer', bearer: c.auth.bearer }
      : c.auth?.type === 'basic'
        ? { ...AUTH_DEFAULTS, type: 'basic', basicUser: c.auth.user, basicPass: c.auth.pass }
        : c.auth?.type === 'raw'
          ? { ...AUTH_DEFAULTS, type: 'raw', raw: c.auth.raw }
          : undefined;
  return {
    method: c.method,
    url: c.url,
    query: c.query,
    headers: c.headers.join('\n'),
    ...(auth ? { auth } : {}),
    bodyKind: c.bodyKind ?? 'none',
    body: c.body ?? '',
    form: c.form ?? [],
    // curl reads files from disk; they are listed by name, to be picked again
    files: (c.files ?? []).map((f) => ({ ...f, contentB64: '', missing: true })),
    ...(c.followRedirects ? { followRedirects: true } : {}),
    ...(c.insecure ? { insecure: true } : {}),
  };
}

function KvTable({
  rows,
  onChange,
  ph,
}: {
  rows: KV[];
  onChange: (r: KV[]) => void;
  ph: [string, string];
}) {
  const display = [...rows, { key: '', value: '' }];
  const edit = (i: number, patch: Partial<KV>) => {
    const next = display.map((r, j) => (j === i ? { ...r, ...patch } : r));
    onChange(next.filter((r) => r.key || r.value));
  };
  return (
    <div className="kv">
      {display.map((r, i) => (
        <div key={i} className="kv-row" data-ai-row>
          <input
            placeholder={ph[0]}
            value={r.key}
            spellCheck={false}
            aria-label={`${ph[0]} ${i + 1}`}
            onChange={(e) => edit(i, { key: e.target.value })}
          />
          <LongField
            placeholder={ph[1]}
            value={r.value}
            spellCheck={false}
            aria-label={`${ph[1]} ${i + 1}`}
            onChange={(value) => edit(i, { value })}
          />
          {i < rows.length ? (
            <button
              type="button"
              className="btn-ghost btn-icon btn-danger"
              aria-label={`Remove ${r.key || 'row'}`}
              title="Remove"
              onClick={() => onChange(rows.filter((_, j) => j !== i))}
            >
              ✕
            </button>
          ) : (
            <span />
          )}
        </div>
      ))}
    </div>
  );
}

/** The response's size as the status line says it: on the wire, "over" when the server never said
 *  and it was too long to count; a compressed one also decoded ("41.2 KB gzip, 1.2 MB decoded"). */
function sizeText(r: HttpResult): string {
  const wire = `${r.sizeKnown === false ? 'over ' : ''}${fmtBytes(r.size ?? 0)}`;
  if (!r.decoded) return wire;
  return `${wire} ${r.decoded.encoding}, ${r.decoded.complete ? '' : 'at least '}${fmtBytes(r.decoded.bytes)} decoded`;
}

/** The label a request tab carries: its method, host and path (no query), so two tabs to one host
 *  are told apart. */
function tabText(f: HttpForm): string {
  const rest = f.url.trim().replace(/^[a-z][a-z0-9+.-]*:\/\//i, '').split(/[?#]/)[0];
  return `${f.method} ${rest.replace(/\/$/, '') || 'new'}`;
}

const ResponseBody = memo(function ResponseBody({
  result,
  parsed,
  view,
}: {
  result: HttpResult;
  parsed: unknown;
  view: string;
}) {
  if (result.binary && !result.bodyBase64)
    return (
      <div className="hint">
        Binary response ({result.contentType || 'unknown type'}, {sizeText(result)}). History keeps no binary bytes: Send again to
        download it.
      </div>
    );
  if (result.binary)
    return (
      <div>
        <div className="hint mb-2">
          Binary response ({result.contentType || 'unknown type'}, {sizeText(result)}), not shown as text.
          {result.truncated && ` Only its first ${fmtBytes(result.shownBytes ?? 0)} were read, so Download saves those only.`}
        </div>
        <button
          className="btn-secondary"
          title={result.truncated ? `Save the first ${fmtBytes(result.shownBytes ?? 0)} of the response to a file` : 'Save the binary response to a file'}
          onClick={() => {
            const bin = atob(result.bodyBase64 ?? '');
            const bytes = Uint8Array.from(bin, (ch) => ch.charCodeAt(0));
            const url = URL.createObjectURL(new Blob([bytes], { type: result.contentType || 'application/octet-stream' }));
            const a = document.createElement('a');
            a.href = url;
            a.download = downloadName(result.headers, result.contentType);
            a.click();
            // revoking at once can cancel the download in an embedded webview
            setTimeout(() => URL.revokeObjectURL(url), 1000);
          }}
        >
          {result.truncated ? `Download the first ${fmtBytes(result.shownBytes ?? 0)}` : 'Download'}
        </button>
      </div>
    );
  return <BodyView text={result.bodyText ?? ''} parsed={parsed} view={view as BodyViewKind} />;
});

export default function HttpPanel() {
  const init = useRef<ReturnType<typeof loadTabs> | null>(null);
  if (!init.current) init.current = loadTabs();
  const [tabs, setTabs] = useState<HttpTab[]>(init.current.tabs);
  const [activeId, setActiveId] = useState<number>(init.current.activeId);
  // what the assistant prepared here, for the list of what waits for the user and its Not now
  useAiHeld(
    'http',
    tabs.map((t) => t.ai),
    (id) => setTabs((ts) => ts.map((t) => (t.ai?.id === id ? { ...t, ai: undefined } : t))),
    (id) => {
      const t = tabs.find((x) => x.ai?.id === id);
      if (t) setActiveId(t.id);
    },
  );
  const active = tabs.find((t) => t.id === activeId) ?? tabs[0];
  const form = active.form;
  const setForm = (u: HttpForm | ((f: HttpForm) => HttpForm)) =>
    setTabs((ts) =>
      ts.map((t) => (t.id === active.id ? { ...t, form: typeof u === 'function' ? (u as (f: HttpForm) => HttpForm)(t.form) : u } : t)),
    );

  // file content is not kept (an earlier Conduit kept it): only the names, to pick again
  const [saved, setSaved] = useState<{ name: string; form: HttpForm }[]>(() =>
    loadJson<{ name: string; form: HttpForm }[]>(LS_SAVED, []).map((x) => ({ ...x, form: { ...x.form, files: withoutFileContent(x.form.files ?? []) } })),
  );
  // a saved request opened from elsewhere (⌘K): as if picked here
  useEffect(() => {
    const on = (e: Event) => {
      const s = saved.find((x) => x.name === (e as CustomEvent<string>).detail);
      if (s) openForm(hydrate(s.form), s.name);
    };
    window.addEventListener(OPEN_REQUEST, on);
    return () => window.removeEventListener(OPEN_REQUEST, on);
  });
  // a request sent here from another panel (a captured webhook call): a tab of its own
  useEffect(() => {
    const on = (e: Event) => {
      const r = (e as CustomEvent<OpenHttp>).detail;
      const id = nextId();
      const { base, query } = splitUrl(r.url);
      const form = hydrate({
        method: r.method,
        url: base,
        query,
        headers: r.headers,
        ...(r.authorization ? { auth: { ...AUTH_DEFAULTS, type: 'raw' as const, raw: r.authorization } } : {}),
        ...(r.body ? { body: r.body, bodyKind: tryParse(r.body) !== undefined ? ('json' as const) : ('raw' as const) } : {}),
      });
      bases.current[id] = JSON.stringify(form);
      setTabs((ts) => [...ts, { id, form, placeholder: r.placeholderOrigin }]);
      setActiveId(id);
      flash('Opened in a new tab: change the URL to where it should go, then Send');
    };
    window.addEventListener(OPEN_HTTP, on);
    return () => window.removeEventListener(OPEN_HTTP, on);
  });
  // which saved request each tab was opened from or saved as (per tab, as in gRPC; kept with the
  // draft, so a reload keeps it): the Save box offers that name and saves over it without asking
  // while it is as this tab last saw it; any other existing name, or that one saved from another
  // tab since, asks first, so a tab never silently replaces what another tab saved
  const [savedOf, setSavedOf] = useState<Record<number, string>>(() =>
    Object.fromEntries(Object.entries(init.current!.links).filter(([, name]) => saved.some((s) => s.name === name))),
  );
  const pickedSaved = savedOf[active.id] ?? '';
  /** each linked tab's saved request as it last saw it */
  const linkedAs = useRef<Record<number, string>>(null!);
  if (!linkedAs.current)
    linkedAs.current = Object.fromEntries(
      Object.entries(savedOf).map(([id, name]) => [id, JSON.stringify(hydrate(saved.find((s) => s.name === name)!.form))]),
    );
  const linkSaved = (id: number, name: string, as?: HttpForm) => {
    if (name && as) linkedAs.current[id] = JSON.stringify(hydrate(as));
    else delete linkedAs.current[id];
    setSavedOf((m) => {
      const c = { ...m };
      if (name) c[id] = name;
      else delete c[id];
      return c;
    });
  };
  // per-tab result & busy (in memory only), so parallel sends don't clobber
  const [resultsMap, setResultsMap] = useState<Record<number, HttpResult | null>>({});
  const [busyMap, setBusyMap] = useState<Record<number, boolean>>({});
  const result = resultsMap[activeId] ?? null;
  const busy = !!busyMap[activeId];
  const [showHeaders, setShowHeaders] = useState(false);
  const [logOpen, setLogOpen] = useState(false);
  const [respView, setRespView] = useState<BodyViewKind>('tree');
  const [hist, setHist] = useState<HttpHist[]>(() =>
    loadJson<HttpHist[]>(LS_HISTORY, []).map((h) => ({ ...h, form: { ...h.form, files: withoutFileContent(h.form.files ?? []) } })),
  );
  const [histFilter, setHistFilter] = useState('');
  const [tab, setTab] = useState<'response' | 'history'>('response');
  // each tab's form as it was last opened, sent or saved (in memory): a tab that differs has
  // changes of its own, and opening something else must not replace them
  const bases = useRef<Record<number, string>>(null!);
  if (!bases.current)
    bases.current = Object.fromEntries(
      init.current.tabs.filter((t) => init.current!.clean.includes(t.id)).map((t) => [t.id, JSON.stringify(t.form)]),
    );
  const isDirty = (t: HttpTab) => formText(t.form) !== (bases.current[t.id] ?? JSON.stringify(hydrate({ timeoutMs: t.form.timeoutMs })));
  // ids come from a counter, not from the last render: two opens in one moment get two tabs
  const lastId = useRef(0);
  const nextId = () => (lastId.current = Math.max(lastId.current, ...tabs.map((t) => t.id)) + 1);

  const set = <K extends keyof HttpForm>(k: K, v: HttpForm[K]) => setForm((f) => ({ ...f, [k]: v }));
  // where the response shows: on a phone it is below the whole form, so a Send scrolls to it
  const rightRef = useRef<HTMLDivElement>(null);
  const fileRef = useRef<HTMLInputElement>(null);
  const revealResponse = () => {
    const el = rightRef.current;
    if (!el) return;
    const top = el.getBoundingClientRect().top;
    if (top > window.innerHeight * 0.6 || top < 0) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
  };
  const aborts = useRef<Record<number, AbortController>>({});

  // which tabs hold nothing unsent changes on a Send or Save too, without a tab changing: kept with them
  const cleanIds = tabs.filter((t) => !isDirty(t)).map((t) => t.id).join(',');
  const persisted = useMemo(() => ({ tabs, activeId, cleanIds, savedOf }), [tabs, activeId, cleanIds, savedOf]);
  usePersist(LS_TABS, persisted, () => {
    // the active tab's body first, then the others in order, within DRAFT_BODIES_MAX together
    const order = [...tabs].sort((a, b) => Number(b.id === activeId) - Number(a.id === activeId));
    const fitted = fitBodies(order.map((t) => unsaved(t.form)), DRAFT_BODIES_MAX);
    const formOf = new Map(order.map((t, i) => [t.id, fitted[i]]));
    return JSON.stringify({
      tabs: tabs.map((t) => ({
        id: t.id,
        form: formOf.get(t.id),
        ai: t.ai,
        // still marked after a reload: the URL points at the webhook receiver until changed
        ...(t.placeholder ? { placeholder: t.placeholder } : {}),
        ...(isDirty(t) ? {} : { clean: true }),
        ...(savedOf[t.id] ? { saved: savedOf[t.id] } : {}),
      })),
      activeId,
    });
  });

  // ── tab operations ──────────────────────────────────────────────────────────
  const tabLabel = (t: HttpTab) => `${t.ai ? 'AI · ' : ''}${tabText(t.form)}`;
  const addTab = () => {
    const id = nextId();
    const origin = form.url.trim().match(/^[a-z][a-z0-9+.-]*:\/\/[^/?#\s]+/i)?.[0];
    const next = hydrate({ url: origin ? `${origin}/` : '', timeoutMs: form.timeoutMs, followRedirects: form.followRedirects, insecure: form.insecure });
    bases.current[id] = JSON.stringify(next);
    setTabs((ts) => [...ts, { id, form: next }]);
    setActiveId(id);
  };
  const closeTab = (id: number) => {
    if (tabs.length === 1) return;
    // a send still on its way is stopped: its answer has no tab to land in
    aborts.current[id]?.abort();
    delete bases.current[id];
    linkSaved(id, '');
    const idx = tabs.findIndex((t) => t.id === id);
    const next = tabs.filter((t) => t.id !== id);
    setTabs(next);
    setResultsMap((m) => { const c = { ...m }; delete c[id]; return c; });
    setBusyMap((m) => { const c = { ...m }; delete c[id]; return c; });
    if (id === activeId) setActiveId(next[Math.max(0, idx - 1)].id);
  };

  const fullUrl = useMemo(() => urlOf(form), [form]);
  const envs = useEnvs();

  const guard = useFlagGuard('HTTP', tabScope(active));
  // the assistant's marks belong to the tab they were made in
  useFlagTabs(
    'HTTP',
    tabs.map((t) => ({ scope: tabScope(t), title: tabLabel(t) })),
    tabScope(active),
    (scope) => {
      const t = tabs.find((x) => tabScope(x) === scope);
      if (t) setActiveId(t.id);
    },
  );
  const blocked = notReady(form);
  const send = async () => {
    if (blocked || busyMap[active.id]) return; // no-op while a send is in flight
    // fields the assistant asked the user to fill, still empty: say so once before sending
    if (!guard.allow()) return;
    const tid = active.id; // pin the originating tab — user may switch mid-flight
    const sentForm = form; // snapshot: history must record what was actually sent
    const sentEnv = envs.active; // extracted values go back to the environment that was used
    const aiTag = active.ai;
    setBusyMap((m) => ({ ...m, [tid]: true }));
    setTab('response');
    requestAnimationFrame(revealResponse);
    // registered before the variables are filled: Cancel also stops a slow recipe or token fetch
    const ctl = new AbortController();
    aborts.current[tid] = ctl;
    const cancelled = () => {
      delete aborts.current[tid];
      setResultsMap((m) => ({ ...m, [tid]: { ok: false, error: 'Cancelled: the response was not waited for.' } }));
      setBusyMap((m) => ({ ...m, [tid]: false }));
    };
    // fill {{variables}} first; a request that cannot be filled is not sent
    let out = sentForm;
    let secrets: string[] = [];
    const templates = templatesOf(sentForm);
    if (usesVars(Object.values(templates), sentForm.vars)) {
      try {
        const resolved = await resolve(templates, sentForm.vars, activeEnv(envs), ctl.signal);
        out = applyRendered(sentForm, resolved.rendered);
        secrets = resolved.secrets;
      } catch (e: any) {
        if (ctl.signal.aborted) return cancelled();
        delete aborts.current[tid];
        const error = `variables: ${e?.message ?? e}`;
        setResultsMap((m) => ({ ...m, [tid]: { ok: false, error } }));
        setBusyMap((m) => ({ ...m, [tid]: false }));
        // the assistant learns why nothing went out; the tab stays its own, so a later Send still reports
        if (aiTag) reportAiResult(aiTag, { sent: false, error: maskSecrets(error, aiSecrets({ env: activeEnv(envs), vars: sentForm.vars.vars, auth: sentForm.auth, filled: [] })) }, true);
        return;
      }
    }
    if (ctl.signal.aborted) return cancelled();
    const kindForServer = out.bodyKind === 'json' ? 'raw' : out.bodyKind;
    const headers = sentHeadersOf(out);
    let res: HttpResult;
    try {
      res = await fetch('/api/http/send', {
        method: 'POST',
        signal: ctl.signal,
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          url: urlOf(out),
          method: out.method,
          headers,
          bodyKind: kindForServer,
          body: out.body,
          form: out.form.filter((f) => f.key),
          files: out.files.filter((f) => f.field && f.name && !f.missing),
          timeoutMs: Number(out.timeoutMs) || 15000,
          followRedirects: out.followRedirects,
          insecure: out.insecure,
        }),
      }).then(async (r) => {
        // Conduit's own server answers JSON; anything else (a crash page, a proxy) is named, not parsed
        const raw = await r.text();
        try {
          return JSON.parse(raw) as HttpResult;
        } catch {
          const head = raw.trim().slice(0, 300);
          return {
            ok: false,
            error: `Conduit's server answered HTTP ${r.status}${r.statusText ? ` ${r.statusText}` : ''} with a body that is not JSON${head ? `:\n${head}` : ' (empty)'}`,
          };
        }
      });
    } catch (e) {
      res = { ok: false, error: String(e) };
    }
    if (ctl.signal.aborted) return cancelled();
    delete aborts.current[tid];
    res.secrets = secrets;
    setResultsMap((m) => ({ ...m, [tid]: res }));
    bases.current[tid] = JSON.stringify(sentForm); // sent, so kept in History: nothing to lose
    // every secret the request carried or could echo: the environment's and the request's secret
    // variables, the filled values and the Auth box's credentials
    const hidden = aiSecrets({ env: activeEnv(envs), vars: sentForm.vars.vars, auth: sentForm.auth, filled: secrets });
    // the extract rules run before the assistant is told the result: once it reads the result,
    // the values are in the environment (it once read the result while they were still being saved)
    let extracted: Extracted | undefined;
    if (res.ok && sentForm.vars.extract.some((x) => x.name.trim() && x.path.trim())) {
      // only a successful answer is read: an error body must not overwrite a good value
      if ((res.status ?? 0) < 200 || (res.status ?? 0) >= 300) {
        extracted = { error: `Nothing extracted: the response was HTTP ${res.status}` };
        flash(extracted.error);
      } else
        try {
          extracted = await extractInto(sentForm.vars.extract, { body: res.bodyText ?? '', headers: res.headers ?? {}, jsonBody: true }, sentEnv);
          if (extracted.names.length) flash(`Saved ${extracted.names.join(', ')} to environment "${extracted.env}"`);
        } catch (e: any) {
          extracted = { error: maskSecrets(String(e?.message ?? e), hidden) };
          flash(extracted.error);
        }
    }
    if (aiTag) {
      // what the assistant reads: every secret masked, credential headers and fields blanked
      const body = aiBody(res.bodyText ?? '', hidden);
      reportAiResult(aiTag, {
        sent: true,
        ok: res.ok,
        status: res.status,
        statusText: res.statusText,
        headers: aiHeaders(res.headers, hidden),
        body: res.binary ? `(binary, ${res.size ?? 0} bytes)` : body.text,
        bodyCut: body.cut || !!res.truncated,
        durationMs: res.durationMs,
        ...(res.finalUrl ? { finalUrl: maskUrl(maskSecrets(res.finalUrl, hidden)), redirects: res.redirects?.length } : {}),
        error: res.ok ? undefined : maskSecrets(res.error ?? '', hidden),
        ...(extracted ? { extracted } : {}),
      });
      // the assistant reads the first send only: the tab is the user's from here
      setTabs((ts) => ts.map((t) => (t.id === tid ? { ...t, ai: undefined } : t)));
    }
    // a server may echo what it was sent (httpbin's /get echoes the Authorization header): the
    // kept snapshot never carries a secret value nor the Auth box's credentials
    const text = maskSecrets(res.ok ? (res.bodyText ?? '') : (res.error ?? ''), hidden);
    // a failure keeps why it failed and its record, so a restored entry reads as it did
    // the record without its bodies: the response's is the snapshot's text, the request's the form's
    const keptLog = res.log
      ? (() => {
          const l = shareableLog(res.log, hidden);
          return { ...l, request: { ...l.request, body: null }, response: l.response ? { ...l.response, body: null } : null };
        })()
      : undefined;
    const failure = res.ok
      ? {
          statusText: res.statusText,
          headers: res.headers
            ? Object.fromEntries(Object.entries(res.headers).map(([k, v]) => [k, isSensitiveHeader(k) ? MASK : maskSecrets(v, hidden)]))
            : undefined,
          size: res.size,
          sizeKnown: res.sizeKnown,
          cut: res.truncated,
          binary: res.binary,
          contentType: res.contentType,
          decoded: res.decoded,
          decodeError: res.decodeError,
          bodyError: res.bodyError,
          log: keptLog,
        }
      : {
          detail: res.detail ? (maskDeep(res.detail, hidden) as AttemptError) : undefined,
          log: keptLog,
        };
    setHist((h) => {
      const next: HttpHist[] = [
        {
          at: new Date().toISOString(),
          // strip credentials and secret values — history is an implicit record of every
          // request; saved requests keep them, opt-in. {{templates}} are kept as written.
          form: historyForm(sentForm),
          ok: res.ok && (res.status ?? 0) < 400,
          status: res.status,
          durationMs: res.durationMs,
          snapshot: { text: text.slice(0, SNAP_MAX), truncated: text.length > SNAP_MAX, ...failure },
        },
        ...h,
      ];
      const kept = fitHistory(next.slice(0, HISTORY_MAX));
      localStorage.setItem(LS_HISTORY, JSON.stringify(kept));
      return kept;
    });
    setBusyMap((m) => ({ ...m, [tid]: false }));
  };

  const persistSaved = (next: { name: string; form: HttpForm }[]) => {
    setSaved(next);
    // file content is never kept: a few uploads would outgrow what Conduit's store takes
    localStorage.setItem(LS_SAVED, JSON.stringify(next.map((x) => ({ ...x, form: { ...x.form, files: withoutFileContent(x.form.files) } }))));
  };
  const [flashMsg, flash, flashBad] = useFlash();
  // a name the user was told already exists, in the tab they were told in; saving it again there
  // replaces that request
  const [replacing, setReplacing] = useState<{ tab: number; name: string } | null>(null);

  /**
   * A cURL command is multi-line and long, so it is pasted into a field rather
   * than a single-line dialog, and the outcome is reported in the same place
   * every other outcome in this panel is.
   */
  const [curlOpen, setCurlOpen] = useState(false);
  // the whole body is selected, so the next change replaces all of it (see `bodyCut`)
  const wholeSelected = useRef(false);
  const [curlText, setCurlText] = useState('');
  // why the pasted text could not be read: said in the box, in red, until the text changes
  const [curlError, setCurlError] = useState('');

  const importCurl = () => {
    const text = curlText.trim();
    if (!text) return setCurlError('Paste a cURL command first.');
    const parsed = parseCurl(text);
    if (!parsed) return setCurlError('No cURL command found in that text: it should start with curl.');
    if ('error' in parsed) return setCurlError(parsed.error);
    setCurlError('');
    // the request is replaced whole; this tab's Variables stay
    setForm((f) => hydrate({ ...fromCurl(parsed), vars: f.vars, timeoutMs: parsed.timeoutMs ?? f.timeoutMs }));
    setCurlText('');
    setCurlOpen(false);
    flash(parsed.notes.length ? `Request filled from cURL. Not carried over: ${parsed.notes.join('; ')}` : 'Request filled from cURL');
  };
  /** `form` as a cURL command. Masked: plain variables filled in, secret ones and credentials
   *  masked. With secrets: every variable resolved (computed ones run), exactly as Send would. */
  const curlOf = async (reveal = false): Promise<string> => {
    let f: HttpForm;
    if (reveal) {
      const templates = templatesOf(form);
      // computed values run as on Send (a recipe, a token fetch): within the request's timeout,
      // so a copy never hangs on one that does not answer
      const signal = AbortSignal.timeout(Number(form.timeoutMs) || 15000);
      f = usesVars(Object.values(templates), form.vars)
        ? applyRendered(form, (await resolve(templates, form.vars, activeEnv(envs), signal)).rendered)
        : form;
    } else {
      const env = activeEnv(envs);
      const rendered = Object.fromEntries(Object.entries(templatesOf(form)).map(([k, v]) => [k, previewVars(v, env, form.vars)]));
      f = applyRendered(form, rendered);
    }
    return curlText_(f, reveal);
  };
  const curlText_ = (form: HttpForm, reveal: boolean) => {
    const val = (k: string, v: string) => (reveal ? v : maskHeaderValue(k, v));
    const fullUrl = urlOf(form);
    const url = reveal ? fullUrl : maskUrl(fullUrl);
    // HEAD is `-I`: `-X HEAD` makes curl wait for a body that never comes
    // -L and -k: the same redirect and certificate choices Conduit sends with
    const opts = `${form.followRedirects ? ' -L' : ''}${form.insecure ? ' -k' : ''}`;
    const lines = [`curl${opts} ${form.method === 'HEAD' ? '-I' : `-X ${form.method}`} ${shellQuote(url)}`];
    // a header with no value is not sent (`Content-Type:` keeps the panel's own out): curl drops
    // one written `Name:` the same way
    for (const [k, v] of Object.entries(sentHeadersOf(form))) lines.push(`  -H ${shellQuote(v ? `${k}: ${val(k, v)}` : `${k}:`)}`);
    if (sendsBody(form)) {
      const fields = form.form.filter((f) => f.key);
      if (form.bodyKind === 'form')
        fields.forEach((f) => lines.push(`  --data-urlencode ${shellQuote(`${f.key}=${val(f.key, f.value)}`)}`));
      else if (form.bodyKind === 'multipart') {
        // --form-string: a value starting with @ or < is text, not a file to upload
        fields.forEach((f) => lines.push(`  --form-string ${shellQuote(`${f.key}=${val(f.key, f.value)}`)}`));
        form.files
          .filter((f) => f.field && f.name)
          .forEach((f) => lines.push(`  -F ${shellQuote(`${f.field}=@${f.name}`)}`));
      } else if (form.body) lines.push(`  --data-raw ${shellQuote(reveal ? form.body : maskJsonBody(form.body))}`);
    }
    return lines.join(' \\\n');
  };

  /**
   * Put a saved or past request in place: in this tab when it holds nothing of its own, else in a
   * new tab, so neither unsent changes nor the assistant's prepared request (whose answer it
   * waits for) are lost. `savedName`: the saved request it is, which that tab then saves over;
   * anything else leaves the tab linked to none. The tab it went to.
   */
  const openForm = (f: HttpForm, savedName = ''): number => {
    let id = active.id;
    if (active.ai || isDirty(active)) {
      id = nextId();
      setTabs((ts) => [...ts, { id, form: f }]);
      setActiveId(id);
      flash(active.ai ? "Opened in a new tab: this one holds the assistant's request" : 'Opened in a new tab: this one has unsent changes');
    } else setTabs((ts) => ts.map((t) => (t.id === id ? { id, form: f } : t)));
    bases.current[id] = JSON.stringify(f);
    linkSaved(id, savedName, f);
    return id;
  };

  const restore = (h: HttpHist) => {
    const id = openForm(hydrate(h.form));
    if (h.snapshot) {
      const text = h.snapshot.text + (h.snapshot.truncated ? '\n… (truncated in history)' : '');
      // no status means no answer came back: the snapshot is the error, not a body
      const snap = h.snapshot;
      // the record's bodies were left out when kept: put back from the snapshot and the form
      const log = snap.log
        ? {
            ...snap.log,
            request: { ...snap.log.request, body: keptRequestBody(h.form) },
            response: snap.log.response ? { ...snap.log.response, body: h.status == null ? null : snap.text } : null,
          }
        : undefined;
      const r: HttpResult =
        h.status == null
          ? { ok: false, error: text, durationMs: h.durationMs, detail: snap.detail, log }
          : {
              ok: true,
              status: h.status,
              statusText: snap.statusText,
              headers: snap.headers,
              bodyText: snap.binary ? '' : text,
              binary: snap.binary,
              contentType: snap.contentType,
              durationMs: h.durationMs,
              size: snap.size,
              sizeKnown: snap.sizeKnown,
              truncated: snap.cut || snap.truncated,
              decoded: snap.decoded,
              decodeError: snap.decodeError,
              bodyError: snap.bodyError,
              log,
            };
      setResultsMap((m) => ({ ...m, [id]: r }));
    }
    setTab('response');
  };

  const parsedResp = useMemo(
    () => (result?.ok ? tryParse(result.bodyText) : undefined),
    [result?.ok, result?.bodyText],
  );

  /* A response that is not JSON offers only the raw view. `respView` is sticky
     across responses, so it can name a view the current response does not have;
     the effective view is what both the tab strip and the body render from, so
     the highlighted tab always matches what is on screen. */
  const { views: respViews, view: respViewEff } = bodyViews(parsedResp !== undefined, respView);

  const loadExample = (ex: typeof EXAMPLES.http) => {
    const blank = !form.url.trim();
    const next = hydrate({ method: ex.method, url: ex.url, query: ex.query });
    if (blank) {
      setForm(next);
      bases.current[active.id] = JSON.stringify(next);
      linkSaved(active.id, '');
    } else {
      const id = nextId();
      bases.current[id] = JSON.stringify(next);
      setTabs((ts) => [...ts, { id, form: next }]);
      setActiveId(id);
    }
    setTab('response');
  };
  useExample<typeof EXAMPLES.http>('http', loadExample);

  // a request the AI assistant prepared: always a new tab, marked, for the user to check and send
  useAiPrepare(
    'http',
    (
      tag,
      d: {
        method: string;
        url: string;
        headers: Record<string, string>;
        body: string;
        query?: KV[] | null;
        bodyType?: 'json' | 'text' | 'form' | 'none' | null;
        form?: KV[] | null;
        timeoutMs?: number | null;
        vars?: PreparedVars | null;
      },
    ) => {
    const body = d.body ?? '';
    let json = false;
    try {
      JSON.parse(body);
      json = !!body.trim();
    } catch {
      /* sent as text */
    }
    const kinds: Record<string, BodyKind> = { json: 'json', text: 'raw', form: 'form', none: 'none' };
    const prepared = preparedVars(d.vars, envs);
    const next = hydrate({
      method: d.method || 'GET',
      url: d.url ?? '',
      query: (d.query ?? []).map((q) => ({ key: q.key, value: q.value })),
      headers: Object.entries(d.headers ?? {})
        .map(([k, v]) => `${k}: ${v}`)
        .join('\n'),
      bodyKind: d.bodyType ? kinds[d.bodyType] : body.trim() ? (json ? 'json' : 'raw') : 'none',
      body,
      form: (d.form ?? []).map((f) => ({ key: f.key, value: f.value })),
      ...(d.timeoutMs ? { timeoutMs: String(d.timeoutMs) } : {}),
      vars: prepared.vars,
    });
    // Conduit's own note for a secret left empty, unless the assistant named that field itself
    const named = new Set((tag.needs ?? []).map((n) => n.field.trim().toLowerCase()));
    tag = { ...tag, needs: [...(tag.needs ?? []), ...prepared.needs.filter((n) => !named.has(n.field.trim().toLowerCase()))] };
    // ids come from a counter, not from the last render: two prepares in one moment get two tabs
    const id = nextId();
    setTabs((ts) => [...ts, { id, form: next, ai: tag }]);
    setActiveId(id);
    setTab('response');
    if (tag.needs?.length) addFlags('HTTP', tag.needs, tag.id);
    },
  );

  // the secret variables a prepared request would send, named on its banner
  const aiSent = active.ai ? secretRefs(JSON.stringify({ ...form, vars: undefined }), activeEnv(envs), form.vars.vars, form.vars.computed) : [];

  const activeQuery = form.query.filter((q) => q.key).length;
  // History as listed: every entry, or those whose method, URL or status hold the filter text
  const shownHist = useMemo(() => {
    const q = histFilter.trim().toLowerCase();
    const all = hist.map((h, i) => ({ h, i }));
    return q ? all.filter(({ h }) => `${h.form.method} ${urlOf(hydrate(h.form))} ${h.status ?? 'err'}`.toLowerCase().includes(q)) : all;
  }, [hist, histFilter]);
  const bodyAllowed = form.method !== 'GET' && form.method !== 'HEAD';

  return (
    <div className="grpc-wrap">
      <ReqTabs
        tabs={tabs}
        activeId={activeId}
        ariaLabel="Request tabs"
        label={tabLabel}
        title={(t) => t.form.url || 'New request'}
        state={(t) => (busyMap[t.id] ? 'busy' : undefined)}
        onSelect={setActiveId}
        onClose={closeTab}
        onAdd={addTab}
        addTitle="New tab with the same connection"
        unsent={isDirty}
      />

      <div className="layout">
        <div className="left" data-ai-scope={tabScope(active)}>
          <PanelHead
            title="HTTP"
            tagline="Send a request, then read the response on the right. Every send is kept in History."
            actions={
              <>
                <button
                  className={`btn-ghost btn-sm ${curlOpen ? 'btn-on' : ''}`}
                  title="Fill this request from a pasted cURL command"
                  onClick={() => setCurlOpen((o) => !o)}
                >
                  Import cURL
                </button>
                <CopyButton
                  text={() => curlOf()}
                  label="Copy as cURL"
                  disabled={!form.url.trim()}
                  title={
                    form.url.trim()
                      ? 'Copy this request as a cURL command: variables filled in, with secret ones, credential headers, query values and passwords masked'
                      : 'Enter a URL first'
                  }
                />
                <CopyButton
                  text={() =>
                    curlOf(true).catch((e) => {
                      flash(`Not copied: variables: ${e?.message ?? e}`, true);
                      throw e;
                    })
                  }
                  label="Copy with secrets"
                  disabled={!form.url.trim()}
                  title={
                    form.url.trim()
                      ? 'Copy this request as a cURL command exactly as Send would send it: every variable filled in (computed ones run, as on Send), credentials included'
                      : 'Enter a URL first'
                  }
                />
              </>
            }
          />

          {active.ai && (
            <AiNote tag={active.ai}>
              Check it, then Send; the assistant reads the response.
              {aiSent.length > 0 && (
                <>
                  {' '}
                  It sends your secret {aiSent.length === 1 ? 'variable' : 'variables'} {aiSent.join(', ')} to{' '}
                  {form.url || 'the URL above'}: check the host first.
                </>
              )}
            </AiNote>
          )}
          <div className="saved-bar">
            <select
              value={pickedSaved}
              aria-label="Saved requests"
              onChange={(e) => {
                setReplacing(null);
                const s = saved.find((x) => x.name === e.target.value);
                if (s) openForm(hydrate(s.form), s.name);
                else linkSaved(active.id, '');
              }}
            >
              <option value="">{saved.length ? 'Open a saved request…' : 'No saved requests yet'}</option>
              {saved.map((s) => (
                <option key={s.name} value={s.name}>
                  {s.name}
                </option>
              ))}
            </select>
            <SaveAs
              key={`save-${active.id}-${pickedSaved}`}
              suggested={pickedSaved}
              canSave={() =>
                !form.url.trim()
                  ? 'Enter a URL first'
                  : form.bodyCut && sendsBody(form) && (form.bodyKind === 'json' || form.bodyKind === 'raw')
                    ? 'Only part of this body was kept: put the whole body back before saving it'
                    : null
              }
              onSave={(name) => {
                // the request this tab opened is saved over without asking; another one's name asks once more
                const confirmed = replacing?.tab === active.id && replacing.name === name;
                const there = saved.find((x) => x.name === name);
                if (there && !confirmed) {
                  if (name !== pickedSaved) {
                    setReplacing({ tab: active.id, name });
                    return { keepOpen: `"${name}" already exists. Press Save again to replace it.` };
                  }
                  if (JSON.stringify(hydrate(there.form)) !== linkedAs.current[active.id]) {
                    setReplacing({ tab: active.id, name });
                    return { keepOpen: `"${name}" was saved from another tab since this one opened it. Press Save again to replace it.` };
                  }
                }
                setReplacing(null);
                // a saved request never inherits a cut: a body left over from another kind is not
                // sent, so it is dropped rather than kept cut
                const keep = form.bodyCut ? { ...form, body: '', bodyCut: undefined } : form;
                persistSaved([...saved.filter((s) => s.name !== name), { name, form: keep }]);
                linkSaved(active.id, name, keep);
                bases.current[active.id] = JSON.stringify(form);
                return form.files.length ? `Saved "${name}"; its files are not kept, so pick them again when you open it` : `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            {pickedSaved && (
              <SaveAs
                key={`rename-${active.id}-${pickedSaved}`}
                label="Rename"
                placeholder="New name"
                suggested={pickedSaved}
                onSave={(name) => {
                  if (name === pickedSaved) return;
                  if (saved.some((x) => x.name === name)) return { keepOpen: `"${name}" already exists: choose another name.` };
                  persistSaved(saved.map((x) => (x.name === pickedSaved ? { ...x, name } : x)));
                  // every tab that opened it follows the new name
                  setSavedOf((m) => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, v === pickedSaved ? name : v])));
                  return `Renamed "${pickedSaved}" to "${name}"`;
                }}
                onMessage={flash}
              />
            )}
            <ConfirmButton
              action="delete"
              title="Delete the selected saved request"
              disabled={!pickedSaved}
              onConfirm={() => {
                persistSaved(saved.filter((s) => s.name !== pickedSaved));
                flash(`Deleted "${pickedSaved}"`);
                setSavedOf((m) => Object.fromEntries(Object.entries(m).filter(([, v]) => v !== pickedSaved)));
              }}
            >
              Delete
            </ConfirmButton>
          </div>
          {flashMsg && (
            <div className={`toast ${flashBad ? 'toast-bad' : ''}`} role={flashBad ? 'alert' : 'status'}>
              {flashMsg}
            </div>
          )}

          {curlOpen && (
            <div className="refl-box">
              <textarea
                rows={4}
                spellCheck={false}
                aria-label="cURL command"
                autoFocus
                placeholder="curl 'https://api.example.com/v1/things' -H 'authorization: Bearer …'"
                value={curlText}
                aria-invalid={!!curlError}
                onChange={(e) => {
                  setCurlText(e.target.value);
                  setCurlError('');
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) importCurl();
                }}
              />
              {curlError && (
                <div className="error mt-2" role="alert">
                  {curlError}
                </div>
              )}
              <div className="inline mt-2">
                <button className="btn-primary" onClick={importCurl}>
                  Fill from cURL
                </button>
                <button
                  className="btn-ghost"
                  onClick={() => {
                    setCurlOpen(false);
                    setCurlText('');
                    setCurlError('');
                  }}
                >
                  Cancel
                </button>
                <span className="hint m-0">Paste the whole command. <kbd>{SEND_KEY}</kbd> fills.</span>
              </div>
            </div>
          )}

          <Section title="Request">
            <div className="row row-tight">
              {/* a combo box: the usual methods to pick, any other (PURGE, PROPFIND, QUERY) typed */}
              <input
                className="w-sm mono"
                aria-label="Method"
                list="http-methods"
                value={form.method}
                spellCheck={false}
                autoCapitalize="characters"
                aria-invalid={!METHOD_RE.test(form.method)}
                title="Pick a method, or type another (PURGE, PROPFIND, QUERY…)"
                onChange={(e) => set('method', e.target.value.toUpperCase().trim())}
              />
              <datalist id="http-methods">
                {METHODS.map((m) => (
                  <option key={m} value={m} />
                ))}
              </datalist>
              <LongField
                url
                className="grow"
                value={form.url}
                spellCheck={false}
                aria-label="URL"
                placeholder="https://httpbin.org/get"
                onChange={(v) => set('url', v)}
                onEnter={() => send()}
              />
            </div>
            {active.placeholder && form.url.startsWith(active.placeholder) && (
              <div className="hint text-warn break" role="status">
                <code>{active.placeholder}</code> is where the webhook call arrived (Conduit's receiver): change it to the service this
                request should go to.
              </div>
            )}
            {schemeMissing(form.url) ? (
              <div className="hint text-bad inline">
                <span>Start the URL with http:// or https://.</span>
                {(['http://', 'https://'] as const).map((p) => (
                  <button key={p} type="button" className="btn-secondary btn-sm" onClick={() => set('url', p + form.url.trim().replace(/^\/+/, ''))}>
                    Use {p}
                  </button>
                ))}
              </div>
            ) : activeQuery > 0 || fullUrl.includes('{{') ? (
              <div className="hint break">Sends to {previewVars(fullUrl, activeEnv(envs), form.vars)}</div>
            ) : (
              <div className="hint">
                Press <kbd>Enter</kbd> to send. Use <code>{'{{name}}'}</code> for values from Variables below.
              </div>
            )}
            <div className="inline mt-2">
              <label className="check" title="Follow 3xx redirects to where they lead (up to 10); off, the redirect itself is the response">
                <input type="checkbox" checked={form.followRedirects} onChange={(e) => set('followRedirects', e.target.checked)} />
                Follow redirects
              </label>
              <label
                className="check"
                title="For a test server with a self-signed certificate: the connection is still encrypted, but the server's certificate is not checked"
              >
                <input type="checkbox" checked={form.insecure} onChange={(e) => set('insecure', e.target.checked)} />
                Skip certificate check
              </label>
            </div>
          </Section>

          <Section
            title={
              <>
                Query params {activeQuery > 0 && <span className="count">({activeQuery})</span>}
              </>
            }
            hint={<>Appended to the URL as <code>?key=value</code>, encoded for you.</>}
          >
            <KvTable rows={form.query} onChange={(r) => set('query', r)} ph={['key', 'value']} />
          </Section>

          <RequestVarsBox
            panel="HTTP"
            key={active.id}
            value={form.vars}
            onChange={(v) => set('vars', v)}
            texts={Object.values(templatesOf(form))}
            onMessage={flash}
          />

          <AuthBox
            value={form.auth}
            onChange={(a) => set('auth', a)}
            note={
              hasAuth(form.auth) && !saved.some((x) => x.name === pickedSaved)
                ? 'Auth is not kept in the draft after a reload; save the request to keep it.'
                : undefined
            }
          />

          <Section
            title="Body"
            hint={
              !bodyAllowed && form.bodyKind !== 'none' ? (
                `${form.method} requests are sent without a body.`
              ) : (form.bodyKind === 'json' || form.bodyKind === 'raw') && !Object.keys(headersOf(form)).some((k) => k.toLowerCase() === 'content-type') ? (
                <>
                  Sent as <code>{form.bodyKind === 'json' ? 'application/json' : 'text/plain'}</code> unless Headers name a{' '}
                  <code>Content-Type</code>; a <code>Content-Type:</code> line with no value sends none.
                </>
              ) : undefined
            }
          >
            <div className="seg" role="group" aria-label="Body type">
              {(
                [
                  ['none', 'None'],
                  ['json', 'JSON'],
                  ['raw', 'Text'],
                  ['form', 'Form'],
                  ['multipart', 'Multipart'],
                ] as const
              ).map(([k, label]) => (
                <button
                  type="button"
                  key={k}
                  className={form.bodyKind === k ? 'on' : ''}
                  aria-pressed={form.bodyKind === k}
                  title={k === 'form' ? 'application/x-www-form-urlencoded' : k === 'multipart' ? 'multipart/form-data, with file upload' : undefined}
                  onClick={() => set('bodyKind', k)}
                >
                  {label}
                </button>
              ))}
            </div>

            {(form.bodyKind === 'json' || form.bodyKind === 'raw') && (
              <textarea
                className="mt-2"
                rows={9}
                value={form.body}
                spellCheck={false}
                aria-label="Body"
                placeholder={form.bodyKind === 'json' ? '{"name": "value"}' : 'Raw body text'}
                aria-invalid={!!form.bodyCut}
                // a cut body stays cut through edits inside it: only one put back whole (pasted or
                // typed over all of it, or cleared) can be sent, never the cut part with a change
                onSelect={(e) => {
                  const el = e.currentTarget;
                  wholeSelected.current = el.value.length > 0 && el.selectionStart === 0 && el.selectionEnd === el.value.length;
                }}
                onChange={(e) => {
                  const whole = wholeSelected.current || e.target.value === '';
                  wholeSelected.current = false;
                  const body = e.target.value;
                  setForm((f) => ({ ...f, body, bodyCut: whole ? undefined : f.bodyCut }));
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) send();
                }}
              />
            )}
            {!!form.bodyCut && (form.bodyKind === 'json' || form.bodyKind === 'raw') && (
              <div className="hint text-bad inline" role="status">
                <span>
                  Only the first {chars(form.body.length)} of this body ({form.bodyCut.toLocaleString('en-US')} in all) were kept, so it
                  is not sent as it is. Select all and paste the whole body, or clear it to write a new one.
                </span>
                <button type="button" className="btn-secondary btn-sm" onClick={() => setForm((f) => ({ ...f, body: '', bodyCut: undefined }))}>
                  Clear body
                </button>
              </div>
            )}
            {(form.bodyKind === 'form' || form.bodyKind === 'multipart') && (
              <div className="mt-2">
                <KvTable rows={form.form} onChange={(r) => set('form', r)} ph={['field', 'value']} />
              </div>
            )}
            {form.bodyKind === 'multipart' && (
              <>
                <div className="inline mt-2">
                  {/* the browser's own picker reads "Choose Files" unstyled: this button opens it */}
                  <button type="button" className="btn-secondary btn-sm" aria-controls="http-files" onClick={() => fileRef.current?.click()}>
                    Choose files…
                  </button>
                  <span className="hint m-0">{form.files.length ? `${form.files.length} file${form.files.length === 1 ? '' : 's'}, up to 25 MB each` : 'No files yet: up to 25 MB each'}</span>
                </div>
                <input
                  id="http-files"
                  ref={fileRef}
                  hidden
                  aria-label="Files"
                  type="file"
                  multiple
                  onChange={async (e) => {
                    const picked = Array.from(e.target.files ?? []);
                    const items: FileItem[] = [];
                    for (const f of picked) {
                      if (f.size > 25 * 1024 * 1024) {
                        flash(`"${f.name}" is ${(f.size / 1048576).toFixed(1)}MB, over the 25MB limit`);
                        continue;
                      }
                      const bytes = new Uint8Array(await f.arrayBuffer());
                      let bin = '';
                      for (let i = 0; i < bytes.length; i += 0x8000)
                        bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
                      items.push({ field: 'file', name: f.name, contentB64: btoa(bin) });
                    }
                    // a file picked again fills the row that waited for it, keeping its field
                    const next = [...form.files];
                    for (const it of items) {
                      const i = next.findIndex((x) => x.missing && x.name === it.name);
                      if (i >= 0) next[i] = { ...it, field: next[i].field };
                      else next.push(it);
                    }
                    set('files', next);
                    e.target.value = '';
                  }}
                />
                {form.files.map((f, i) => (
                  <div key={i} className="row mt-2">
                    <input
                      className="w-md"
                      placeholder="field"
                      aria-label="Form field for this file"
                      value={f.field}
                      onChange={(e) => {
                        const next = [...form.files];
                        next[i] = { ...f, field: e.target.value };
                        set('files', next);
                      }}
                    />
                    <span className={`grow break ${f.missing ? 'text-bad' : 'faint'}`}>
                      {f.name}
                      {f.missing && ' — pick it again: file content is not kept'}
                    </span>
                    <button
                      className="btn-ghost btn-icon btn-danger"
                      title={`Remove ${f.name}`}
                      aria-label={`Remove ${f.name}`}
                      onClick={() => set('files', form.files.filter((_, j) => j !== i))}
                    >
                      ✕
                    </button>
                  </div>
                ))}
              </>
            )}
          </Section>

          <Section title="Headers" hint={<>One per line, as <code>name: value</code>. Names match without case; the Auth box's Authorization replaces one here.</>}>
            <textarea
              rows={3}
              value={form.headers}
              spellCheck={false}
              aria-label="Headers"
              placeholder="accept: application/json"
              onChange={(e) => set('headers', e.target.value)}
            />
          </Section>

          <div className="action-bar">
            {busy ? (
              <button className="btn-secondary" title="Stop waiting for this response" onClick={() => aborts.current[active.id]?.abort()}>
                Cancel
              </button>
            ) : (
              <button className="btn-primary" disabled={!!blocked} title={blocked ?? undefined} onClick={send}>
                Send
              </button>
            )}
            {/* the fields to fill are listed once, at the top; here only once Send has been pressed */}
            {guard.armed && guard.pending.length ? (
              <span className="hint text-bad" role="status">
                Still to fill: {guard.pending.map((f) => f.field).join(', ')}. Press Send again to send it anyway.
              </span>
            ) : blocked ? (
              <span className={`hint ${form.url.trim() ? 'text-bad' : ''}`}>{blocked}</span>
            ) : (
              <span className="hint">
                <kbd>Enter</kbd> in the URL or <kbd>{SEND_KEY}</kbd> in the body also sends
              </span>
            )}
            <span className="spacer" />
            <label className="check" title="Request timeout in milliseconds">
              Timeout
              <input
                id="http-timeout"
                className="w-xs"
                value={form.timeoutMs}
                inputMode="numeric"
                aria-invalid={!timeoutOk(form.timeoutMs)}
                onChange={(e) => set('timeoutMs', e.target.value)}
              />
              <span className="faint">ms</span>
            </label>
          </div>
        </div>

        <div className="right" ref={rightRef}>
          <div className="tabs" role="tablist" aria-label="Result view">
            <button
              type="button"
              className={tab === 'response' ? 'tab active' : 'tab'}
              role="tab"
              aria-selected={tab === 'response'}
              onClick={() => setTab('response')}
            >
              Response
            </button>
            <button
              type="button"
              className={tab === 'history' ? 'tab active' : 'tab'}
              role="tab"
              aria-selected={tab === 'history'}
              onClick={() => setTab('history')}
            >
              History <span className="count">{hist.length}</span>
            </button>
          </div>

          {tab === 'response' && (
            <>
              {busy && <OutcomeView o={{ ok: false, busy: true, text: `Sending ${form.method} ${form.url}…` }} secrets={[]} />}
              <div className={busy && result ? 'stale' : undefined}>
              {result && !result.ok && (
                <OutcomeView
                  o={{ ok: false, text: result.error, ms: result.durationMs, detail: result.detail, log: result.log }}
                  secrets={result.secrets ?? []}
                />
              )}
              {result?.ok && (
                <div className={`status ${(result.status ?? 0) < 400 ? 'ok' : 'bad'}`} role="status">
                  <span>
                    {result.status} {result.statusText}
                  </span>
                  {result.durationMs != null && (
                    <>
                      <span className="sep">·</span>
                      <span>{result.durationMs} ms</span>
                    </>
                  )}
                  {result.size != null && (
                    <>
                      <span className="sep">·</span>
                      <span>{sizeText(result)}</span>
                    </>
                  )}
                  {result.truncated && (
                    <>
                      <span className="sep">·</span>
                      <span title="Only the first 2 MB of the body are read and shown">
                        {result.shownBytes != null ? `first ${fmtBytes(result.shownBytes)} shown` : 'cut'}
                      </span>
                    </>
                  )}
                </div>
              )}
              {result?.ok && result.decodeError && <div className="hint text-warn break mb-2">{result.decodeError}</div>}
              {result?.ok && result.bodyError && <div className="hint text-warn break mb-2">{result.bodyError}</div>}
              {result?.ok && result.finalUrl && (
                <div className="hint break mb-2" title={result.redirects?.map((r) => `${r.status} → ${r.url}`).join('\n')}>
                  Redirected {result.redirects?.length === 1 ? 'once' : `${result.redirects?.length} times`} (
                  {result.redirects?.map((r) => r.status).join(' → ')}): the response is from <code>{result.finalUrl}</code>
                </div>
              )}
              {result?.ok && (
                <div className="result-bar">
                  <BodyViewSeg
                    views={respViews}
                    view={respViewEff}
                    inactive={logOpen}
                    onChange={(v) => {
                      setRespView(v);
                      setLogOpen(false);
                    }}
                  />
                  {(result.headers || result.log?.request?.headers) && (
                    <button
                      type="button"
                      className={`btn-ghost btn-sm ${showHeaders ? 'btn-on' : ''}`}
                      aria-pressed={showHeaders}
                      title="The headers sent and received"
                      onClick={() => setShowHeaders((s) => !s)}
                    >
                      Headers <span className="count">{Object.keys(result.log?.request?.headers ?? {}).length} out · {Object.keys(result.headers ?? {}).length} in</span>
                    </button>
                  )}
                  <AttemptLogBar log={result.log} secrets={result.secrets ?? []} open={logOpen} onOpenChange={setLogOpen} />
                  <span className="spacer" />
                  {!result.binary && <CopyButton text={result.bodyText ?? ''} label="Copy body" title="Copy the response body" disabled={!result.bodyText} />}
                </div>
              )}
              {result?.ok && showHeaders && (result.headers || result.log?.request?.headers) && (
                <div className="mb-3">
                  <HeaderTable
                    title="Request headers (sent)"
                    rows={result.log?.request?.headers}
                    mask={result.secrets ?? []}
                    blankCredentials
                  />
                  <HeaderTable title="Response headers" rows={result.headers} />
                </div>
              )}
              {/* the record is a view of its own: it replaces the body, as Tree, Pretty and Raw do */}
              {result ? (
                result.ok &&
                !(logOpen && result.log) && <ResponseBody result={result} parsed={parsedResp} view={respViewEff} />
              ) : (
                !busy && (
                  <Empty
                    icon="↗"
                    title="No response yet"
                    hint={
                      <>
                        Enter a URL on the left and press <kbd>Send</kbd>. For a first try, use{' '}
                        <code>GET https://httpbin.org/get</code>, which echoes your request back as JSON.
                      </>
                    }
                  >
                    <button className="btn-secondary btn-sm" onClick={() => loadExample(EXAMPLES.http)}>
                      Fill in this example
                    </button>
                  </Empty>
                )
              )}
              </div>
            </>
          )}

          {tab === 'history' && hist.length === 0 && (
            <Empty
              icon="↺"
              title="No requests yet"
              hint={
                <>
                  Every request you <kbd>Send</kbd> lands here with its response. Click an entry to bring it back.
                </>
              }
            />
          )}

          {tab === 'history' && hist.length > 0 && (
            <div className="history">
              <input
                className="mb-2"
                type="search"
                aria-label="Filter history"
                placeholder="Filter by method, URL or status"
                value={histFilter}
                spellCheck={false}
                onChange={(e) => setHistFilter(e.target.value)}
              />
              {shownHist.length === 0 && <div className="hint">No entry matches "{histFilter}".</div>}
              {shownHist.map(({ h, i }, n) => (
                <div
                  key={`${h.at}-${i}`}
                  className={`hist-item ${h.ok ? 'hist-ok' : 'hist-bad'}`}
                  role="button"
                  tabIndex={rowTabIndex(n)}
                  onClick={() => restore(h)}
                  onKeyDown={rowKeyDown(() => restore(h))}
                  title="Restore this request and its response"
                >
                  <div className="hist-head">
                    <b className="break" title={`${h.form.method} ${urlOf(hydrate(h.form))}`}>
                      {h.form.method} {urlOf(hydrate(h.form)).replace(/^https?:\/\//, '').slice(0, 90)}
                    </b>
                    <span>
                      <span className={h.ok ? 'text-ok' : 'text-bad'}>{h.status ?? 'ERR'}</span>
                      {h.durationMs != null ? `· ${h.durationMs} ms` : ''} · {new Date(h.at).toLocaleTimeString()}
                      <button
                        type="button"
                        className="btn-ghost btn-icon btn-sm btn-danger"
                        aria-label="Delete this entry"
                        title="Delete this entry from History"
                        onClick={(e) => {
                          e.stopPropagation();
                          const next = hist.filter((_, j) => j !== i);
                          setHist(next);
                          localStorage.setItem(LS_HISTORY, JSON.stringify(next));
                        }}
                      >
                        ✕
                      </button>
                    </span>
                  </div>
                </div>
              ))}
              <div className="mt-2">
                <ConfirmButton
                  action="clear history"
                  className="btn-secondary btn-danger btn-sm"
                  title="Delete every entry in the request history"
                  onConfirm={() => {
                    setHist([]);
                    localStorage.removeItem(LS_HISTORY);
                  }}
                >
                  Clear history
                </ConfirmButton>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

/**
 * Headers as a table, secret values masked. `blankCredentials` also blanks credential headers
 * (Authorization, cookies, API keys), as the copied log does.
 */
function HeaderTable({
  title,
  rows,
  mask = [],
  blankCredentials = false,
}: {
  title: string;
  rows?: Record<string, string>;
  mask?: string[];
  blankCredentials?: boolean;
}) {
  const entries = Object.entries(rows ?? {});
  return (
    <>
      <div className="list-label mb-1">{title}</div>
      {entries.length ? (
        <table className="rtable kv-table mb-2">
          <tbody>
            {entries.map(([k, v]) => (
              <tr key={k}>
                <td>{k}</td>
                <td>{blankCredentials && isSensitiveHeader(k) ? MASK : maskSecrets(v, mask)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <div className="hint mb-2">none</div>
      )}
    </>
  );
}
