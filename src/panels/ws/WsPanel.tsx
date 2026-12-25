import { useEffect, useMemo, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { SaveAs } from '../../components/SaveAs';
import { onOpenItem } from '../../lib/nav';
import { ConfirmButton } from '../../components/ConfirmButton';
import { ConnPill, Empty, FeedRow, LongField, MOD, PanelHead, ReqTabs, Section, usePersist } from '../../components/ui';
import { EXAMPLES } from '../../lib/examples';
import { OutcomeView, type Outcome } from '../../components/AttemptLog';
import { downloadJson, isSensitiveHeader, MASK, maskUrl } from '../../lib/share';
import AuthBox, { AUTH_DEFAULTS, authHeader } from '../../components/AuthBox';
import { RequestVarsBox } from '../../components/RequestVarsBox';
import { activeEnv, maskSecrets, NO_REQUEST_VARS, resolve, usesVars, useEnvs } from '../../lib/vars';
import { credentialValues, DEFAULTS, messageBytes, unsaved, type WsForm } from './wsForm';
import type { AttemptLog } from '../../lib/types';
import { aiSecrets, preparedVars, reportAiResult, secretRefs, useAiHeld, useAiPrepare, type AiTag, type PreparedVars } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { addFlags, tabScope, useFlagGuard, useFlagTabs } from '../../ai/AiFlags';
import { streamFetch } from '../../lib/streams';

const LS_TABS = 'conduit.ws.tabs.v1';
const LS_FORM = 'conduit.ws.form.v1'; // legacy single-form (migrated)
const LS_SAVED = 'conduit.ws.saved.v1';

/** The most messages a tab keeps; older ones are dropped, and the feed says how many. */
const MAX_MSGS = 300;
/** How long arriving messages are gathered before the feed is drawn again: a fast stream
 *  redraws a few times a second rather than once per message. */
const BATCH_MS = 50;
/** How often, at most, an assistant's tab tells it how it stands. */
const REPORT_MS = 400;

const SSE_METHODS = ['GET', 'POST', 'PUT', 'PATCH'];

/** How much message text one report gives the assistant, newest first. */
const MESSAGES_FOR_AI = 48 * 1024;

/** `ai`: prepared by the assistant, which follows the tab while it stays on what was prepared
 *  (`target`: its mode and URL) */
interface WTab { id: number; form: WsForm; ai?: AiTag & { target: string } }
interface Msg { id: number; dir: 'in' | 'out' | 'sys'; at: string; text: string; channel?: string; meta?: string }
/** A tab's messages, newest first, and how many older ones were dropped past [`MAX_MSGS`]. */
interface Feed { list: Msg[]; dropped: number }
const NO_FEED: Feed = { list: [], dropped: 0 };
/** What the server answered instead of a stream (a 401, say), passed on by the proxy. */
interface Refusal { status: number; body?: string; bodyError?: string | null }
type St = {
  s: 'idle' | 'connecting' | 'live' | 'error';
  /** why it closed, while idle; what it waits for, while connecting */
  msg?: string;
  /** why it failed, while in error */
  outcome?: Outcome;
  response?: Refusal;
  /** the record of the handshake that opened the stream */
  openLog?: AttemptLog;
};
/** What a connection was opened with: the form with its variables filled, and the values to mask. */
interface Sent { form: WsForm; secrets: string[] }

/** RFC 6455 close codes, for reading a close at a glance. */
const CLOSE_CODES: Record<number, string> = {
  1000: 'normal closure',
  1001: 'going away',
  1002: 'protocol error',
  1003: 'unsupported data',
  1005: 'no status code',
  1006: 'abnormal closure',
  1007: 'invalid payload',
  1008: 'policy violation',
  1009: 'message too big',
  1010: 'missing extension',
  1011: 'server error',
  1012: 'service restart',
  1013: 'try again later',
  1014: 'bad gateway',
  1015: 'TLS handshake failed',
};
function closeText(code: number, reason?: string): string {
  const name = CLOSE_CODES[code] ?? (code >= 4000 ? 'application-defined' : '');
  return `closed ${code}${name ? ` (${name})` : ''}${reason ? ` · ${reason}` : ''}`;
}
/** Headers one per line, credential values blanked: the feed can be copied and shared. */
function headerLines(h?: Record<string, string> | null): string {
  return Object.entries(h ?? {})
    .map(([k, v]) => `${k}: ${isSensitiveHeader(k) ? MASK : v}`)
    .join('\n');
}
/** A failure as connection state: flat text, or the proxy's error envelope / JSON error body. */
function errorState(j: any, fallback: string): St {
  return {
    s: 'error',
    outcome: { ok: false, text: j?.error || fallback, ms: j?.ms, detail: j?.detail ?? null, log: j?.log ?? null },
    response: typeof j?.status === 'number' ? { status: j.status, body: j.body, bodyError: j.bodyError } : undefined,
  };
}

/* A binary frame arrives base64-encoded with its byte count, because the wire
   is JSON and the bytes are not guaranteed to be valid UTF-8. Label it so the
   feed cannot be mistaken for text the server actually sent. */
function frameText(env: { data?: unknown; encoding?: string; bytes?: number }): string {
  const data = String(env.data ?? '');
  return env.encoding === 'base64' ? `[binary ${env.bytes ?? 0} bytes, base64]\n${data}` : data;
}
const MODE_DEFAULT: Record<WsForm['mode'], string> = { ws: 'wss://', sio: 'http://', sse: 'https://' };

/** A URL nobody typed: empty, a bare scheme, or one of the examples. */
function isPlaceholderUrl(url: string): boolean {
  const u = url.trim();
  return !u || /^(wss?|https?):\/\/$/i.test(u) || u === EXAMPLES.ws.url || u === EXAMPLES.sse.url;
}

function loadJson<T>(key: string, fb: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fb;
  } catch {
    return fb;
  }
}
function hydrate(f: Partial<WsForm>): WsForm {
  return { ...DEFAULTS, ...f, auth: { ...AUTH_DEFAULTS, ...(f.auth ?? {}) }, vars: { ...NO_REQUEST_VARS, ...(f.vars ?? {}) } };
}
/** The tabs as the draft kept them; `clean`: those that held nothing of their own when it was
 *  written (as added, opened or saved), so opening a saved connection after a reload may replace
 *  them; `links`: the saved connection each tab was opened from or saved as, by tab. */
function loadTabs(): { tabs: WTab[]; activeId: number; clean: number[]; links: Record<number, string> } {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_TABS) ?? 'null');
    if (raw && Array.isArray(raw.tabs) && raw.tabs.length) {
      const tabs: WTab[] = raw.tabs.map((t: any, i: number) => ({ id: t.id ?? i + 1, form: hydrate(t.form ?? {}), ai: t.ai }));
      const activeId = tabs.some((t) => t.id === raw.activeId) ? raw.activeId : tabs[0].id;
      const clean = raw.tabs.filter((t: any) => t.clean === true).map((t: any, i: number) => t.id ?? i + 1);
      const links: Record<number, string> = Object.fromEntries(
        raw.tabs.flatMap((t: any, i: number) => (typeof t.saved === 'string' && t.saved ? [[t.id ?? i + 1, t.saved]] : [])),
      );
      return { tabs, activeId, clean, links };
    }
  } catch {
    /* fall through */
  }
  const old = loadJson<Partial<WsForm>>(LS_FORM, {});
  return { tabs: [{ id: 1, form: hydrate(old) }], activeId: 1, clean: [], links: {} };
}

/** The header lines as an object, or which lines cannot be one (no `name:` part). */
function headersObj(f: WsForm): { h: Record<string, string>; bad: string[] } {
  const h: Record<string, string> = {};
  const bad: string[] = [];
  f.headers.split('\n').forEach((line, n) => {
    if (!line.trim()) return;
    const i = line.indexOf(':');
    if (i > 0 && line.slice(0, i).trim()) h[line.slice(0, i).trim()] = line.slice(i + 1).trim();
    else bad.push(`line ${n + 1} ("${line.trim().slice(0, 40)}") has no "name:" part`);
  });
  return { h, bad };
}
/** The handshake headers to send: the header lines, then the Auth box's Authorization, which
 *  wins over an Authorization line so the same credential goes every time. */
function sendHeaders(f: WsForm, extra: Record<string, string> = {}): Record<string, string> {
  const h = { ...headersObj(f).h, ...extra };
  const a = authHeader(f.auth);
  if (a) {
    for (const k of Object.keys(h)) if (k.toLowerCase() === 'authorization') delete h[k];
    h.authorization = a;
  }
  return h;
}
/** The headers query parameter (the lines were checked by `notReady`). */
const headersParam = (h: Record<string, string>): string => btoa(unescape(encodeURIComponent(JSON.stringify(h))));

/** Whether `f` sends a body when it opens an event stream. */
const sseSendsBody = (f: WsForm) => f.mode === 'sse' && !['GET', 'HEAD'].includes(f.sseMethod);

/**
 * The text fields `f` opens its connection with that may hold `{{name}}` references, keyed by how
 * an error should name them. A field the mode leaves out is not filled.
 */
