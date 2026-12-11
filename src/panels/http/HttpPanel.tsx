import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { SaveAs } from '../../components/SaveAs';
import AuthBox, { AUTH_DEFAULTS, authHeader, type AuthState } from '../../components/AuthBox';
import JsonTree from '../../components/JsonTree';
import { AttemptLogBar, CopyButton, OutcomeView, shareableLog } from '../../components/AttemptLog';
import type { AttemptError, AttemptLog } from '../../lib/types';
import { rowKeyDown, rowTabIndex } from '../../lib/rowNav';
import { RequestVarsBox } from '../../components/RequestVarsBox';
import { withoutSecretValues } from '../../components/VarList';
import { Empty, LongField, PanelHead, ReqTabs, Section, SEND_KEY, usePersist } from '../../components/ui';
import { EXAMPLES, useExample } from '../../lib/examples';
import { aiBody, aiHeaders, aiSecrets, preparedVars, reportAiResult, secretRefs, useAiHeld, useAiPrepare, type AiTag, type PreparedVars } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { addFlags, tabScope, useFlagGuard, useFlagTabs } from '../../ai/AiFlags';
import {
  activeEnv,
  extractInto,
  maskSecrets,
  NO_REQUEST_VARS,
  resolve,
  usesVars,
  useEnvs,
  type RequestVars,
} from '../../lib/vars';
import { appendQuery } from '../../lib/url';
import { parseCurl, splitUrl, type CurlRequest } from './curl';
import { fmtBytes, isSensitiveHeader, maskDeep, maskHeaderValue, maskUrl, shellQuote } from '../../lib/share';
import { OPEN_HTTP, OPEN_REQUEST, type OpenHttp } from '../../lib/nav';
import { formatJson, parseJson, stringifyJson } from '../../lib/json';

const LS_FORM = 'conduit.http.form.v2';
const LS_TABS = 'conduit.http.tabs.v1';
const LS_SAVED = 'conduit.http.saved.v1';
const LS_HISTORY = 'conduit.http.history.v1';
const HISTORY_MAX = 30;
const SNAP_MAX = 20_000;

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
  /** the body, or the error; a failure also keeps why and its record, masked */
  snapshot?: { text: string; truncated: boolean; detail?: AttemptError; log?: AttemptLog };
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

function tryParse(s: unknown): unknown | undefined {
  if (typeof s !== 'string') return undefined;
  const t = s.trim();
  if (!(t.startsWith('{') || t.startsWith('['))) return undefined;
  try {
    return parseJson(t);
  } catch {
    return undefined;
  }
}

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

/** `form` as kept without the user saving it: no auth, no secret variable values, no file content. */
function unsaved(form: HttpForm): HttpForm {
  return { ...form, auth: AUTH_DEFAULTS, files: withoutFileContent(form.files), vars: { ...form.vars, vars: withoutSecretValues(form.vars.vars) } };
}

/** Why `f` cannot be sent as it stands, or null. */
function notReady(f: HttpForm): string | null {
  const url = f.url.trim();
  if (!url) return 'Enter a URL first.';
  if (schemeMissing(url)) return 'Start the URL with http:// or https://.';
  if (!METHOD_RE.test(f.method)) return 'The method is one word of letters, such as GET or PURGE.';
  if (!timeoutOk(f.timeoutMs)) return 'Timeout is a whole number of milliseconds, 1 or more.';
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

/** The headers `f` sends: its own, plus a JSON content type for a JSON body that names none. */
function sentHeadersOf(f: HttpForm): Record<string, string> {
  const headers = headersOf(f);
  if (sendsBody(f) && f.bodyKind === 'json' && !Object.keys(headers).some((k) => k.toLowerCase() === 'content-type'))
    headers['content-type'] = 'application/json';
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

function maskedBody(body: string): string {
  const parsed = tryParse(body);
  if (parsed === undefined) return body;
  const masked = maskDeep(parsed, [], true);
  return stringifyJson(masked) === stringifyJson(parsed) ? body : stringifyJson(masked, 2);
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
}
function loadTabs(): { tabs: HttpTab[]; activeId: number } {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_TABS) ?? 'null');
    if (raw && Array.isArray(raw.tabs) && raw.tabs.length) {
      const tabs: HttpTab[] = raw.tabs.map((t: any, i: number) => ({
        id: t.id ?? i + 1,
        form: hydrate(t.form ?? {}),
        ai: t.ai,
      }));
      const activeId = tabs.some((t) => t.id === raw.activeId) ? raw.activeId : tabs[0].id;
      return { tabs, activeId };
    }
  } catch {
    /* fall through to migration */
  }
  // migrate a pre-tabs single form (LS_FORM), else start with one empty tab
  const old = loadJson<Partial<HttpForm>>(LS_FORM, {});
  return { tabs: [{ id: 1, form: hydrate(old) }], activeId: 1 };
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

const ResponseBody = memo(function ResponseBody({
  result,
  parsed,
  view,
}: {
  result: HttpResult;
  parsed: unknown;
  view: string;
}) {
  if (result.binary)
    return (
      <div>
        <div className="hint mb-2">
          Binary response ({result.contentType || 'unknown type'}, {result.sizeKnown === false ? 'over ' : ''}{fmtBytes(result.size ?? 0)}), not shown as text.
          {result.truncated && ' Only its first 2 MB were read, so Download saves those only.'}
        </div>
        <button
          className="btn-secondary"
          title={result.truncated ? 'Save the first 2 MB of the response to a file' : 'Save the binary response to a file'}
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
          {result.truncated ? 'Download the first 2 MB' : 'Download'}
        </button>
      </div>
    );
  if (parsed !== undefined && view === 'tree') return <JsonTree data={parsed} />;
  if (parsed !== undefined && view === 'pretty') return <pre>{formatJson(result.bodyText ?? '', 2)}</pre>;
  return <pre>{result.bodyText || '(empty body)'}</pre>;
});

export default function HttpPanel() {
  const init = useRef<{ tabs: HttpTab[]; activeId: number } | null>(null);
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
      if (!s) return;
      setPickedSaved(s.name);
      openForm(hydrate(s.form));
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
      setTabs((ts) => [...ts, { id, form }]);
      setActiveId(id);
      flash('Opened in a new tab: change the URL to where it should go, then Send');
    };
    window.addEventListener(OPEN_HTTP, on);
    return () => window.removeEventListener(OPEN_HTTP, on);
  });
  const [pickedSaved, setPickedSaved] = useState('');
  // per-tab result & busy (in memory only), so parallel sends don't clobber
  const [resultsMap, setResultsMap] = useState<Record<number, HttpResult | null>>({});
  const [busyMap, setBusyMap] = useState<Record<number, boolean>>({});
  const result = resultsMap[activeId] ?? null;
  const busy = !!busyMap[activeId];
  const [showHeaders, setShowHeaders] = useState(false);
  const [logOpen, setLogOpen] = useState(false);
  const [respView, setRespView] = useState<'pretty' | 'tree' | 'raw'>('tree');
  const [hist, setHist] = useState<HttpHist[]>(() =>
    loadJson<HttpHist[]>(LS_HISTORY, []).map((h) => ({ ...h, form: { ...h.form, files: withoutFileContent(h.form.files ?? []) } })),
  );
  const [histFilter, setHistFilter] = useState('');
  const [tab, setTab] = useState<'response' | 'history'>('response');
  // each tab's form as it was last opened, sent or saved (in memory): a tab that differs has
  // changes of its own, and opening something else must not replace them
  const bases = useRef<Record<number, string>>({});
  const isDirty = (t: HttpTab) => JSON.stringify(t.form) !== (bases.current[t.id] ?? JSON.stringify(hydrate({ timeoutMs: t.form.timeoutMs })));
  // ids come from a counter, not from the last render: two opens in one moment get two tabs
  const lastId = useRef(0);
  const nextId = () => (lastId.current = Math.max(lastId.current, ...tabs.map((t) => t.id)) + 1);

  const set = <K extends keyof HttpForm>(k: K, v: HttpForm[K]) => setForm((f) => ({ ...f, [k]: v }));
  const aborts = useRef<Record<number, AbortController>>({});

  const persisted = useMemo(() => ({ tabs, activeId }), [tabs, activeId]);
  usePersist(LS_TABS, persisted, () =>
    JSON.stringify({ tabs: tabs.map((t) => ({ id: t.id, form: unsaved(t.form), ai: t.ai })), activeId }),
  );

  // ── tab operations ──────────────────────────────────────────────────────────
  const tabLabel = (t: HttpTab) => {
    const host = t.form.url.replace(/^https?:\/\//, '').split(/[/?]/)[0] || 'new';
    return `${t.ai ? 'AI · ' : ''}${t.form.method} ${host}`;
  };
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
      });
      // the assistant reads the first send only: the tab is the user's from here
      setTabs((ts) => ts.map((t) => (t.id === tid ? { ...t, ai: undefined } : t)));
    }
    if (res.ok && sentForm.vars.extract.some((x) => x.name.trim() && x.path.trim())) {
      // only a successful answer is read: an error body must not overwrite a good value
      if ((res.status ?? 0) < 200 || (res.status ?? 0) >= 300)
        flash(`Nothing extracted: the response was HTTP ${res.status}`);
      else
        extractInto(sentForm.vars.extract, { body: res.bodyText ?? '', headers: res.headers ?? {}, jsonBody: true }, sentEnv).then(
          ({ env, names }) => names.length && flash(`Saved ${names.join(', ')} to environment "${env}"`),
          (e) => flash(String(e?.message ?? e)),
        );
    }
    // a server may echo what it was sent (httpbin's /get echoes the Authorization header): the
    // kept snapshot never carries a secret value nor the Auth box's credentials
    const text = maskSecrets(res.ok ? (res.bodyText ?? '') : (res.error ?? ''), hidden);
    // a failure keeps why it failed and its record, so a restored entry reads as it did
    const failure = res.ok
      ? {}
      : {
          detail: res.detail ? (maskDeep(res.detail, hidden) as AttemptError) : undefined,
          log: res.log ? shareableLog(res.log, hidden) : undefined,
        };
    setHist((h) => {
      const next: HttpHist[] = [
        {
          at: new Date().toISOString(),
          // strip credentials and secret values — history is an implicit record of every
          // request; saved requests keep them, opt-in. {{templates}} are kept as written.
          form: unsaved(sentForm),
          ok: res.ok && (res.status ?? 0) < 400,
          status: res.status,
          durationMs: res.durationMs,
          snapshot: { text: text.slice(0, SNAP_MAX), truncated: text.length > SNAP_MAX, ...failure },
        },
        ...h,
      ].slice(0, HISTORY_MAX);
      localStorage.setItem(LS_HISTORY, JSON.stringify(next));
      return next;
    });
    setBusyMap((m) => ({ ...m, [tid]: false }));
  };

  const persistSaved = (next: { name: string; form: HttpForm }[]) => {
    setSaved(next);
    // file content is never kept: a few uploads would outgrow what Conduit's store takes
    localStorage.setItem(LS_SAVED, JSON.stringify(next.map((x) => ({ ...x, form: { ...x.form, files: withoutFileContent(x.form.files) } }))));
  };
  const [flashMsg, flash] = useFlash();

  /**
   * A cURL command is multi-line and long, so it is pasted into a field rather
   * than a single-line dialog, and the outcome is reported in the same place
   * every other outcome in this panel is.
   */
  const [curlOpen, setCurlOpen] = useState(false);
  const [curlText, setCurlText] = useState('');

  const importCurl = () => {
    const text = curlText.trim();
    if (!text) return flash('Paste a cURL command first');
    const parsed = parseCurl(text);
    if (!parsed) return flash('No cURL command found in that text');
    if ('error' in parsed) return flash(parsed.error);
    // the request is replaced whole; this tab's Variables stay
    setForm((f) => hydrate({ ...fromCurl(parsed), vars: f.vars, timeoutMs: parsed.timeoutMs ?? f.timeoutMs }));
    setCurlText('');
    setCurlOpen(false);
    flash(parsed.notes.length ? `Request filled from cURL. Not carried over: ${parsed.notes.join('; ')}` : 'Request filled from cURL');
  };
  const curlOf = (reveal = false) => {
    const val = (k: string, v: string) => (reveal ? v : maskHeaderValue(k, v));
    const url = reveal ? fullUrl : maskUrl(fullUrl);
    // HEAD is `-I`: `-X HEAD` makes curl wait for a body that never comes
    // -L and -k: the same redirect and certificate choices Conduit sends with
    const opts = `${form.followRedirects ? ' -L' : ''}${form.insecure ? ' -k' : ''}`;
    const lines = [`curl${opts} ${form.method === 'HEAD' ? '-I' : `-X ${form.method}`} ${shellQuote(url)}`];
    for (const [k, v] of Object.entries(sentHeadersOf(form))) lines.push(`  -H ${shellQuote(`${k}: ${val(k, v)}`)}`);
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
      } else if (form.body) lines.push(`  --data-raw ${shellQuote(reveal ? form.body : maskedBody(form.body))}`);
    }
    return lines.join(' \\\n');
  };

  /**
   * Put a saved or past request in place: in this tab when it holds nothing of its own, else in a
   * new tab, so neither unsent changes nor the assistant's prepared request (whose answer it
   * waits for) are lost. The tab it went to.
   */
  const openForm = (f: HttpForm): number => {
    let id = active.id;
    if (active.ai || isDirty(active)) {
      id = nextId();
      setTabs((ts) => [...ts, { id, form: f }]);
      setActiveId(id);
      flash(active.ai ? "Opened in a new tab: this one holds the assistant's request" : 'Opened in a new tab: this one has unsent changes');
    } else setTabs((ts) => ts.map((t) => (t.id === id ? { id, form: f } : t)));
    bases.current[id] = JSON.stringify(f);
    return id;
  };

  const restore = (h: HttpHist) => {
    const id = openForm(hydrate(h.form));
    if (h.snapshot) {
      const text = h.snapshot.text + (h.snapshot.truncated ? '\n… (truncated in history)' : '');
      // no status means no answer came back: the snapshot is the error, not a body
      const r: HttpResult =
        h.status == null
          ? { ok: false, error: text, durationMs: h.durationMs, detail: h.snapshot.detail, log: h.snapshot.log }
          : { ok: true, status: h.status, bodyText: text, durationMs: h.durationMs };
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
  const respViews = parsedResp !== undefined ? (['tree', 'pretty', 'raw'] as const) : (['raw'] as const);
  const respViewEff = (respViews as readonly string[]).includes(respView) ? respView : 'raw';

  const loadExample = (ex: typeof EXAMPLES.http) => {
    const blank = !form.url.trim();
    const next = hydrate({ method: ex.method, url: ex.url, query: ex.query });
    if (blank) {
      setForm(next);
      bases.current[active.id] = JSON.stringify(next);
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
                  title="Copy this request as a cURL command, with credential headers, query values and passwords masked. {{variables}} are left as written."
                />
                <CopyButton
                  text={() => curlOf(true)}
                  label="Copy with secrets"
                  title="Copy this request as a cURL command exactly as it would be sent, credentials included"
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
                setPickedSaved(e.target.value);
                const s = saved.find((x) => x.name === e.target.value);
                if (s) openForm(hydrate(s.form));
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
              canSave={() => (form.url.trim() ? null : 'Enter a URL first')}
              onSave={(name) => {
                persistSaved([...saved.filter((s) => s.name !== name), { name, form }]);
                setPickedSaved(name);
                bases.current[active.id] = JSON.stringify(form);
                return form.files.length ? `Saved "${name}"; its files are not kept, so pick them again when you open it` : `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            <button
              className="btn-secondary btn-danger"
              title="Delete the selected saved request"
              disabled={!pickedSaved}
              onClick={() => {
                persistSaved(saved.filter((s) => s.name !== pickedSaved));
                setPickedSaved('');
              }}
            >
              Delete
            </button>
          </div>
          {flashMsg && <div className="toast">{flashMsg}</div>}

          {curlOpen && (
            <div className="refl-box">
              <textarea
                rows={4}
                spellCheck={false}
                aria-label="cURL command"
                autoFocus
                placeholder="curl 'https://api.example.com/v1/things' -H 'authorization: Bearer …'"
                value={curlText}
                onChange={(e) => setCurlText(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) importCurl();
                }}
              />
              <div className="inline mt-2">
                <button className="btn-primary" onClick={importCurl}>
                  Fill from cURL
                </button>
                <button
                  className="btn-ghost"
                  onClick={() => {
                    setCurlOpen(false);
                    setCurlText('');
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
            {schemeMissing(form.url) ? (
              <div className="hint text-bad">Start the URL with http:// or https://.</div>
            ) : activeQuery > 0 ? (
              <div className="hint break">Sends to {fullUrl}</div>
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
            hint={!bodyAllowed && form.bodyKind !== 'none' ? `${form.method} requests are sent without a body.` : undefined}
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
                onChange={(e) => set('body', e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) send();
                }}
              />
            )}
            {(form.bodyKind === 'form' || form.bodyKind === 'multipart') && (
              <div className="mt-2">
                <KvTable rows={form.form} onChange={(r) => set('form', r)} ph={['field', 'value']} />
              </div>
            )}
            {form.bodyKind === 'multipart' && (
              <>
                <label htmlFor="http-files">Files</label>
                <input
                  id="http-files"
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

        <div className="right">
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
                      <span>
                        {result.sizeKnown === false ? 'over ' : ''}
                        {fmtBytes(result.size)}
                      </span>
                    </>
                  )}
                  {result.truncated && (
                    <>
                      <span className="sep">·</span>
                      <span title="Only the first 2 MB of the body are read and shown">first 2 MB shown</span>
                    </>
                  )}
                </div>
              )}
              {result?.ok && result.finalUrl && (
                <div className="hint break mb-2" title={result.redirects?.map((r) => `${r.status} → ${r.url}`).join('\n')}>
                  Redirected {result.redirects?.length === 1 ? 'once' : `${result.redirects?.length} times`} (
                  {result.redirects?.map((r) => r.status).join(' → ')}): the response is from <code>{result.finalUrl}</code>
                </div>
              )}
              {result?.ok && (
                <div className="result-bar">
                  {respViews.length > 1 && (
                    <div className="seg seg-sm" role="group" aria-label="Response view">
                      {respViews.map((v) => (
                        <button
                          type="button"
                          key={v}
                          className={respViewEff === v ? 'on' : ''}
                          aria-pressed={respViewEff === v}
                          title={`Show the response as ${v}`}
                          onClick={() => setRespView(v)}
                        >
                          {v === 'tree' ? 'Tree' : v === 'pretty' ? 'Pretty' : 'Raw'}
                        </button>
                      ))}
                    </div>
                  )}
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
                  {!result.binary && <CopyButton text={result.bodyText ?? ''} label="Copy body" title="Copy the response body" />}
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
              {result ? (
                result.ok &&
                !(logOpen && result.log && !result.binary && !result.bodyText) && (
                  <ResponseBody result={result} parsed={parsedResp} view={respViewEff} />
                )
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
                <button
                  className="btn-secondary btn-danger btn-sm"
                  title="Delete every entry in the request history"
                  onClick={() => {
                    setHist([]);
                    localStorage.removeItem(LS_HISTORY);
                  }}
                >
                  Clear history
                </button>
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
                <td>{blankCredentials && isSensitiveHeader(k) ? '•••' : maskSecrets(v, mask)}</td>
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