function templatesOf(f: WsForm): Record<string, string> {
  const t: Record<string, string> = { URL: f.url, headers: f.headers };
  if (f.auth.type === 'bearer' || f.auth.type === 'oauth2') t['auth token'] = f.auth.bearer;
  if (f.auth.type === 'basic') {
    t['auth user'] = f.auth.basicUser;
    t['auth password'] = f.auth.basicPass;
  }
  if (f.auth.type === 'raw') t['auth value'] = f.auth.raw;
  if (f.mode === 'ws') t.subprotocols = f.protocols;
  if (f.mode === 'sio') {
    t.path = f.sioPath;
    t.namespace = f.sioNamespace;
    t['handshake query'] = f.sioQuery;
    t['auth JSON'] = f.sioAuth;
  }
  if (sseSendsBody(f)) t.body = f.sseBody;
  return t;
}
/** `f` with the fields `templatesOf(f)` named replaced by their filled values in `r`. */
function applyRendered(f: WsForm, r: Record<string, string>): WsForm {
  const v = (key: string, fallback: string) => r[key] ?? fallback;
  return {
    ...f,
    url: v('URL', f.url),
    headers: v('headers', f.headers),
    protocols: v('subprotocols', f.protocols),
    sioPath: v('path', f.sioPath),
    sioNamespace: v('namespace', f.sioNamespace),
    sioQuery: v('handshake query', f.sioQuery),
    sioAuth: v('auth JSON', f.sioAuth),
    sseBody: v('body', f.sseBody),
    auth: {
      ...f.auth,
      bearer: v('auth token', f.auth.bearer),
      basicUser: v('auth user', f.auth.basicUser),
      basicPass: v('auth password', f.auth.basicPass),
      raw: v('auth value', f.auth.raw),
    },
  };
}

/** Why the form cannot connect yet, or null when it can. */
function notReady(f: WsForm): string | null {
  const url = f.url.trim();
  if (!url || /^(wss?|https?):\/\/$/i.test(url)) return 'Enter a URL first.';
  // a URL that is one {{variable}} is judged once it is filled
  const templated = url.startsWith('{{');
  if (!templated) {
    if (f.mode === 'sse' && !/^https?:\/\//i.test(url)) return 'The URL must start with http:// or https://.';
    if (f.mode === 'sio' && !sioTarget(f)) return 'The URL must start with http://, https://, ws:// or wss:// and name a host.';
    if (f.mode === 'ws' && !/^wss?:\/\//i.test(url)) return 'The URL must start with ws:// or wss://.';
  }
  const { bad } = headersObj(f);
  if (bad.length) return `Fix the headers: ${bad.join('; ')}.`;
  if (f.timeoutMs.trim() && !/^\d+$/.test(f.timeoutMs.trim())) return 'The timeout must be a whole number of milliseconds.';
  if (f.mode !== 'sse' && f.pingSec.trim() && !/^\d+$/.test(f.pingSec.trim())) return 'The keepalive must be a whole number of seconds.';
  if (f.mode === 'sio' && f.sioAuth.trim()) {
    if (f.sioVersion === '3') return 'Auth JSON needs Socket.IO 3 or later (Engine.IO v4): for Socket.IO 2, put the token in the Handshake query.';
    try {
      JSON.parse(f.sioAuth);
    } catch {
      // a reference makes it JSON only once filled: checked again then
      if (!f.sioAuth.includes('{{')) return 'The Auth JSON is not valid JSON.';
    }
  }
  return null;
}

/* Socket.IO's own handshake URL. The path falls back only when it is blank
   after trimming the slashes off — `'/' + ''` is still truthy, so a plain
   `||` fallback would let an empty path through as `//`. */
function sioTarget(f: WsForm): string | null {
  let u = f.url.trim();
  if (!u) return null;
  u = u.replace(/^http:/i, 'ws:').replace(/^https:/i, 'wss:');
  // A host is required, not just a scheme: trimming trailing slashes off a
  // bare "wss://" would otherwise yield "wss:" and a malformed target.
  if (!/^wss?:\/\/[^/?#]+/i.test(u)) return null;
  u = u.replace(/\/+$/, '');
  const trimmed = f.sioPath.trim().replace(/^\/+|\/+$/g, '');
  const path = trimmed ? `/${trimmed}` : '/socket.io';
  const extra = f.sioQuery.trim() ? `&${f.sioQuery.trim().replace(/^[?&]/, '')}` : '';
  return `${u}${path}/?EIO=${f.sioVersion === '3' ? 3 : 4}&transport=websocket${extra}`;
}

/** "/ns," for a real namespace, empty for the default one. */
function nsPrefix(f: WsForm) {
  const ns = f.sioNamespace.trim();
  return ns && ns !== '/' ? `${ns.startsWith('/') ? ns : `/${ns}`},` : '';
}

/** The options a proxy connection is opened with, as the proxy reads them. */
function proxyOptions(f: WsForm): Record<string, string> {
  const o: Record<string, string> = {};
  if (f.insecure) o.insecure = '1';
  if (f.timeoutMs.trim()) o.timeoutMs = f.timeoutMs.trim();
  if (f.mode !== 'sse' && f.pingSec.trim() && Number(f.pingSec) > 0) o.ping = f.pingSec.trim();
  return o;
}

export default function WsPanel() {
  const init = useRef<ReturnType<typeof loadTabs> | null>(null);
  if (!init.current) init.current = loadTabs();
  const [tabs, setTabs] = useState<WTab[]>(init.current.tabs);
  const [activeId, setActiveId] = useState<number>(init.current.activeId);
  // what the assistant prepared here, for the list of what waits for the user and its Not now
  useAiHeld(
    'ws',
    tabs.map((t) => t.ai),
    (id) => setTabs((ts) => ts.map((t) => (t.ai?.id === id ? { ...t, ai: undefined } : t))),
    (id) => {
      const t = tabs.find((x) => x.ai?.id === id);
      if (t) setActiveId(t.id);
    },
  );
  const active = tabs.find((t) => t.id === activeId) ?? tabs[0];
  const form = active.form;
  const envs = useEnvs();

  const [saved, setSaved] = useState<{ name: string; form: WsForm }[]>(() => loadJson(LS_SAVED, []));
  // which saved connection each tab was opened from or saved as (per tab, as in gRPC; kept with
  // the draft, so a reload keeps it): the Save box offers that name and saves over it without
  // asking while it is as this tab last saw it; any other existing name, or that one saved from
  // another tab since, asks first, so a tab never silently replaces what another tab saved
  const [savedOf, setSavedOf] = useState<Record<number, string>>(() =>
    Object.fromEntries(Object.entries(init.current!.links).filter(([, name]) => saved.some((s) => s.name === name))),
  );
  const picked = savedOf[active.id] ?? '';
  /** each linked tab's saved connection as it last saw it */
  const linkedAs = useRef<Record<number, string> | null>(null);
  if (!linkedAs.current)
    linkedAs.current = Object.fromEntries(
      Object.entries(savedOf).map(([id, name]) => [id, JSON.stringify(hydrate(saved.find((s) => s.name === name)!.form))]),
    );
  const linkSaved = (id: number, name: string, as?: WsForm) => {
    if (name && as) linkedAs.current![id] = JSON.stringify(hydrate(as));
    else delete linkedAs.current![id];
    setSavedOf((m) => {
      const c = { ...m };
      if (name) c[id] = name;
      else delete c[id];
      return c;
    });
  };
  // each tab's form as it was added, opened or saved (in memory, and across a reload for the tabs
  // the draft says were clean): a tab that differs, or has no such form, has changes of its own,
  // which opening a saved connection must not replace
  const bases = useRef<Record<number, string> | null>(null);
  if (!bases.current)
    bases.current = Object.fromEntries(
      init.current.tabs.filter((t) => init.current!.clean.includes(t.id)).map((t) => [t.id, JSON.stringify(t.form)]),
    );

  // per-tab runtime (memory only)
  const [msgsMap, setMsgsMap] = useState<Record<number, Feed>>({});
  const [stateMap, setStateMap] = useState<Record<number, St>>({});
  const [filterMap, setFilterMap] = useState<Record<number, string>>({});
  const [outboxMap, setOutboxMap] = useState<Record<number, string>>({});
  /** a paused tab's feed as it was when paused: the list on screen stays still */
  const [pausedMap, setPausedMap] = useState<Record<number, Msg[]>>({});
  const wsRefs = useRef<Map<number, WebSocket>>(new Map());
  const sseRefs = useRef<Map<number, AbortController>>(new Map());
  /** Engine.IO v3: the ping timer each Socket.IO tab runs */
  const sioPings = useRef<Map<number, ReturnType<typeof setInterval>>>(new Map());
  const ackSeq = useRef<Record<number, number>>({});
  /** what each open connection was opened with, for masking and for Socket.IO framing */
  const sentRef = useRef<Record<number, Sent>>({});
  /** bumped by every connect and disconnect: a connect still filling its variables checks it */
  const gens = useRef<Record<number, number>>({});
  const idRef = useRef(0);

  const setForm = (u: (f: WsForm) => WsForm) =>
    setTabs((ts) => ts.map((t) => (t.id === active.id ? { ...t, form: u(t.form) } : t)));
  const set = <K extends keyof WsForm>(k: K, v: WsForm[K]) => setForm((f) => ({ ...f, [k]: v }));

  // which tabs hold nothing of their own changes on a Save or an open too: kept with them
  const cleanIds = tabs.filter((t) => JSON.stringify(t.form) === bases.current![t.id]).map((t) => t.id).join(',');
  const persisted = useMemo(() => ({ tabs, activeId, cleanIds, savedOf }), [tabs, activeId, cleanIds, savedOf]);
  usePersist(LS_TABS, persisted, () =>
    JSON.stringify({
      tabs: tabs.map((t) => ({
        id: t.id,
        form: unsaved(t.form),
        ai: t.ai,
        ...(JSON.stringify(t.form) === bases.current![t.id] ? { clean: true } : {}),
        ...(savedOf[t.id] ? { saved: savedOf[t.id] } : {}),
      })),
      activeId,
    }),
  );

  // Messages are gathered and drawn together: a stream of hundreds a second would otherwise
  // rebuild the feed once per message.
  const queued = useRef<Record<number, Msg[]>>({});
  const flushTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const flush = () => {
    flushTimer.current = null;
    const q = queued.current;
    queued.current = {};
    setMsgsMap((mm) => {
      const next = { ...mm };
      for (const [k, fresh] of Object.entries(q)) {
        const id = Number(k);
        const prev = mm[id] ?? NO_FEED;
        const all = [...fresh, ...prev.list];
        next[id] = { list: all.slice(0, MAX_MSGS), dropped: prev.dropped + Math.max(0, all.length - MAX_MSGS) };
      }
      return next;
    });
  };
  const push = (id: number, m: Omit<Msg, 'id'>) => {
    (queued.current[id] ??= []).unshift({ ...m, id: idRef.current++ });
    if (queued.current[id].length > MAX_MSGS * 2) queued.current[id].length = MAX_MSGS * 2;
    flushTimer.current ??= setTimeout(flush, BATCH_MS);
  };
  const setSt = (id: number, s: St) => setStateMap((m) => ({ ...m, [id]: s }));

  useEffect(
    () => () => {
      wsRefs.current.forEach((ws) => ws.close());
      sseRefs.current.forEach((ac) => ac.abort());
      sioPings.current.forEach((t) => clearInterval(t));
      if (flushTimer.current) clearTimeout(flushTimer.current);
    },
    [],
  );

  const stopSioPing = (id: number) => {
    const t = sioPings.current.get(id);
    if (t) clearInterval(t);
    sioPings.current.delete(id);
  };

  /** The server ended a Socket.IO session (DISCONNECT, or an engine.io close): the tab is idle
   *  again, with the reason, rather than left Connected with Emit on. */
  const sioEnded = (id: number, ws: WebSocket, why: string) => {
    stopSioPing(id);
    if (wsRefs.current.get(id) === ws) wsRefs.current.delete(id);
    ws.close(1000);
    setStateMap((m) => ({ ...m, [id]: { s: 'idle', msg: why, openLog: m[id]?.openLog } }));
    push(id, { dir: 'sys', at: new Date().toISOString(), text: why });
  };

  /* A Socket.IO connection is live only once the server acks CONNECT, so the
     proxy opening is not enough — `live` gates Emit, and emitting before the
     ack is dropped by the server. */
  const handleSio = (id: number, f: WsForm, ws: WebSocket, raw: string) => {
    if (!raw) return;
    const at = () => new Date().toISOString();
    const send = (frame: string) => {
      if (ws.readyState === WebSocket.OPEN) ws.send(frame);
    };
    const v3 = f.sioVersion === '3';
    const engine = raw[0];
    if (engine === '0') {
      let open: { pingInterval?: number; maxPayload?: number } = {};
      try {
        open = JSON.parse(raw.slice(1));
      } catch {
        /* the open packet is read only for its timings */
      }
      // a v4 open packet names maxPayload, a v3 one does not: a mismatch is said, not guessed at
      const looks = 'maxPayload' in open ? '4' : '3';
      push(id, {
        dir: 'sys',
        at: at(),
        text: `engine.io open (v${f.sioVersion})`,
        meta:
          looks !== f.sioVersion
            ? looks === '3'
              ? 'This server looks like Socket.IO 2 (Engine.IO v3): if the connection drops, choose v3 under Engine.IO.'
              : 'This server looks like Socket.IO 3 or later (Engine.IO v4): choose v4 under Engine.IO.'
            : undefined,
      });
      if (v3) {
        // Engine.IO v3: the client pings, and the default namespace needs no CONNECT
        stopSioPing(id);
        sioPings.current.set(id, setInterval(() => send('2'), Math.max(1000, open.pingInterval ?? 25000)));
        if (nsPrefix(f)) send(`40${nsPrefix(f)}`);
      } else send(`40${nsPrefix(f)}${f.sioAuth.trim()}`);
      return;
    }
    if (engine === '2') return send('3'); // ping → pong
    if (engine === '1') return sioEnded(id, ws, 'The server closed the Socket.IO session (engine.io close)');
    if (engine !== '4') return;

    const packet = raw.slice(1);
    const type = packet[0];
    let rest = packet.slice(1);
    // binary packets carry their attachment count first: `51-["name",{"_placeholder":true,"num":0}]`
    const attach = /^(\d+)-/.exec(rest);
    if ((type === '5' || type === '6') && attach) rest = rest.slice(attach[0].length);
    if (rest.startsWith('/')) {
      const comma = rest.indexOf(',');
      rest = comma >= 0 ? rest.slice(comma + 1) : '';
    }
    if (type === '0') {
      setStateMap((m) => ({ ...m, [id]: { s: 'live', openLog: m[id]?.openLog } }));
      push(id, { dir: 'sys', at: at(), text: 'Connected (Socket.IO)' });
    } else if (type === '1') {
      sioEnded(id, ws, 'Disconnected by the server (Socket.IO DISCONNECT)');
    } else if (type === '4') {
      stopSioPing(id);
      setSt(id, { s: 'error', outcome: { ok: false, text: `The server refused the Socket.IO connection (connect_error)${rest ? `: ${rest}` : ''}` } });
      push(id, { dir: 'in', at: at(), text: `connect_error ${rest}` });
    } else if (type === '2' || type === '3' || type === '5' || type === '6') {
      // an ack id comes before the JSON array: an EVENT with one asks us to ack, an ACK answers ours
      const m = rest.match(/^(\d+)?([[{][\s\S]*)$/);
      const ackId = m?.[1];
      const ack = type === '3' || type === '6';
      const binary = type === '5' || type === '6';
      const meta = [
        binary ? `${attach?.[1] ?? 0} binary attachment(s) follow as binary frames` : '',
        !ack && ackId ? `the server asks for ack ${ackId}` : '',
      ]
        .filter(Boolean)
        .join(' · ');
      push(id, {
        dir: 'in',
        at: at(),
        text: m ? m[2] : rest,
        channel: ack ? `↓ ack ${ackId ?? ''}`.trim() : binary ? '↓ binary event' : undefined,
        meta: meta || undefined,
      });
    }
  };

  const disconnect = (id: number) => {
    gens.current[id] = (gens.current[id] ?? 0) + 1;
    stopSioPing(id);
    wsRefs.current.get(id)?.close();
    wsRefs.current.delete(id);
    sseRefs.current.get(id)?.abort();
    sseRefs.current.delete(id);
    setSt(id, { s: 'idle' });
  };

  /* SSE goes through fetch, not EventSource: the proxy hands back NDJSON (one line per event,
     with its name, id and retry), and when the server refuses the stream, a JSON error the
     browser can read; EventSource would see neither. It can also open a stream with POST and a
     body, which EventSource cannot. With Reconnect on, a stream that ends is opened again after
     the server's retry time, sending the last event id as Last-Event-ID, as EventSource does. */
  const connectSse = async (id: number, f: WsForm) => {
    const now = () => new Date().toISOString();
    let lastId: string | null = null;
    let retryMs = 3000;
    for (let attempt = 0; ; attempt++) {
      const ac = new AbortController();
      sseRefs.current.set(id, ac);
      const mine = () => sseRefs.current.get(id) === ac;
      setStateMap((m) => ({ ...m, [id]: { s: 'connecting', msg: attempt ? 'Reconnecting…' : undefined, openLog: m[id]?.openLog } }));
      const headers = sendHeaders(f, lastId != null ? { 'Last-Event-ID': lastId } : {});
      let r: Response;
      try {
        r = await streamFetch('/api/sse/proxy', {
          method: 'POST',
          signal: ac.signal,
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            target: f.url.trim(),
            headers: headersParam(headers),
            method: f.sseMethod,
            ...(sseSendsBody(f) ? { body: f.sseBody } : {}),
            ...(f.insecure ? { insecure: '1' } : {}),
            ...(f.timeoutMs.trim() ? { timeoutMs: Number(f.timeoutMs) } : {}),
          }),
        });
      } catch (e) {
        if (!mine()) return;
        sseRefs.current.delete(id);
        setSt(id, errorState(null, `Could not reach conduit's SSE proxy: ${(e as Error).message || e}`));
        return;
      }
      if (!r.ok || !(r.headers.get('content-type') ?? '').includes('ndjson')) {
        // a refusal (a 401, a 404) is not retried, as EventSource does not
        const text = await r.text().catch(() => '');
        if (!mine()) return;
        sseRefs.current.delete(id);
        let j: any = null;
        try {
          j = JSON.parse(text);
        } catch {
          /* not JSON */
        }
        setSt(id, errorState(j, `Conduit's SSE proxy answered ${r.status}${text ? `: ${text.slice(0, 200)}` : ''}`));
        return;
      }

      const reader = r.body!.pipeThrough(new TextDecoderStream()).getReader();
      let buf = '';
      type Ended = { how: 'close'; reason: string } | { how: 'error'; env: any };
      let ended: Ended | null = null;
      const handle = (env: any) => {
        if (env.kind === 'open') {
          setSt(id, { s: 'live', openLog: env.log });
          const info = [`HTTP ${env.status}`, env.contentType || 'no content-type', `${env.ms} ms`].join(' · ');
          push(id, { dir: 'sys', at: now(), text: headerLines(env.headers), channel: `Connected (SSE) · ${info}`, meta: env.warning || undefined });
        } else if (env.kind === 'event') {
          if (env.id != null) lastId = String(env.id);
          if (typeof env.retry === 'number') retryMs = env.retry;
          const meta = [env.event !== 'message' ? `event: ${env.event}` : '', env.id != null ? `id: ${env.id}` : '', env.retry != null ? `retry: ${env.retry} ms` : '']
            .filter(Boolean)
            .join(' · ');
          push(id, { dir: 'in', at: env.at, text: env.data, channel: `↓ ${env.event}`, meta: meta || undefined });
        } else if (env.kind === 'close') {
          ended = { how: 'close', reason: env.reason };
        } else if (env.kind === 'error') {
          ended = { how: 'error', env };
        }
      };
      try {
        for (;;) {
          const { value, done } = await reader.read();
          if (done) break;
          buf += value;
          let nl: number;
          while ((nl = buf.indexOf('\n')) >= 0) {
            const line = buf.slice(0, nl);
            buf = buf.slice(nl + 1);
            if (!line.trim()) continue;
            try {
              handle(JSON.parse(line));
            } catch {
              push(id, { dir: 'sys', at: now(), text: `Unreadable line from the proxy: ${line.slice(0, 200)}` });
            }
          }
        }
      } catch (e) {
        if (!mine()) return;
        ended = { how: 'error', env: { error: `The stream from conduit broke: ${(e as Error).message || e}` } };
      }
      if (!mine()) return;
      // set inside `handle`, which the narrowing above cannot see
      const end = ended as Ended | null;
      const why = end?.how === 'close' ? end.reason : end?.how === 'error' ? end.env.error || 'The stream failed' : 'the stream ended';
      if (!f.sseReconnect) {
        sseRefs.current.delete(id);
        if (end?.how === 'error') setSt(id, errorState(end.env, 'The stream failed'));
        else {
          setStateMap((m) => ({ ...m, [id]: { s: 'idle', msg: why, openLog: m[id]?.openLog } }));
          push(id, { dir: 'sys', at: now(), text: why });
        }
        return;
      }
      push(id, {
        dir: 'sys',
        at: now(),
        text: why,
        channel: `Reconnecting in ${(retryMs / 1000).toFixed(retryMs % 1000 ? 1 : 0)} s`,
        meta: lastId != null ? `Last-Event-ID: ${lastId}` : 'No event id yet: the stream starts over.',
      });
      setStateMap((m) => ({ ...m, [id]: { s: 'connecting', msg: `Reconnecting in ${Math.round(retryMs / 1000)} s…`, openLog: m[id]?.openLog } }));
      // Disconnect during the wait aborts it
      await new Promise<void>((done) => {
        const t = setTimeout(done, retryMs);
        ac.signal.addEventListener('abort', () => {
          clearTimeout(t);
          done();
        });
      });
      if (!mine()) return;
    }
  };

  const connectWs = (id: number, f: WsForm) => {
    const sio = f.mode === 'sio';
    const target = (sio ? sioTarget(f) : f.url.trim()) ?? '';
    const q = new URLSearchParams({
      target,
      headers: headersParam(sendHeaders(f)),
      ...(f.protocols.trim() && !sio ? { protocols: f.protocols.trim() } : {}),
      ...proxyOptions(f),
    });
    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    const ws = new WebSocket(`${proto}://${location.host}/api/ws/proxy?${q}`);
    setSt(id, { s: 'connecting' });
    ws.onmessage = (e) => {
      let env: any;
      try { env = JSON.parse(e.data); } catch { return; }
      if (env.kind === 'open') {
        // For Socket.IO the proxy being open is only the transport; `live`
        // waits for the CONNECT ack in handleSio.
        const info = [
          env.status != null ? `HTTP ${env.status}` : '',
          env.protocol ? `subprotocol ${env.protocol}` : f.protocols.trim() && !sio ? 'no subprotocol accepted' : '',
          env.ms != null ? `${env.ms} ms` : '',
        ]
          .filter(Boolean)
          .join(' · ');
        push(id, {
          dir: 'sys',
          at: new Date().toISOString(),
          text: headerLines(env.headers),
          channel: `${sio ? 'Transport connected' : 'Connected'}${info ? ` · ${info}` : ''}`,
        });
        setSt(id, { s: sio ? 'connecting' : 'live', openLog: env.log });
      }
      else if (env.kind === 'message') {
        // A binary frame is never engine.io framing — it is a Socket.IO
        // attachment — so it goes straight to the feed in both modes rather
        // than through handleSio, which would read base64 as a frame type.
        if (env.encoding === 'base64') push(id, { dir: 'in', at: env.at, text: frameText(env) });
        else if (sio) handleSio(id, f, ws, String(env.data ?? ''));
        else push(id, { dir: 'in', at: env.at, text: frameText(env) });
      }
      else if (env.kind === 'close') {
        stopSioPing(id);
        const text = `${env.by === 'server' ? 'Server ' : ''}${closeText(Number(env.code), env.reason)}`;
        setStateMap((m) => ({ ...m, [id]: { s: 'idle', msg: text, openLog: m[id]?.openLog } }));
        push(id, { dir: 'sys', at: new Date().toISOString(), text });
        wsRefs.current.delete(id);
      } else if (env.kind === 'error') {
        stopSioPing(id);
        // a Socket.IO 2 server refuses Engine.IO v4 with a 400: say what to change
        if (sio && f.sioVersion === '4' && env.status === 400)
          env = { ...env, error: `${env.error}. A Socket.IO 2 server needs Engine.IO v3: choose v3 under Engine.IO.` };
        setSt(id, errorState(env, 'The connection failed'));
      }
    };
    ws.onerror = () => {
      // the proxy's own error envelope, when there was one, says more than this
      setStateMap((m) =>
        m[id]?.s === 'error'
          ? m
          : { ...m, [id]: errorState(null, "The connection to conduit's WebSocket proxy failed") },
      );
      // drop the ref so the next click reconnects instead of toggling to disconnect
      if (wsRefs.current.get(id) === ws) wsRefs.current.delete(id);
    };
    ws.onclose = (ev) => {
      if (wsRefs.current.get(id) === ws && ev.code !== 1000 && ev.code !== 1005) {
        push(id, { dir: 'sys', at: new Date().toISOString(), text: `Proxy ${closeText(ev.code, ev.reason)}` });
      }
      if (wsRefs.current.get(id) === ws) {
        stopSioPing(id);
        wsRefs.current.delete(id);
        setStateMap((m) => ({ ...m, [id]: m[id]?.s === 'error' ? m[id] : { s: 'idle' } }));
      }
    };
    wsRefs.current.set(id, ws);
  };

  const guard = useFlagGuard('WS/SSE', tabScope(active));

  const connect = async (id: number) => {
    if (wsRefs.current.get(id) || sseRefs.current.get(id)) return disconnect(id);
    const t = tabs.find((x) => x.id === id);
    if (!t || notReady(t.form)) return;
    // fields the assistant asked the user to fill, still empty: say so once before connecting
    if (!guard.allow()) return;
    const gen = (gens.current[id] = (gens.current[id] ?? 0) + 1);
    const prev = msgsMap[id]?.list;
    if (prev?.length && !(prev[0].dir === 'sys' && prev[0].channel === 'Disconnected'))
      push(id, { dir: 'sys', at: new Date().toISOString(), text: '', channel: 'Disconnected', meta: 'Messages below are from the previous connection.' });
    // fill {{variables}} first; a connection that cannot be filled is not opened
    let f = t.form;
    let filled: string[] = [];
    const templates = templatesOf(f);
    if (usesVars(Object.values(templates), f.vars)) {
      setSt(id, { s: 'connecting', msg: 'Filling variables…' });
      try {
        const resolved = await resolve(templates, f.vars, activeEnv(envs));
        f = applyRendered(f, resolved.rendered);
        filled = resolved.secrets;
      } catch (e: any) {
        if (gens.current[id] !== gen) return;
        setSt(id, errorState(null, `variables: ${e?.message ?? e}`));
        return;
      }
      if (gens.current[id] !== gen) return; // cancelled while filling
      const why = notReady(f);
      if (why) {
        setSt(id, errorState(null, `After filling the variables: ${why}`));
        return;
      }
    }
    sentRef.current[id] = { form: f, secrets: [...filled, ...credentialValues(f), ...credentialValues(t.form)] };
    ackSeq.current[id] = 0;
    if (f.mode === 'sse') connectSse(id, f);
    else connectWs(id, f);
  };

  /** `text` with its `{{variables}}` filled, as the tab's connection fills them; the values it
   *  filled join the tab's secrets. Throws naming what could not be filled. */
  const fillMessage = async (id: number, texts: Record<string, string>): Promise<Record<string, string>> => {
    const f = tabs.find((t) => t.id === id)?.form;
    if (!f || !usesVars(Object.values(texts), f.vars)) return texts;
    const r = await resolve(texts, f.vars, activeEnv(envs));
    const sent = sentRef.current[id];
    if (sent) sent.secrets = [...new Set([...sent.secrets, ...r.secrets])];
    return r.rendered;
  };

  const sendMsg = async (id: number) => {
    const raw = outboxMap[id] ?? '';
    const ws = wsRefs.current.get(id);
    const f = tabs.find((t) => t.id === id)?.form;
    if (!f || !raw.trim() || ws?.readyState !== WebSocket.OPEN) return;
    let text: string;
    try {
      text = (await fillMessage(id, { message: raw })).message;
    } catch (e: any) {
      return flash(`Not sent: variables: ${e?.message ?? e}`);
    }
    if (f.msgEncoding === 'text') {
      ws.send(text);
      push(id, { dir: 'out', at: new Date().toISOString(), text });
    } else {
      const bytes = messageBytes(text, f.msgEncoding);
      if (typeof bytes === 'string') return flash(`Not sent: ${bytes}`);
      ws.send(bytes);
      push(id, { dir: 'out', at: new Date().toISOString(), text: `[binary ${bytes.length} bytes, ${f.msgEncoding}]\n${text}` });
    }
    setOutboxMap((m) => ({ ...m, [id]: '' }));
  };

  /** Why an event cannot be sent yet, or null when it can: shown next to the disabled button. */
  const emitBlock = (f: WsForm, isLive: boolean): string | null => {
    if (!isLive) return 'Connect first.';
    if (!f.sioEvent.trim()) return 'Enter an event name first.';
    const raw = f.sioPayload.trim();
    if (raw && !raw.includes('{{')) {
      try {
        JSON.parse(raw);
      } catch {
        return 'The payload is not valid JSON.';
      }
    }
    return null;
  };

  const emitEvent = async (id: number) => {
    const f = tabs.find((t) => t.id === id)?.form;
    const ws = wsRefs.current.get(id);
    if (!f || ws?.readyState !== WebSocket.OPEN || emitBlock(f, stateMap[id]?.s === 'live')) return;
    let event: string;
    let raw: string;
    try {
      ({ event, payload: raw } = await fillMessage(id, { event: f.sioEvent.trim(), payload: f.sioPayload.trim() }));
    } catch (e: any) {
      return flash(`Not sent: variables: ${e?.message ?? e}`);
    }
    let arg: unknown = {};
    try {
      if (raw) arg = JSON.parse(raw);
    } catch {
      return flash('Not sent: the payload is not valid JSON once its variables are filled.');
    }
    const body = JSON.stringify([event, arg]);
    // the namespace as connected: a field edited since does not move the open session
    const ns = nsPrefix(sentRef.current[id]?.form ?? f);
    const ackId = f.sioAck ? (ackSeq.current[id] = (ackSeq.current[id] ?? 0) + 1) : null;
    ws.send(`42${ns}${ackId ?? ''}${body}`);
    push(id, { dir: 'out', at: new Date().toISOString(), text: body, meta: ackId != null ? `asks for ack ${ackId}` : undefined });
  };

  const persistSaved = (next: { name: string; form: WsForm }[]) => {
    setSaved(next);
    try {
      localStorage.setItem(LS_SAVED, JSON.stringify(next));
    } catch {
      flash('Could not save: the browser storage is full');
    }
  };

  const [flashMsg, flash, flashBad] = useFlash();
  // a name the user was told already exists, in the tab they were told in; saving it again there
  // replaces that connection
  const [replacing, setReplacing] = useState<{ tab: number; name: string } | null>(null);

  // ── tabs ─────────────────────────────────────────────────────────────────
  const tabLabel = (t: WTab) => {
    const host = t.form.url.replace(/^(wss?|https?):\/\//, '').split(/[/?]/)[0] || t.form.mode;
    return `${t.ai ? 'AI · ' : ''}${host}`;
  };
  // the assistant's marks belong to the tab they were made in
  useFlagTabs(
    'WS/SSE',
    tabs.map((t) => ({ scope: tabScope(t), title: tabLabel(t) })),
    tabScope(active),
    (scope) => {
      const t = tabs.find((x) => tabScope(x) === scope);
      if (t) setActiveId(t.id);
    },
  );
  const addTab = () => {
    const id = Math.max(0, ...tabs.map((t) => t.id)) + 1;
    // the same connection: everything but what is typed to send
    const { sioEvent: _e, sioPayload: _p, ...conn } = active.form;
    const next = hydrate(conn);
    bases.current![id] = JSON.stringify(next);
    setTabs((ts) => [...ts, { id, form: next }]);
    setActiveId(id);
  };
  /**
   * A saved connection put in place (picked here or from ⌘K): in this tab while it is not
   * connected and holds nothing of its own, else in a new tab, so neither unsaved changes, a live
   * connection nor the assistant's prepared one are replaced.
   */
  const openSaved = (name: string) => {
    const s = saved.find((x) => x.name === name);
    if (!s) return;
    const next = hydrate(s.form);
    const connected = !editable;
    const changed = JSON.stringify(active.form) !== bases.current![active.id];
    let id = active.id;
    if (active.ai || connected || changed) {
      aiNextId.current = Math.max(aiNextId.current, ...tabs.map((t) => t.id)) + 1;
      id = aiNextId.current;
      setTabs((ts) => [...ts, { id, form: next }]);
      setActiveId(id);
      flash(
        active.ai
          ? "Opened in a new tab: this one holds the assistant's connection"
          : connected
            ? 'Opened in a new tab: this one is connected'
            : 'Opened in a new tab: this one has changes of its own',
      );
    } else setTabs((ts) => ts.map((t) => (t.id === id ? { id, form: next } : t)));
    bases.current![id] = JSON.stringify(next);
    linkSaved(id, name, next);
  };
  useEffect(() => onOpenItem('ws', openSaved));
  const aiNextId = useRef(0);
  // what the assistant prepares opens as a tab of its own, its first message ready to send
  useAiPrepare(
    'ws',
    (
      tag,
      d: Partial<Omit<WsForm, 'headers' | 'vars'>> & { headers?: Record<string, string>; message?: string | null; vars?: PreparedVars | null },
    ) => {
      const prepared = preparedVars(d.vars, envs);
      const form = hydrate({
        mode: d.mode ?? 'ws',
        url: d.url ?? '',
        headers: Object.entries(d.headers ?? {})
          .map(([k, v]) => `${k}: ${v}`)
          .join('\n'),
        ...(d.protocols ? { protocols: d.protocols } : {}),
        ...(d.sioPath ? { sioPath: d.sioPath } : {}),
        ...(d.sioNamespace ? { sioNamespace: d.sioNamespace } : {}),
        ...(d.sioQuery ? { sioQuery: d.sioQuery } : {}),
        ...(d.sioAuth ? { sioAuth: d.sioAuth } : {}),
        ...(d.sioEvent ? { sioEvent: d.sioEvent } : {}),
        ...(d.sioPayload ? { sioPayload: d.sioPayload } : {}),
        ...(d.sseMethod ? { sseMethod: d.sseMethod } : {}),
        ...(d.sseBody ? { sseBody: d.sseBody } : {}),
        vars: prepared.vars,
      });
      // Conduit's own note for a secret left empty, unless the assistant named that field itself
      const named = new Set((tag.needs ?? []).map((n) => n.field.trim().toLowerCase()));
      tag = { ...tag, needs: [...(tag.needs ?? []), ...prepared.needs.filter((n) => !named.has(n.field.trim().toLowerCase()))] };
      // ids come from a counter, not from the last render: two prepares in one moment get two tabs
      aiNextId.current = Math.max(aiNextId.current, ...tabs.map((t) => t.id)) + 1;
      const id = aiNextId.current;
      setTabs((ts) => [...ts, { id, form, ai: { ...tag, target: `${form.mode} ${form.url}` } }]);
      if (d.message) setOutboxMap((m) => ({ ...m, [id]: d.message! }));
      setActiveId(id);
      if (tag.needs?.length) addFlags('WS/SSE', tag.needs, tag.id);
    },
  );

  // an assistant's tab tells it how it stands as it changes: connected or not, and the latest
  // messages (every credential and secret value masked; the server masks saved secrets too)
  const reported = useRef<Record<number, string>>({});
  // the tab is no longer what the assistant prepared (pointed elsewhere, or closed): it is told, once
  const letGo = (tab: WTab, why: string) => {
    if (!tab.ai) return;
    reportAiResult(tab.ai, { state: 'closed', closed: why }, true);
    setTabs((ts) => ts.map((t) => (t.id === tab.id ? { ...t, ai: undefined } : t)));
  };
  const latest = useRef({ tabs, msgsMap, stateMap, envs });
  latest.current = { tabs, msgsMap, stateMap, envs };
  const reportTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const report = () => {
    reportTimer.current = null;
    const { tabs, msgsMap, stateMap, envs } = latest.current;
    for (const tab of tabs) {
      if (!tab.ai) continue;
      if (`${tab.form.mode} ${tab.form.url}` !== tab.ai.target) {
        letGo(tab, 'the user pointed the tab at another URL');
        continue;
      }
      const st = stateMap[tab.id];
      const msgs = msgsMap[tab.id]?.list ?? [];
      // nothing to say until the user connects: a read_result that waits keeps waiting
      if ((st?.s ?? 'idle') === 'idle' && !msgs.length) continue;
      const hidden = [
        ...aiSecrets({ env: activeEnv(envs), vars: tab.form.vars.vars, auth: tab.form.auth, filled: sentRef.current[tab.id]?.secrets ?? [] }),
        ...credentialValues(tab.form),
      ];
      // the latest messages whole, as many as fit: a message is never cut, since the server masks
      // saved secrets after this and half of one would not be recognised
      const messages = [];
      let room = MESSAGES_FOR_AI;
      for (const m of msgs.slice(0, 50)) {
        const text = maskSecrets(m.text, hidden);
        const one = { dir: m.dir, at: m.at, ...(m.channel ? { event: m.channel } : {}) };
        if (text.length > room) {
          messages.push({ ...one, text: null, size: text.length, left: 'too long to pass on' });
          break;
        }
        room -= text.length;
        messages.push({ ...one, text });
      }
      const snapshot = {
        state: st?.s ?? 'idle',
        ...(st?.msg ? { closed: st.msg } : {}),
        ...(st?.s === 'error' && st.outcome?.text ? { error: maskSecrets(st.outcome.text, hidden) } : {}),
        ...(msgsMap[tab.id]?.dropped ? { dropped: msgsMap[tab.id].dropped } : {}),
        messages: messages.reverse(),
      };
      const key = JSON.stringify(snapshot);
      if (reported.current[tab.id] === key) continue;
      reported.current[tab.id] = key;
      reportAiResult(tab.ai, snapshot, true);
    }
  };
  // at most every REPORT_MS: a stream faster than that still reports, rather than waiting for a
  // quiet moment that never comes
  useEffect(() => {
    if (!tabs.some((t) => t.ai)) return;
    reportTimer.current ??= setTimeout(report, REPORT_MS);
  }, [tabs, msgsMap, stateMap]);
  useEffect(() => () => {
    if (reportTimer.current) clearTimeout(reportTimer.current);
  }, []);

  const closeTab = (id: number) => {
    if (tabs.length === 1) return;
    const closing = tabs.find((t) => t.id === id);
    if (closing) letGo(closing, 'the user closed the tab');
    disconnect(id);
    const idx = tabs.findIndex((t) => t.id === id);
    const next = tabs.filter((t) => t.id !== id);
    setTabs(next);
    const drop = <T,>(m: Record<number, T>) => {
      const c = { ...m };
      delete c[id];
      return c;
    };
    setMsgsMap(drop);
    setStateMap(drop);
    setFilterMap(drop);
    setOutboxMap(drop);
    setPausedMap(drop);
    delete sentRef.current[id];
    delete bases.current![id];
    linkSaved(id, '');
    if (id === activeId) setActiveId(next[Math.max(0, idx - 1)].id);
  };

  const sse = form.mode === 'sse';
  const sio = form.mode === 'sio';
  const st = stateMap[active.id] ?? { s: 'idle' as const };
  const live = st.s === 'live';
  const connState = st.s;
  const editable = st.s === 'idle' || st.s === 'error';
  const feed = msgsMap[active.id] ?? NO_FEED;
  const msgs = feed.list;
  const paused = pausedMap[active.id];
  const onScreen = paused ?? msgs;
  // messages that came in while paused: those newer than the top of the paused list
  // past the cap, the paused top is gone from the list: more came in than are kept
  const newWhilePaused = paused ? msgs.filter((m) => m.id > (paused[0]?.id ?? -1)).length : 0;
  const newLabel = paused && paused.length && !msgs.some((m) => m.id === paused[0].id) ? `${newWhilePaused}+` : `${newWhilePaused}`;
  // while paused the screen keeps messages the feed may have dropped since: those are counted
  // apart, so "dropped" never names a message still shown
  const oldestKept = msgs.length ? msgs[msgs.length - 1].id : Infinity;
  const goneWhilePaused = paused ? paused.filter((m) => m.id < oldestKept).length : 0;
  const droppedBefore = feed.dropped - goneWhilePaused;
  const filter = filterMap[active.id] ?? '';
  const fq = filter.trim().toLowerCase();
  const shown = fq
    ? onScreen.filter((m) => `${m.channel ?? ''} ${m.meta ?? ''} ${m.text}`.toLowerCase().includes(fq))
    : onScreen;

  // one wording for connection state across every streaming panel
  const connText =
    connState === 'live'
      ? 'Connected'
      : connState === 'connecting'
        ? st.msg ?? 'Connecting…'
        : connState === 'error'
          ? 'Error'
          : 'Disconnected';
  const blocked = notReady(form);
  const emitWhy = sio ? emitBlock(form, live) : null;
  const outbox = outboxMap[active.id] ?? '';
  const outboxBad = !sse && !sio && form.msgEncoding !== 'text' && outbox.trim() && !outbox.includes('{{') ? messageBytes(outbox, form.msgEncoding) : null;
  // credential values: masked wherever a log or a copy leaves the app
  const secrets = useMemo(
    () => [...new Set([...(sentRef.current[active.id]?.secrets ?? []), ...credentialValues(form)])],
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [form, active.id, st],
  );
  // what the draft does not keep after a reload, said where the credentials are typed
  const stripped = useMemo(() => {
    const u = unsaved(form);
    return JSON.stringify([u.auth, u.headers, u.sioQuery, u.sioAuth]) !== JSON.stringify([form.auth, form.headers, form.sioQuery, form.sioAuth]);
  }, [form]);
  // the secret variables a prepared connection would send, named on its banner
  const aiSent = active.ai ? secretRefs(JSON.stringify({ ...form, vars: undefined }), activeEnv(envs), form.vars.vars, form.vars.computed) : [];

  const switchMode = (mode: WsForm['mode']) => {
    if (!editable) disconnect(active.id);
    setForm((f) => ({ ...f, mode, url: f.mode !== mode && isPlaceholderUrl(f.url) ? MODE_DEFAULT[mode] : f.url }));
  };

  const loadExample = (mode: 'ws' | 'sse') => {
    if (!editable) disconnect(active.id);
    setForm((f) => ({ ...f, mode, url: mode === 'sse' ? EXAMPLES.sse.url : EXAMPLES.ws.url, ...(mode === 'sse' ? { sseMethod: 'GET' } : {}) }));
  };

  const pillState = connState === 'live' ? 'live' : connState === 'connecting' ? 'connecting' : connState === 'error' ? 'error' : 'idle';
  const fid = (name: string) => `ws-${name}-${active.id}`;

  return (
    <div className="grpc-wrap">
      <ReqTabs
        tabs={tabs}
        activeId={activeId}
        ariaLabel="Connections"
        label={tabLabel}
        title={(t) => t.form.url}
        state={(t) => {
          const s = stateMap[t.id]?.s;
          return s === 'idle' ? undefined : s;
        }}
        onSelect={setActiveId}
        onClose={closeTab}
        onAdd={addTab}
        addTitle="New tab with the same connection"
      />

      <div className="layout" data-ai-scope={tabScope(active)}>
        <div className="left">
          <PanelHead
            title="WebSocket / SSE"
            badge={sse ? 'SSE' : sio ? 'Socket.IO' : 'WebSocket'}
            tagline="Open a WebSocket, Socket.IO or Server-Sent Events stream and watch messages arrive."
          />
          {active.ai && (
            <AiNote tag={active.ai}>
              Check it, then Connect{sse ? '' : ' and Send'}; the assistant reads the messages this tab gets.
              {aiSent.length > 0 && (
                <>
                  {' '}
                  It sends your secret {aiSent.length === 1 ? 'variable' : 'variables'} {aiSent.join(', ')} to{' '}
                  {form.url || 'the URL above'}: check the host first.
                </>
              )}
            </AiNote>
          )}
          <div className="seg" role="group" aria-label="Protocol">
            {(
              [
                ['ws', 'WebSocket'],
                ['sio', 'Socket.IO'],
                ['sse', 'SSE'],
              ] as const
            ).map(([m, label]) => (
              <button
                type="button"
                key={m}
                className={form.mode === m ? 'on' : ''}
                aria-pressed={form.mode === m}
                onClick={() => switchMode(m)}
              >
                {label}
              </button>
            ))}
          </div>

          <div className="saved-bar mt-3">
            <select
              value={picked}
              aria-label="Saved connections"
              title={editable ? undefined : 'Opens in a new tab: this one is connected with the form as it is'}
              onChange={(e) => {
                setReplacing(null);
                if (e.target.value) openSaved(e.target.value);
                else linkSaved(active.id, '');
              }}
            >
              <option value="">{saved.length ? 'Open a saved connection…' : 'No saved connections yet'}</option>
              {saved.map((s) => (
                <option key={s.name} value={s.name}>
                  {s.name}
                </option>
              ))}
            </select>
            <SaveAs
              key={`save-${active.id}-${picked}`}
              suggested={picked}
              canSave={() => (form.url.trim() ? null : 'Enter a URL first')}
              onSave={(name) => {
                // the connection this tab opened is saved over without asking; another one's name asks once more
                const confirmed = replacing?.tab === active.id && replacing.name === name;
                const there = saved.find((x) => x.name === name);
                if (there && !confirmed) {
                  if (name !== picked) {
                    setReplacing({ tab: active.id, name });
                    return { keepOpen: `"${name}" already exists. Press Save again to replace it.` };
                  }
                  if (JSON.stringify(hydrate(there.form)) !== linkedAs.current![active.id]) {
                    setReplacing({ tab: active.id, name });
                    return { keepOpen: `"${name}" was saved from another tab since this one opened it. Press Save again to replace it.` };
                  }
                }
                setReplacing(null);
                persistSaved([...saved.filter((s) => s.name !== name), { name, form }]);
                bases.current![active.id] = JSON.stringify(form);
                linkSaved(active.id, name, form);
                return `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            {picked && (
              <SaveAs
                key={`rename-${active.id}-${picked}`}
                label="Rename"
                placeholder="New name"
                suggested={picked}
                onSave={(name) => {
                  if (name === picked) return;
                  if (saved.some((x) => x.name === name)) return { keepOpen: `"${name}" already exists: choose another name.` };
                  persistSaved(saved.map((x) => (x.name === picked ? { ...x, name } : x)));
                  // every tab that opened it follows the new name
                  setSavedOf((m) => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, v === picked ? name : v])));
                  return `Renamed "${picked}" to "${name}"`;
                }}
                onMessage={flash}
              />
            )}
            <ConfirmButton
              action="delete"
              title="Delete the selected saved connection"
              disabled={!picked}
              onConfirm={() => {
                persistSaved(saved.filter((s) => s.name !== picked));
                flash(`Deleted "${picked}"`);
                setSavedOf((m) => Object.fromEntries(Object.entries(m).filter(([, v]) => v !== picked)));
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

          <Section title="Connection" actions={<ConnPill state={pillState} text={connText} />}>
            <div className="row row-tight">
              {sse && (
                <select
                  className="w-sm"
                  aria-label="Method"
                  value={form.sseMethod}
                  disabled={!editable}
                  onChange={(e) => set('sseMethod', e.target.value)}
                >
                  {SSE_METHODS.map((m) => (
                    <option key={m}>{m}</option>
                  ))}
                </select>
              )}
              <LongField
                url
                className="grow"
                value={form.url}
                spellCheck={false}
                aria-label="URL"
                placeholder={sse ? 'https://host/events' : sio ? 'http://host:3000' : 'wss://echo.websocket.org'}
                disabled={!editable}
                onChange={(v) => set('url', v)}
                onEnter={() => connect(active.id)}
              />
            </div>
            <div className="hint">
              {sse
                ? 'An http:// or https:// endpoint that streams text/event-stream. Enter connects.'
                : sio
                  ? 'The server root, e.g. http://localhost:3000. The handshake path below is added for you.'
                  : 'A ws:// or wss:// URL. Enter connects; fields lock while connected.'}
            </div>
            {connState === 'idle' && st.msg && <div className="hint">Last connection: {st.msg}</div>}
            {connState === 'error' && <OutcomeView o={st.outcome} secrets={secrets} />}
            {connState === 'error' && st.response?.body && (
              <>
                <div className="block-label">Body of the {st.response.status} answer</div>
                <pre className="feed-msg">{st.response.body}</pre>
              </>
            )}
            {connState === 'error' && st.response?.bodyError && (
              <div className="hint">The body of the answer could not be read: {st.response.bodyError}</div>
            )}
            {connState === 'live' && st.openLog && (
              <OutcomeView o={{ ok: true, text: 'Connected', ms: st.openLog.durationMs, log: st.openLog }} secrets={secrets} />
            )}

            {sse && sseSendsBody(form) && (
              <>
                <label htmlFor={fid('body')}>Body</label>
                <textarea
                  id={fid('body')}
                  rows={4}
                  value={form.sseBody}
                  spellCheck={false}
                  placeholder={'{"prompt":"Hello","stream":true}'}
                  disabled={!editable}
                  onChange={(e) => set('sseBody', e.target.value)}
                />
                <div className="hint">Sent once to open the stream; JSON goes as application/json unless a Content-Type header says otherwise.</div>
              </>
            )}

            {sio && (
              <>
                <div className="conn-row">
                  <div className="grow">
                    <label htmlFor={fid('path')}>Path</label>
                    <input id={fid('path')} value={form.sioPath} spellCheck={false} placeholder="/socket.io" disabled={!editable} onChange={(e) => set('sioPath', e.target.value)} />
                  </div>
                  <div className="grow">
                    <label htmlFor={fid('ns')}>Namespace</label>
                    <input id={fid('ns')} value={form.sioNamespace} spellCheck={false} placeholder="/" disabled={!editable} onChange={(e) => set('sioNamespace', e.target.value)} />
                  </div>
                  <div>
                    <label htmlFor={fid('eio')}>Engine.IO</label>
                    <select id={fid('eio')} value={form.sioVersion} disabled={!editable} onChange={(e) => set('sioVersion', e.target.value as WsForm['sioVersion'])}>
                      <option value="4">v4 (Socket.IO 3+)</option>
                      <option value="3">v3 (Socket.IO 2)</option>
                    </select>
                  </div>
                </div>
                <div className="hint">Where Socket.IO is mounted, the namespace to join (/ is the default), and the server's protocol version.</div>

                <label htmlFor={fid('query')}>Handshake query</label>
                <LongField url id={fid('query')} value={form.sioQuery} spellCheck={false} placeholder="token=abc&room=1" disabled={!editable} onChange={(v) => set('sioQuery', v)} />
                <div className="hint">Added to the handshake URL, for servers that read auth there.</div>

                <label htmlFor={fid('auth')}>Auth JSON</label>
                <LongField id={fid('auth')} value={form.sioAuth} spellCheck={false} placeholder={'{"token":"{{token}}"}'} disabled={!editable || form.sioVersion === '3'} onChange={(v) => set('sioAuth', v)} />
                <div className="hint">
                  {form.sioVersion === '3' ? 'Socket.IO 2 has no CONNECT auth: put the token in the Handshake query.' : 'Sent in the CONNECT packet, for servers that read auth there.'}
                </div>
              </>
            )}
          </Section>

          <RequestVarsBox
            panel="WS/SSE"
            key={active.id}
            value={form.vars}
            onChange={(v) => set('vars', v)}
            texts={[...Object.values(templatesOf(form)), outbox, form.sioEvent, form.sioPayload]}
            onMessage={flash}
            extract={false}
          />

          <AuthBox
            value={form.auth}
            onChange={(a) => set('auth', a)}
            note={
              stripped && !saved.some((x) => x.name === picked)
                ? 'Auth and credential values (headers, handshake query, auth JSON) are not kept in the draft after a reload; save the connection to keep them.'
                : undefined
            }
          />

          <Section title="Headers" hint={<>One <code>name: value</code> per line. Auth adds its own Authorization header.</>}>
            <textarea
              rows={3}
              value={form.headers}
              spellCheck={false}
              aria-label="Headers"
              placeholder="x-client: conduit"
              disabled={!editable}
              onChange={(e) => set('headers', e.target.value)}
            />
            {!sse && !sio && (
              <>
                <label htmlFor={fid('protocols')}>Subprotocols</label>
                <LongField id={fid('protocols')} value={form.protocols} spellCheck={false} placeholder="graphql-ws" disabled={!editable} onChange={(v) => set('protocols', v)} />
                <div className="hint">Optional, comma-separated.</div>
              </>
            )}
          </Section>

          <Section title="Options">
            <div className="inline">
              <label className="check" title={sse ? 'How long the server may take to answer, in milliseconds' : 'How long the WebSocket handshake may take, in milliseconds'}>
                Timeout
                <input
                  className="w-xs"
                  value={form.timeoutMs}
                  inputMode="numeric"
                  disabled={!editable}
                  onChange={(e) => set('timeoutMs', e.target.value)}
                />
                <span className="faint">ms</span>
              </label>
              {!sse && (
                <label className="check" title="Ping the server this often so an idle connection is not dropped by a proxy or load balancer; blank for none">
                  Keepalive
                  <input
                    className="w-xs"
                    value={form.pingSec}
                    inputMode="numeric"
                    placeholder="off"
                    disabled={!editable}
                    onChange={(e) => set('pingSec', e.target.value)}
                  />
                  <span className="faint">s</span>
                </label>
              )}
              {sse && (
                <label className="check" title="Open the stream again after it ends, sending the last event id as Last-Event-ID, as a browser's EventSource does">
                  <input type="checkbox" checked={form.sseReconnect} disabled={!editable} onChange={(e) => set('sseReconnect', e.target.checked)} />
                  Reconnect
                </label>
              )}
              <label className="check" title="Accept a self-signed or otherwise untrusted certificate (dev servers only)">
                <input type="checkbox" checked={form.insecure} disabled={!editable} onChange={(e) => set('insecure', e.target.checked)} />
                Skip certificate check
              </label>
            </div>
          </Section>

          {/* Connect sits where Send does in HTTP and gRPC: the bar at the foot of the form */}
          <div className="action-bar">
            {live ? (
              <button className="btn-secondary btn-on" onClick={() => disconnect(active.id)}>
                Disconnect
              </button>
            ) : connState === 'connecting' ? (
              <>
                <button className="btn-primary" disabled>
                  Connecting…
                </button>
                <button className="btn-secondary" title="Stop waiting for the server" onClick={() => disconnect(active.id)}>
                  Cancel
                </button>
              </>
            ) : (
              <button className="btn-primary" disabled={!!blocked} title={blocked ?? undefined} onClick={() => connect(active.id)}>
                Connect
              </button>
            )}
            {/* the fields to fill are listed once, at the top; here only once Connect has been pressed */}
            {guard.armed && guard.pending.length && editable ? (
              <span className="hint text-bad" role="status">
                Still to fill: {guard.pending.map((f) => f.field).join(', ')}. Press Connect again to connect anyway.
              </span>
            ) : blocked && editable ? (
              <span className={`hint ${/^((wss?|https?):\/\/)?$/i.test(form.url.trim()) ? '' : 'text-bad'}`}>{blocked}</span>
            ) : live ? (
              <span className="hint">Connected: fields stay locked until you disconnect.</span>
            ) : (
              <span className="hint">
                <kbd>Enter</kbd> in the URL also connects
              </span>
            )}
          </div>
        </div>

        <div className="right">
          {sse ? (
            <div className="hint m-0 mb-3">
              SSE is receive-only: connect on the left and events stream below, named events included, each with its{' '}
              <code>event</code>, <code>id</code> and <code>retry</code>.
            </div>
          ) : sio ? (
            <Section flush title="Send an event">
              <div className="row">
                <input
                  className="w-lg"
                  value={form.sioEvent}
                  spellCheck={false}
                  aria-label="Event name"
                  placeholder="chat:message"
                  onChange={(e) => set('sioEvent', e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) emitEvent(active.id);
                  }}
                />
                <span className="hint grow">The event name the server listens for.</span>
              </div>
              <textarea
                className="mt-2"
                rows={4}
                value={form.sioPayload}
                spellCheck={false}
                aria-label="Payload JSON"
                placeholder={'{"id":1}'}
                onChange={(e) => set('sioPayload', e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) emitEvent(active.id);
                }}
              />
              <div className="inline mt-2">
                <button className="btn-primary" disabled={!!emitWhy} onClick={() => emitEvent(active.id)}>
                  Send
                </button>
                <label className="check" title="Ask the server to acknowledge this event; its answer shows as an ack in Messages">
                  <input type="checkbox" checked={form.sioAck} onChange={(e) => set('sioAck', e.target.checked)} />
                  Ask for an ack
                </label>
                <span className="hint m-0">
                  {emitWhy ?? (
                    <>
                      JSON payload. <kbd>{MOD}↵</kbd> sends.
                    </>
                  )}
                </span>
              </div>
            </Section>
          ) : (
            <Section
              flush
              title="Send a message"
              actions={
                <div className="seg seg-sm" role="group" aria-label="Send as">
                  {(
                    [
                      ['text', 'Text'],
                      ['base64', 'Base64'],
                      ['hex', 'Hex'],
                    ] as const
                  ).map(([k, label]) => (
                    <button
                      type="button"
                      key={k}
                      className={form.msgEncoding === k ? 'on' : ''}
                      aria-pressed={form.msgEncoding === k}
                      title={k === 'text' ? 'Send a text frame' : `Send a binary frame of the bytes written in ${label.toLowerCase()}`}
                      onClick={() => set('msgEncoding', k)}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              }
            >
              <textarea
                rows={4}
                value={outbox}
                spellCheck={false}
                aria-label="Message"
                placeholder={!live ? 'Connect first' : form.msgEncoding === 'hex' ? '48 65 6c 6c 6f' : form.msgEncoding === 'base64' ? 'SGVsbG8=' : '{"type":"subscribe"}'}
                disabled={!live}
                onChange={(e) => setOutboxMap((m) => ({ ...m, [active.id]: e.target.value }))}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) sendMsg(active.id);
                }}
              />
              <div className="inline mt-2">
                <button className="btn-primary" disabled={!live || !outbox.trim() || typeof outboxBad === 'string'} onClick={() => sendMsg(active.id)}>
                  Send
                </button>
                <span className={`hint m-0 ${typeof outboxBad === 'string' ? 'text-bad' : ''}`}>
                  {!live ? (
                    'Connect first.'
                  ) : !outbox.trim() ? (
                    'Type a message first.'
                  ) : typeof outboxBad === 'string' ? (
                    outboxBad
                  ) : (
                    <>
                      {outboxBad ? `${outboxBad.length} bytes as a binary frame. ` : ''}
                      <kbd>{MOD}↵</kbd> sends.
                    </>
                  )}
                </span>
              </div>
            </Section>
          )}

          <Section title="Messages">
            {msgs.length > 0 && (
              <div className="feed-head mt-0">
                <span className="count">{fq ? `${shown.length} / ${onScreen.length}` : onScreen.length} messages</span>
                <input
                  className="grow"
                  placeholder="Filter messages"
                  aria-label="Filter messages"
                  value={filter}
                  spellCheck={false}
                  onChange={(e) => setFilterMap((m) => ({ ...m, [active.id]: e.target.value }))}
                />
                <button
                  className={`btn-ghost btn-sm ${paused ? 'btn-on' : ''}`}
                  aria-pressed={!!paused}
                  title={paused ? 'Show the messages that came in meanwhile, and keep the feed moving' : 'Hold the feed still to read it; messages keep arriving and are kept'}
                  onClick={() =>
                    setPausedMap((m) => {
                      const c = { ...m };
                      if (paused) delete c[active.id];
                      else c[active.id] = msgs;
                      return c;
                    })
                  }
                >
                  {paused ? `Resume${newWhilePaused ? ` (${newLabel} new)` : ''}` : 'Pause'}
                </button>
                <button
                  className="btn-ghost btn-sm"
                  title="Save every message in this feed, oldest first, as a JSON file"
                  onClick={() =>
                    downloadJson(form.mode, 'feed', {
                      url: maskUrl(maskSecrets(form.url, secrets)),
                      mode: form.mode,
                      exportedAt: new Date().toISOString(),
                      ...(feed.dropped ? { olderDropped: feed.dropped } : {}),
                      messages: [...msgs].reverse().map(({ dir, at, channel, meta, text }) => ({
                        dir,
                        at,
                        channel,
                        meta: meta && maskSecrets(meta, secrets),
                        text: maskSecrets(text, secrets),
                      })),
                    })
                  }
                >
                  Export JSON
                </button>
                <button
                  className="btn-ghost btn-sm"
                  title="Discard the messages received so far"
                  onClick={() => {
                    setMsgsMap((m) => ({ ...m, [active.id]: NO_FEED }));
                    setPausedMap((m) => {
                      const c = { ...m };
                      delete c[active.id];
                      return c;
                    });
                  }}
                >
                  Clear
                </button>
              </div>
            )}
            {droppedBefore > 0 && (
              <div className="hint mt-0">
                {droppedBefore} older {droppedBefore === 1 ? 'message was' : 'messages were'} dropped: a tab keeps the latest {MAX_MSGS}.
              </div>
            )}
            {goneWhilePaused > 0 && (
              <div className="hint mt-0 text-warn">
                {goneWhilePaused} of the messages held on screen {goneWhilePaused === 1 ? 'has' : 'have'} since left the feed, which keeps the
                latest {MAX_MSGS}: after Resume {goneWhilePaused === 1 ? 'it is' : 'they are'} gone.
              </div>
            )}
            {msgs.length === 0 && connState !== 'live' && (
              <Empty
                icon="⇅"
                title="No messages yet"
                hint={
                  sse ? (
                    <>
                      Enter a URL on the left and press <kbd>Connect</kbd>. To try it, <code>{EXAMPLES.sse.url}</code> streams
                      Wikipedia edits as they happen.
                    </>
                  ) : (
                    <>
                      Enter a URL on the left and press <kbd>Connect</kbd>. To try it, <code>wss://echo.websocket.org</code>{' '}
                      sends back whatever you send.
                    </>
                  )
                }
              >
                <button className="btn-secondary btn-sm" onClick={() => loadExample(sse ? 'sse' : 'ws')}>
                  {sse ? 'Use the Wikimedia stream' : 'Use the echo server'}
                </button>
              </Empty>
            )}
            {msgs.length === 0 && connState === 'live' && (
              <Empty
                icon="⇅"
                title="No messages yet"
                hint={
                  sse ? (
                    'Connected. Events pushed by the server will appear here.'
                  ) : (
                    <>
                      Connected. Messages from the server appear here; press <kbd>Send</kbd> above to check the round trip.
                    </>
                  )
                }
              />
            )}
            {msgs.length > 0 && (
              <div className="feed">
                {shown.map((m) => (
                  <FeedRow
                    key={m.id}
                    tone={`ws-${m.dir}`}
                    channel={m.channel ?? (m.dir === 'in' ? '↓ received' : m.dir === 'out' ? '↑ sent' : 'event')}
                    at={m.at}
                    text={m.text}
                    meta={m.meta}
                    pretty={m.dir !== 'sys'}
                    copy
                  />
                ))}
              </div>
            )}
          </Section>
        </div>
      </div>
    </div>
  );
}
