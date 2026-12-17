import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { SaveAs } from '../../components/SaveAs';
import { ConfirmButton } from '../../components/ConfirmButton';
import { BodyView, BodyViewSeg, bodyViews, parseBody, type BodyViewKind } from '../../components/BodyView';
import { streamCall, type LiveMessage } from './streamCall';
import { onOpenItem } from '../../lib/nav';
import { AttemptLogBar, CopyButton, OutcomeView, shareableLog, type Outcome } from '../../components/AttemptLog';
import AuthBox, { AUTH_DEFAULTS, authHeader, type AuthState } from '../../components/AuthBox';
import { rowKeyDown, rowTabIndex } from '../../lib/rowNav';
import { RequestVarsBox } from '../../components/RequestVarsBox';
import { callConnect } from './connectCall';
import { withoutSecretValues } from '../../components/VarList';
import { useFlash } from '../../hooks/useFlash';
import { Empty, LongField, PanelHead, ReqTabs, Section, SEND_KEY, persistLater } from '../../components/ui';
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
  resolve,
  usesVars,
  useEnvs,
  type RequestVars,
} from '../../lib/vars';
import type {
  AttemptError,
  CallRequest,
  CallResult,
  FieldDef,
  HistoryEntry,
  ProtoInfo,
  RpcDef,
} from '../../lib/types';
import { joinUrl } from '../../lib/url';
import { credentialValues, fmtBytes, isSensitiveHeader, MASK, maskDeep, maskHeaderValue, maskUrl, shellQuote } from '../../lib/share';
import { OPEN_GRPC_REQUEST } from '../../lib/nav';
import { authLineOverridden, badMetadataLines, grpcurlOf, hasMetadata, headersOf, portProblem, timeoutProblem } from './grpcForm';

const LS_FORM = 'grpcwebtester.form.v3';
const LS_HISTORY = 'grpcwebtester.history.v1';
const LS_BASES = 'grpcwebtester.bases.v1';
const LS_BODIES = 'conduit.grpc.bodies.v1';
const LS_PINS = 'conduit.grpc.pins.v1';
const LS_TABS = 'conduit.grpc.tabs.v1';
const LS_PREFIXES = 'conduit.grpc.prefixes.v1';
const LS_TARGETS = 'conduit.grpc.targets.v1';
const LS_REFL = 'conduit.grpc.reflect.v1';
const LS_SAVED = 'conduit.grpc.saved.v1';
const HISTORY_MAX = 30;
/** How many methods' bodies are remembered; the least recently edited go first. */
const BODIES_MAX = 200;

// gRPC status code → canonical name (grpc.io status codes)
const GRPC_STATUS: Record<string, string> = {
  '0': 'OK', '1': 'CANCELLED', '2': 'UNKNOWN', '3': 'INVALID_ARGUMENT',
  '4': 'DEADLINE_EXCEEDED', '5': 'NOT_FOUND', '6': 'ALREADY_EXISTS',
  '7': 'PERMISSION_DENIED', '8': 'RESOURCE_EXHAUSTED', '9': 'FAILED_PRECONDITION',
  '10': 'ABORTED', '11': 'OUT_OF_RANGE', '12': 'UNIMPLEMENTED', '13': 'INTERNAL',
  '14': 'UNAVAILABLE', '15': 'DATA_LOSS', '16': 'UNAUTHENTICATED',
};
const statusLabel = (code: string) =>
  code ? `${code}${GRPC_STATUS[code] ? ' ' + GRPC_STATUS[code] : ''}` : '';

interface FormState {
  root: string;
  proto: string;
  rpc: string;
  base: string;
  prefix: string;
  urlOverride: string;
  auth: AuthState;
  extraHeaders: string;
  body: string;
  /** gateway = gRPC-Web through the gateway; direct = native gRPC to host:port */
  transport: 'gateway' | 'direct';
  methodSource: 'proto' | 'reflection';
  targetHost: string;
  targetPort: string;
  plaintext: boolean;
  /** Direct + reflection: send as native gRPC, or as Connect (JSON over HTTP). */
  rpcProtocol: 'grpc' | 'connect';
  /** Gateway: each gRPC-Web message as binary proto, or as proto3 JSON. */
  webEncoding: 'proto' | 'json';
  /** `{{name}}` variables, computed values and response extraction for this request. */
  vars: RequestVars;
  /** How long to wait for the answer, in milliseconds, as typed. */
  timeoutMs: string;
  /** Direct over TLS: accept any certificate (a self-signed dev server). */
  skipVerify: boolean;
  /** Direct: the host name to ask the server for, when it is not the one dialled. */
  authority: string;
}

const DEFAULTS: FormState = {
  root: '',
  proto: '',
  rpc: '',
  base: '',
  prefix: '',
  urlOverride: '',
  auth: AUTH_DEFAULTS,
  extraHeaders: '',
  body: '',
  transport: 'gateway',
  // where a direct call's methods come from; a gateway always uses .proto files
  methodSource: 'reflection',
  targetHost: 'localhost',
  targetPort: '50051',
  plaintext: true,
  rpcProtocol: 'grpc',
  webEncoding: 'proto',
  vars: NO_REQUEST_VARS,
  timeoutMs: '15000',
  skipVerify: false,
  authority: '',
};

/** A kept form (a tab, a saved request, a history entry) merged into DEFAULTS, nested parts whole. */
function hydrate(saved: Partial<FormState>): FormState {
  return {
    ...DEFAULTS,
    ...saved,
    auth: { ...AUTH_DEFAULTS, ...(saved.auth ?? {}) },
    vars: { ...NO_REQUEST_VARS, ...(saved.vars ?? {}) },
    timeoutMs: saved.timeoutMs ?? DEFAULTS.timeoutMs,
  };
}

/** `form` as kept without the user saving it: no auth, no secret variable values. */
function unsaved(form: FormState): FormState {
  return { ...form, auth: AUTH_DEFAULTS, vars: { ...form.vars, vars: withoutSecretValues(form.vars.vars) } };
}

function hasAuth(a: AuthState): boolean {
  return !!(authHeader(a) || (a.type === 'oauth2' && (a.oauthClientId || a.oauthClientSecret)));
}

/**
 * The text fields a call will actually use that may hold `{{name}}` references, keyed by how
 * an error should name them: the gateway URL or the direct host and port, whichever the
 * transport uses, and only the active auth type's fields.
 */
function templatesOf(f: FormState, url: string): Record<string, string> {
  const t: Record<string, string> = { body: f.body, 'extra headers': f.extraHeaders };
  if (f.transport === 'gateway') t.URL = url;
  else {
    t.host = f.targetHost;
    t.port = f.targetPort;
  }
  if (f.auth.type === 'bearer' || f.auth.type === 'oauth2') t['auth token'] = f.auth.bearer;
  if (f.auth.type === 'basic') {
    t['auth user'] = f.auth.basicUser;
    t['auth password'] = f.auth.basicPass;
  }
  if (f.auth.type === 'raw') t['auth value'] = f.auth.raw;
  return t;
}

/**
 * The JSON Conduit's own server answered. Anything else (a crash page, a proxy) is named as an
 * error instead of failing to parse.
 */
async function readJson(r: Response): Promise<any> {
  const raw = await r.text();
  try {
    return JSON.parse(raw);
  } catch {
    const head = raw.trim().slice(0, 300);
    return {
      ok: false,
      error: `Conduit's server answered HTTP ${r.status}${r.statusText ? ` ${r.statusText}` : ''} with a body that is not JSON${head ? `:\n${head}` : ' (empty)'}`,
    };
  }
}

/** "package.Service/Method" as its service and method (the last `/` divides them). */
function splitRpc(rpc: string): [string, string] {
  const r = rpc.replace(/^\//, '');
  const i = r.lastIndexOf('/');
  return i < 0 ? [r, ''] : [r.slice(0, i), r.slice(i + 1)];
}

/** direct target as host:port — tolerates a pasted host:port in the Host field */
function buildTarget(host: string, port: string): string {
  let h = host.trim();
  let p = (port || '50051').trim();
  const m = h.match(/^(.+):(\d+)$/);
  if (m) {
    h = m[1];
    p = m[2];
  }
  return `${h}:${p}`;
}

const QUICK_HEADERS: Record<string, string> = {
  authorization: 'authorization: Bearer ',
  'x-request-id': 'x-request-id: ',
  'x-tenant-id': 'x-tenant-id: ',
  'accept-language': 'accept-language: en-US',
  'user-agent': 'user-agent: conduit',
  'x-api-key': 'x-api-key: ',
};

const SCALAR_DEFAULTS: Record<string, string> = {
  string: '""',
  bytes: '""',
  bool: 'false',
  double: '0',
  float: '0',
  int32: '0',
  int64: '0',
  uint32: '0',
  uint64: '0',
  sint32: '0',
  sint64: '0',
  fixed32: '0',
  fixed64: '0',
  sfixed32: '0',
  sfixed64: '0',
};

function load<T>(key: string, fallback: T): T {
  try {
    return { ...fallback, ...JSON.parse(localStorage.getItem(key) ?? 'null') };
  } catch {
    return fallback;
  }
}

function loadList<T>(key: string): T[] {
  try {
    const v = JSON.parse(localStorage.getItem(key) ?? '[]');
    return Array.isArray(v) ? v : [];
  } catch {
    return [];
  }
}

// ── Chrome-style request tabs: each holds an independent request form. The
// response follows the ACTIVE tab (kept per tab, in memory); history is global.
interface ReqTab {
  id: number;
  form: FormState;
  /** set when the AI assistant prepared this call; its result is reported back */
  ai?: AiTag;
}

interface ReflMethod {
  name: string;
  path: string;
  requestType: string;
  responseType: string;
  requestStream: boolean;
  responseStream: boolean;
  template: string;
}
interface ReflSvc {
  service: string;
  methods: ReflMethod[];
  error?: string;
}
interface ReflCache {
  services: ReflSvc[];
  target: string;
  at: string;
  stale?: boolean;
}

function loadRefl(): Record<number, ReflCache> {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_REFL) ?? '{}');
    if (!raw || typeof raw !== 'object') return {};
    const out: Record<number, ReflCache> = {};
    for (const [k, v] of Object.entries(raw as Record<string, ReflCache>))
      if (v && Array.isArray(v.services)) out[Number(k)] = { ...v, stale: true };
    return out;
  } catch {
    return {};
  }
}

function loadTabs(): { tabs: ReqTab[]; activeId: number } {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_TABS) ?? 'null');
    if (raw && Array.isArray(raw.tabs) && raw.tabs.length) {
      const tabs: ReqTab[] = raw.tabs.map((t: any, i: number) => {
        const form = hydrate(t.form ?? {});
        // migrate pre-split `target` ("host:port") into targetHost/targetPort
        if (t.form?.target && !t.form?.targetHost) {
          const m = String(t.form.target).match(/^(.+):(\d+)$/);
          form.targetHost = m ? m[1] : String(t.form.target);
          form.targetPort = m ? m[2] : '50051';
        }
        // migrate the pre-AuthBox flat `token` into auth.bearer
        if (t.form?.token && !t.form?.auth)
          form.auth = { ...AUTH_DEFAULTS, type: 'bearer', bearer: String(t.form.token) };
        return { id: typeof t.id === 'number' ? t.id : i + 1, form, ai: t.ai };
      });
      const activeId = tabs.some((t) => t.id === raw.activeId) ? raw.activeId : tabs[0].id;
      return { tabs, activeId };
    }
  } catch {
    /* fall through to migration */
  }
  // migrate the pre-tabs single form into tab 1
  return { tabs: [{ id: 1, form: hydrate(load(LS_FORM, DEFAULTS)) }], activeId: 1 };
}

export default function GrpcPanel() {
  // one-time init: load tabs, apply a share-link payload to the active tab
  const initRef = useRef<{ tabs: ReqTab[]; activeId: number } | null>(null);
  if (!initRef.current) {
    const loaded = loadTabs();
    const MIGR = 'conduit.grpc.hdrmigr.v1';
    if (!localStorage.getItem(MIGR)) {
      try {
        const legacy = JSON.parse(localStorage.getItem(LS_FORM) ?? '{}');
        const lines: string[] = [];
        if (legacy.platformId) lines.push(`platform-id: ${legacy.platformId}`);
        if (legacy.envTag) lines.push(`x-env-tag: ${legacy.envTag}`);
        if (lines.length)
          loaded.tabs = loaded.tabs.map((t) => ({
            ...t,
            form: {
              ...t.form,
              extraHeaders: t.form.extraHeaders
                ? `${t.form.extraHeaders.replace(/\n$/, '')}\n${lines.join('\n')}`
                : lines.join('\n'),
            },
          }));
      } catch {
        /* no legacy form — nothing to migrate */
      }
      localStorage.setItem(MIGR, '1');
    }
    initRef.current = loaded;
  }
  const [reqTabs, setReqTabs] = useState<ReqTab[]>(initRef.current.tabs);
  const [activeId, setActiveId] = useState<number>(initRef.current.activeId);
  // what the assistant prepared here, for the list of what waits for the user and its Not now
  useAiHeld(
    'grpc',
    reqTabs.map((t) => t.ai),
    (id) => setReqTabs((ts) => ts.map((t) => (t.ai?.id === id ? { ...t, ai: undefined } : t))),
    (id) => {
      const t = reqTabs.find((x) => x.ai?.id === id);
      if (t) setActiveId(t.id);
    },
  );
  const active = reqTabs.find((t) => t.id === activeId) ?? reqTabs[0];
  // the tabs as they are now, for an answer that arrives after a render
  const reqTabsNow = useRef(reqTabs);
  reqTabsNow.current = reqTabs;
  const form = active.form;

  const setActiveForm = (fn: (f: FormState) => FormState) =>
    setReqTabs((ts) => ts.map((t) => (t.id === active.id ? { ...t, form: fn(t.form) } : t)));

  // per-tab results & busy flags (in memory only — not persisted)
  const [resultsMap, setResultsMap] = useState<Record<number, CallResult | null>>({});
  const [busyMap, setBusyMap] = useState<Record<number, boolean>>({});
  const result = resultsMap[active.id] ?? null;
  const busy = !!busyMap[active.id];
  const setResultFor = (id: number, r: CallResult | null) =>
    setResultsMap((m) => ({ ...m, [id]: r }));
  // per-tab secret values the last send used, to mask them in the shown request headers
  const [secretsMap, setSecretsMap] = useState<Record<number, string[]>>({});
  const envs = useEnvs();

  const [protos, setProtos] = useState<string[]>([]);
  const [rootError, setRootError] = useState('');
  /** why the selected .proto could not be read, so Send can say why it is disabled */
  const [inspectErr, setInspectErr] = useState('');
  const [filter, setFilter] = useState('');
  const [info, setInfo] = useState<ProtoInfo | null>(null);
  const [histEntries, setHistEntries] = useState<HistoryEntry[]>(() =>
    loadList<HistoryEntry>(LS_HISTORY),
  );
  const [savedBases, setSavedBases] = useState<{ name: string; url: string }[]>(
    () => {
      // migrate old string[] shape → {name,url}[]
      const raw = loadList<unknown>(LS_BASES);
      return raw.map((b) =>
        typeof b === 'string' ? { name: b, url: b } : (b as { name: string; url: string }),
      );
    },
  );
  const [pickedEnv, setPickedEnv] = useState('');
  const [savedPrefixes, setSavedPrefixes] = useState<string[]>(() =>
    loadList<string>(LS_PREFIXES),
  );
  const [savedTargets, setSavedTargets] = useState<{ name: string; host: string; port: string }[]>(
    () => loadList<{ name: string; host: string; port: string }>(LS_TARGETS),
  );
  const [pickedTarget, setPickedTarget] = useState('');
  const [tab, setTab] = useState<'response' | 'history'>('response');
  const [methodFilter, setMethodFilter] = useState('');
  const [showHeaders, setShowHeaders] = useState(false);
  // Tree / Pretty / Raw as in the HTTP panel; the record (Log) is a view of its own
  const [respView, setRespView] = useState<BodyViewKind>('tree');
  const [logOpen, setLogOpen] = useState(false);
  const respViews = useMemo(() => {
    const decoded = result?.ok ? result.decoded : '';
    const msgs = decoded ? messagesOf(decoded) : [];
    return bodyViews(msgs.length > 0 && msgs.every((m) => m.parsed !== undefined), respView);
  }, [result, respView]);
  const [pins, setPins] = useState<HistoryEntry[]>(() => loadList<HistoryEntry>(LS_PINS));
  /** Saved calls: the whole form, auth included, kept because the user chose to save it. */
  const [saved, setSaved] = useState<{ name: string; form: FormState }[]>(() =>
    loadList<{ name: string; form: Partial<FormState> }>(LS_SAVED).map((x) => ({ name: x.name, form: hydrate(x.form ?? {}) })),
  );
  /** Which saved call each tab was opened from or saved as, for the auth note and Delete. */
  const [savedOf, setSavedOf] = useState<Record<number, string>>({});
  const pickedSaved = savedOf[active.id] ?? '';

  const [reflMap, setReflMap] = useState<Record<number, ReflCache>>(loadRefl);
  const reflEntry = reflMap[active.id];
  const reflSvcs = reflEntry?.services ?? null;
  const setReflFor = (tid: number, entry: ReflCache | null) =>
    setReflMap((m) => {
      const c = { ...m };
      if (entry) c[tid] = entry;
      else delete c[tid];
      return c;
    });
  const setReflSvcs = (v: null) => setReflFor(active.id, v);
  const [reflBusy, setReflBusy] = useState(false);
  /** why listing failed, with the attempt's detail and record when the call went out */
  const [reflErr, setReflErr] = useState<Outcome | null>(null);
  const [reflSvcSel, setReflSvcSel] = useState('');
  const [reflMethodSel, setReflMethodSel] = useState('');
  const [reflSvcFilter, setReflSvcFilter] = useState('');
  const [reflMethodFilter, setReflMethodFilter] = useState('');
  /** Show the .proto picker instead of the server's own list. */
  const useProtoInstead = () => {
    set('methodSource', 'proto');
    setReflSvcs(null);
    setReflErr(null);
    setReflSvcSel('');
    setReflMethodSel('');
  };

  const clearReflect = () => {
    setReflSvcs(null);
    setReflErr(null);
    setReflSvcSel('');
    setReflMethodSel('');
  };

  // per-method body memory: bodies keyed by "proto|Service/Method"
  const bodies = useRef<Record<string, string>>(
    (() => {
      // a corrupt or foreign value must not stop the panel from opening
      try {
        return JSON.parse(localStorage.getItem(LS_BODIES) ?? '{}');
      } catch {
        return {};
      }
    })(),
  );
  const firstBodyRun = useRef(true);
  const prevActiveId = useRef(activeId);
  const skipBodySwap = useRef(false);
  const bodyKey = `${form.proto}|${form.rpc}`;

  const set = <K extends keyof FormState>(k: K, v: FormState[K]) =>
    setActiveForm((f) => ({ ...f, [k]: v }));

  // ── tab operations ─────────────────────────────────────────────────────────
  const tabLabel = (t: ReqTab) =>
    `${t.ai ? 'AI · ' : ''}${t.form.rpc ? t.form.rpc.split('/')[1] || t.form.rpc : 'new'}`;

  const addTab = () => {
    const id = Math.max(...reqTabs.map((t) => t.id)) + 1;
    const f = active.form;
    const conn: Partial<FormState> = {
      root: f.root,
      proto: f.proto,
      base: f.base,
      prefix: f.prefix,
      transport: f.transport,
      methodSource: f.methodSource,
      targetHost: f.targetHost,
      targetPort: f.targetPort,
      plaintext: f.plaintext,
      rpcProtocol: f.rpcProtocol,
      webEncoding: f.webEncoding,
      skipVerify: f.skipVerify,
      authority: f.authority,
      timeoutMs: f.timeoutMs,
      // the connection's credentials and metadata go with it, as do its variables
      auth: f.auth,
      extraHeaders: f.extraHeaders,
      vars: f.vars,
    };
    setReqTabs((ts) => [...ts, { id, form: { ...DEFAULTS, ...conn } }]);
    if (reflEntry) setReflFor(id, reflEntry);
    setActiveId(id);
  };

  const closeTab = (id: number) => {
    if (reqTabs.length === 1) return;
    // a call in flight for a closed tab is not waited for, nor written to History, and the
    // messages its stream had brought go with the tab
    closedTabs.current.add(id);
    aborts.current[id]?.abort();
    delete liveRef.current[id];
    const idx = reqTabs.findIndex((t) => t.id === id);
    const next = reqTabs.filter((t) => t.id !== id);
    setReqTabs(next);
    setResultsMap((m) => {
      const c = { ...m };
      delete c[id];
      return c;
    });
    setSecretsMap((m) => {
      const c = { ...m };
      delete c[id];
      return c;
    });
    setReflFor(id, null);
    if (id === activeId) setActiveId(next[Math.max(0, idx - 1)].id);
  };


  const [toast, flash, toastBad] = useFlash();
  // a name the user was told already exists; saving it again replaces that call
  const [replacing, setReplacing] = useState('');

  // load protos whenever root changes (debounced)
  useEffect(() => {
    if (!form.root) return;
    const t = setTimeout(() => {
      fetch(`/api/grpc/protos?root=${encodeURIComponent(form.root)}`)
        .then(readJson)
        .then((d) => {
          if (d.error) {
            setRootError(d.error);
            setProtos([]);
            return;
          }
          setRootError('');
          setProtos(d.protos ?? []);
          if (d.protos.includes(form.proto)) return;
          // the assistant's choice is kept and named, not swapped for another file it did not pick
          if (active.ai) {
            if (form.proto) aiProblemOnce(active.ai, `${form.proto} is not in ${form.root}`);
          } else set('proto', d.protos[0] ?? '');
        })
        .catch((e) => setRootError(String(e?.message ?? e)));
    }, 400);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [form.root]);

  // inspect selected proto
  useEffect(() => {
    if (!form.proto || !form.root) return;
    setInfo(null);
    setInspectErr('');
    // a late answer for a file or tab left behind must not set this one's methods
    let stale = false;
    const tid = active.id;
    const tag = active.ai;
    fetch(
      `/api/grpc/inspect?root=${encodeURIComponent(form.root)}&proto=${encodeURIComponent(form.proto)}`,
    )
      .then(readJson)
      .then((d: ProtoInfo & { error?: string }) => {
        if (stale) return;
        if (d.error) return setInspectErr(d.error);
        setInfo(d);
        const all = d.services.flatMap((s) =>
          s.rpcs.map((r) => `${s.service}/${r.method}`),
        );
        // "package.Service/Method" names the same method as "Service/Method"
        const shortOf = (rpc: string) => (d.pkg && rpc.startsWith(`${d.pkg}.`) ? rpc.slice(d.pkg.length + 1) : '');
        // the assistant's method, not in the file: told here, outside the state update, which
        // React may run twice
        const now = reqTabsNow.current.find((t) => t.id === tid);
        if (tag && now?.form.rpc && !all.includes(now.form.rpc) && !all.includes(shortOf(now.form.rpc)))
          aiProblemOnce(tag, `${now.form.rpc} is not in ${now.form.proto}; it has ${all.slice(0, 20).join(', ') || 'no methods'}`);
        setReqTabs((ts) =>
          ts.map((t) => {
            if (t.id !== tid || all.includes(t.form.rpc)) return t;
            const short = shortOf(t.form.rpc);
            if (all.includes(short)) {
              // the same method, renamed: its body stays as it is
              skipBodySwap.current = true;
              return { ...t, form: { ...t.form, rpc: short } };
            }
            // the assistant's choice is kept and named above
            if (tag) return t;
            return { ...t, form: { ...t.form, rpc: all[0] ?? '' } };
          }),
        );
      })
      .catch((e) => !stale && setInspectErr(String(e?.message ?? e)));
    return () => {
      stale = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [form.proto, form.root, activeId]);

  useEffect(() => {
    // strip auth secrets from the persisted form — don't write tokens/passwords
    // to disk (saved prefixes/targets don't carry auth either).
    const slim = reqTabs.map((t) => ({ ...t, form: unsaved(t.form) }));
    persistLater(LS_TABS, () => JSON.stringify({ tabs: slim, activeId }));
  }, [reqTabs, activeId]);

  useEffect(() => {
    if (firstBodyRun.current) {
      firstBodyRun.current = false;
      prevActiveId.current = activeId;
      return;
    }
    if (prevActiveId.current !== activeId) {
      prevActiveId.current = activeId;
      return;
    }
    if (skipBodySwap.current) {
      skipBodySwap.current = false;
      return;
    }
    const kept = bodies.current[bodyKey];
    set('body', kept?.trim() ? kept : current ? templateFor(current.req, 0).join('\n') : '');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [form.proto, form.rpc, activeId]);

  useEffect(() => {
    persistLater(LS_REFL, () =>
      JSON.stringify(
        Object.fromEntries(
          Object.entries(reflMap)
            .filter(([id]) => reqTabs.some((t) => String(t.id) === id))
            .map(([id, v]) => [id, { services: v.services, target: v.target, at: v.at }]),
        ),
      ),
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reflMap]);

  useEffect(() => {
    const svcs = reflMap[activeId]?.services;
    if (!svcs) return;
    const [svc, method] = form.rpc.split('/');
    const hit = svcs.find((x) => x.service === svc);
    if (hit) {
      setReflSvcSel(svc);
      setReflMethodSel(hit.methods.some((m) => m.name === method) ? method : '');
    } else {
      setReflSvcSel(svcs.find((x) => x.methods.length)?.service ?? '');
      setReflMethodSel('');
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeId]);

  // persist the current body under its method key as it's edited
  useEffect(() => {
    if (!form.rpc) return;
    // re-inserted so the most recently edited come last, and the oldest past the cap go
    delete bodies.current[bodyKey];
    bodies.current[bodyKey] = form.body;
    const keys = Object.keys(bodies.current);
    for (const k of keys.slice(0, Math.max(0, keys.length - BODIES_MAX))) delete bodies.current[k];
    persistLater(LS_BODIES, () => JSON.stringify(bodies.current));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [form.body]);

  const filteredProtos = filter
    ? protos.filter((p) => p.toLowerCase().includes(filter.toLowerCase()))
    : protos;

  // filter narrows the list past the current selection → follow the list,
  // otherwise Service/Method silently keeps showing the previous proto.
  useEffect(() => {
    // a filter the user typed; the folder's own list is the scan's to follow
    if (filter && filteredProtos.length > 0 && !filteredProtos.includes(form.proto))
      set('proto', filteredProtos[0]);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [filter, protos]);

  const current: (RpcDef & { service: string }) | null = useMemo(() => {
    if (!info) return null;
    const [service, method] = form.rpc.split('/');
    const svc = info.services.find((s) => s.service === service);
    const rpc = svc?.rpcs.find((r) => r.method === method);
    return rpc ? { ...rpc, service: svc!.service } : null;
  }, [info, form.rpc]);

  const fq = (t: string) => (t.includes('.') ? t : `${info?.pkg}.${t}`);
  const short = (t: string) => t.split('.').pop() ?? t;
  // a compiled file names types in full (pkg.Outer.Inner); a plain reading by their last part
  const findMsg = (t: string) => info?.messages.find((m) => m.name === t) ?? info?.messages.find((m) => short(m.name) === short(t));
  const findEnum = (t: string) => info?.enums.find((e) => e.name === t) ?? info?.enums.find((e) => short(e.name) === short(t));

  const reqFields: FieldDef[] = useMemo(() => {
    if (!info || !current) return [];
    return findMsg(current.req)?.fields ?? [];
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [info, current]);

  // enum options for a field type (null if not an enum) — shown as a filling hint
  const enumValues = (type: string): string[] | null => findEnum(type)?.values ?? null;

  // #9 pinned requests (survive the 30-entry history cap)
  const pinKey = (e: HistoryEntry) => `${e.proto}|${e.rpc}|${e.url}|${e.body}`;
  const isPinned = (e: HistoryEntry) => pins.some((p) => pinKey(p) === pinKey(e));
  const togglePin = (e: HistoryEntry) => {
    const next = isPinned(e)
      ? pins.filter((p) => pinKey(p) !== pinKey(e))
      : [e, ...pins];
    setPins(next);
    localStorage.setItem(LS_PINS, JSON.stringify(next));
  };

  const autoUrl = current
    ? joinUrl(form.base, form.prefix, `${info!.pkg}.${current.service}`, current.method)
    : '';
  const url = form.urlOverride || autoUrl;

  // ------------------------------------------------------------- template --

  const templateFor = (typeName: string, depth: number): string[] => {
    if (!info) return [];
    const msg = findMsg(typeName);
    if (!msg) return [];
    const pad = '  '.repeat(depth);
    const lines: string[] = [];
    // only one field of a oneof may be set: the first is filled, the others named as choices
    const oneofs = new Set<string>();
    for (const f of msg.fields) {
      const note = [
        f.repeated ? 'repeated' : '',
        f.oneof ? `oneof ${f.oneof}` : '',
        f.type,
        f.comment,
      ]
        .filter(Boolean)
        .join(' · ');
      if (f.oneof) {
        if (oneofs.has(f.oneof)) {
          lines.push(`${pad}# or ${f.name}: ${f.type} (oneof ${f.oneof}: set only one)`);
          continue;
        }
        oneofs.add(f.oneof);
      }
      if (f.type in SCALAR_DEFAULTS) {
        lines.push(`${pad}${f.name}: ${SCALAR_DEFAULTS[f.type]}  # ${note}`);
      } else if (findEnum(f.type)) {
        const first = findEnum(f.type)!.values[0];
        lines.push(`${pad}${f.name}: ${first ?? '0'}  # enum · ${note}`);
      } else if (f.type.startsWith('map<')) {
        lines.push(`${pad}# ${f.name}: map ${f.type} — add entries as ${f.name} { key: ... value: ... }`);
      } else if (depth < 2 && findMsg(f.type)) {
        lines.push(`${pad}${f.name} {  # ${note}`);
        lines.push(...templateFor(f.type, depth + 1));
        lines.push(`${pad}}`);
      } else {
        lines.push(`${pad}# ${f.name}: ${f.type} (define manually)`);
      }
    }
    return lines;
  };

  const generateTemplate = () => {
    if (!current) return;
    set('body', templateFor(current.req, 0).join('\n'));
  };

  // --------------------------------------------------------------- export --

  const buildHeaders = (): Record<string, string> => headersOf(form);

  /**
   * The request as it will be sent: `{{variables}}` filled in, and the secret values used.
   * Throws naming what could not be filled; the caller then sends nothing.
   */
  const fillVars = async (f: FormState, fullUrl: string, signal?: AbortSignal) => {
    const templates = templatesOf(f, fullUrl);
    if (!usesVars(Object.values(templates), f.vars)) return { form: f, url: fullUrl, secrets: [] as string[] };
    const { rendered: r, secrets } = await resolve(templates, f.vars, activeEnv(envs), signal);
    const v = (key: string, fallback: string) => r[key] ?? fallback;
    const filled: FormState = {
      ...f,
      targetHost: v('host', f.targetHost),
      targetPort: v('port', f.targetPort),
      body: v('body', f.body),
      extraHeaders: v('extra headers', f.extraHeaders),
      auth: {
        ...f.auth,
        bearer: v('auth token', f.auth.bearer),
        basicUser: v('auth user', f.auth.basicUser),
        basicPass: v('auth password', f.auth.basicPass),
        raw: v('auth value', f.auth.raw),
      },
    };
    return { form: filled, url: v('URL', fullUrl), secrets };
  };

  /**
   * The direct target and headers with `{{variables}}` filled in, and the secret values used, for
   * the calls that do not go through `fillVars` (reflection, health). Throws naming what could
   * not be filled.
   */
  const directTarget = async () => {
    const filled = await fillVars({ ...form, transport: 'direct', body: '' }, '');
    return { target: buildTarget(filled.form.targetHost, filled.form.targetPort), headers: headersOf(filled.form), secrets: filled.secrets };
  };

  /**
   * Read the request's extract rules out of a successful call into `envName`, the environment
   * the call was sent with. `jsonBody` is false for protobuf text (the .proto pipeline).
   */
  const extractAfter = async (f: FormState, res: CallResult, envName: string, jsonBody: boolean): Promise<Extracted | undefined> => {
    if (!res.ok || !f.vars.extract.some((x) => x.name.trim() && x.path.trim())) return;
    // only a successful answer is read: an error must not overwrite a good value
    if (res.grpcStatus !== '0') {
      const error = `Nothing extracted: the call ended with grpc-status ${statusLabel(res.grpcStatus)}`;
      flash(error);
      return { error };
    }
    try {
      const saved = await extractInto(f.vars.extract, { body: res.decoded, headers: res.headers ?? {}, jsonBody }, envName);
      if (saved.names.length) flash(`Saved ${saved.names.join(', ')} to environment "${saved.env}"`);
      return saved;
    } catch (e: any) {
      const error = String(e?.message ?? e);
      flash(error);
      return { error };
    }
  };

  /** A shell script that makes this gateway call with protoc and curl; `{{variables}}` are left as written. */
  const curlScript = (reveal = false) => {
    if (!current) return '';
    const dir = form.proto.split('/').slice(0, -1).join('/');
    // every header line ends in `\`, and none is blank: an empty line would end the command there
    const hdrs = [
      ['content-type', 'application/grpc-web+proto'],
      ['x-grpc-web', '1'],
      ...Object.entries(buildHeaders()).filter(
        ([k, v]) => v && !['content-type', 'x-grpc-web'].includes(k.toLowerCase()),
      ),
    ]
      .map(([k, v]) => `  -H ${shellQuote(`${k}: ${reveal ? v : maskHeaderValue(k, v)}`)} \\`)
      .join('\n');
    const script = `# ${form.rpc} — generated by conduit
cd ${shellQuote(form.root)} && \\
printf '%s' ${shellQuote(form.body)} | protoc -I . -I ${shellQuote(dir)} --encode=${fq(current.req)} ${shellQuote(form.proto)} > /tmp/req.bin && \\
python3 -c "import struct;p=open('/tmp/req.bin','rb').read();open('/tmp/frame.bin','wb').write(b'\\x00'+struct.pack('>I',len(p))+p)" && \\
curl -s ${shellQuote(reveal ? url : maskUrl(url))} \\
${hdrs}
  --data-binary @/tmp/frame.bin -o /tmp/res.bin && \\
python3 -c "import struct;d=open('/tmp/res.bin','rb').read();open('/tmp/p.bin','wb').write(d[5:5+struct.unpack('>I',d[1:5])[0]])" && \\
protoc -I . -I ${shellQuote(dir)} --decode=${fq(current.res)} ${shellQuote(form.proto)} < /tmp/p.bin`;
    return script;
  };

  // ---------------------------------------------------------- saved bases --

  const persistBases = (next: { name: string; url: string }[]) => {
    setSavedBases(next);
    localStorage.setItem(LS_BASES, JSON.stringify(next));
  };


  const removeBase = (name: string) => {
    persistBases(savedBases.filter((b) => b.name !== name));
    if (pickedEnv === name) setPickedEnv('');
  };

  // saved route prefixes — short strings, the prefix itself is the name
  const persistPrefixes = (next: string[]) => {
    setSavedPrefixes(next);
    localStorage.setItem(LS_PREFIXES, JSON.stringify(next));
  };
  const savePrefix = () => {
    const p = form.prefix.trim();
    if (!p) return flash('Enter a route prefix first');
    if (savedPrefixes.includes(p)) return flash(`"${p}" is already saved`);
    persistPrefixes([...savedPrefixes, p].sort());
    flash(`Saved "${p}"`);
  };
  const removePrefix = (p: string) => persistPrefixes(savedPrefixes.filter((x) => x !== p));

  // saved direct targets (host + port, named)
  const persistTargets = (next: { name: string; host: string; port: string }[]) => {
    setSavedTargets(next);
    localStorage.setItem(LS_TARGETS, JSON.stringify(next));
  };
  const applyTarget = (name: string) => {
    setPickedTarget(name);
    const t = savedTargets.find((x) => x.name === name);
    if (t) {
      set('targetHost', t.host);
      set('targetPort', t.port);
    }
  };
  // a saved target opened from ⌘K: in this tab when it already calls directly, is idle and is the
  // user's; else a new direct tab gets it, so a gateway call set up here (or one on its way, or
  // the assistant's) is never switched to another transport under the user
  useEffect(() =>
    onOpenItem('grpc-target', (name) => {
      const t = savedTargets.find((x) => x.name === name);
      if (!t) return;
      if (form.transport === 'direct' && !busy && !active.ai) return applyTarget(name);
      aiNextId.current = Math.max(aiNextId.current, ...reqTabs.map((x) => x.id)) + 1;
      const id = aiNextId.current;
      const next = { ...DEFAULTS, root: form.root, proto: form.proto, transport: 'direct' as const, targetHost: t.host, targetPort: t.port };
      setReqTabs((ts) => [...ts, { id, form: next }]);
      setActiveId(id);
      setPickedTarget(name);
      flash(
        active.ai
          ? "Opened in a new tab: this one holds the assistant's call"
          : busy
            ? 'Opened in a new tab: this one has a call on its way'
            : 'Opened in a new tab: this one calls through a gateway',
      );
    }),
  );
  const deleteTarget = () => {
    persistTargets(savedTargets.filter((t) => t.name !== pickedTarget));
    setPickedTarget('');
  };

  // -------------------------------------------------------------- history --

  const pushHistory = (entry: HistoryEntry) => {
    setHistEntries((h) => {
      const next = [entry, ...h].slice(0, HISTORY_MAX);
      localStorage.setItem(LS_HISTORY, JSON.stringify(next));
      return next;
    });
  };

  /** A form put in place whole is the user's own: the tab is no longer the assistant's. */
  const replaceForm = (f: FormState) => setReqTabs((ts) => ts.map((t) => (t.id === active.id ? { id: t.id, form: f } : t)));

  /** An entry kept before History stored the whole form: what it has, on the current form. */
  const legacyForm = (e: HistoryEntry): FormState => {
    const direct = e.url.startsWith('grpc://');
    const m = e.url.slice('grpc://'.length).match(/^(.+):(\d+)$/);
    return {
      ...form,
      root: e.root,
      proto: e.proto,
      rpc: e.rpc,
      body: e.body,
      transport: direct ? 'direct' : 'gateway',
      ...(direct && m ? { targetHost: m[1], targetPort: m[2] } : {}),
      // the gateway's base and prefix were not kept then: the URL it went to is all there is
      urlOverride: direct ? '' : e.url,
    };
  };

  const restoreHistory = (e: HistoryEntry) => {
    const f = e.form ? hydrate(e.form as Partial<FormState>) : legacyForm(e);
    // Keep the historical body — suppress the method-change body swap. Only arm
    // the flag when the effect will actually fire (proto/rpc changing), else it
    // would go stale and swallow the NEXT legitimate method switch.
    if (f.proto !== form.proto || f.rpc !== form.rpc) skipBodySwap.current = true;
    // a request put back from history is the user's own: no longer the assistant's
    replaceForm(f);
    if (f.transport === 'direct' && f.methodSource === 'reflection') {
      // the reflected method Send calls is the one picked in the lists: pick the restored one
      const [svc, method] = splitRpc(f.rpc);
      const listed = reflSvcs?.some((x) => x.service === svc && x.methods.some((mm) => mm.name === method));
      setReflSvcSel(svc);
      setReflMethodSel(listed ? method : '');
      if (!listed) pendingPick.current[active.id] = [svc, method, f.body];
    }
    // show the stored response snapshot without re-sending
    if (e.response) {
      const r = e.response;
      const note = r.truncated ? '\n… (truncated in history)' : '';
      setResultFor(
        active.id,
        r.ok
          ? {
              ok: true,
              httpStatus: r.httpStatus ?? 0,
              grpcStatus: r.grpcStatus,
              grpcMessage: r.grpcMessage ?? '',
              decoded: r.text + note,
              frames: r.frames ?? 1,
              rawBytes: 0,
              durationMs: r.durationMs ?? 0,
            }
          : {
              ok: false,
              stage: 'gateway',
              httpStatus: r.httpStatus,
              error: r.text + note,
              durationMs: r.durationMs,
              detail: r.detail ?? undefined,
              log: r.log ?? undefined,
            },
      );
    }
    setTab('response');
  };

  // ------------------------------------------------------------ saved calls --

  const persistSaved = (next: { name: string; form: FormState }[]) => {
    setSaved(next);
    try {
      localStorage.setItem(LS_SAVED, JSON.stringify(next));
    } catch (e: any) {
      flash(`Could not keep the saved calls: ${e?.message ?? e}`);
    }
  };

  /** A saved call: into this tab when it is empty and the user's, else into a new tab. */
  const openSaved = (name: string) => {
    const x = saved.find((s) => s.name === name);
    if (!x) return;
    const blank = !form.rpc.trim() && !form.body.trim() && !active.ai;
    let tid = active.id;
    if (blank) {
      if (x.form.proto !== form.proto || x.form.rpc !== form.rpc) skipBodySwap.current = true;
      replaceForm(x.form);
    } else {
      tid = Math.max(...reqTabs.map((t) => t.id), aiNextId.current) + 1;
      aiNextId.current = tid;
      skipBodySwap.current = true;
      setReqTabs((ts) => [...ts, { id: tid, form: x.form }]);
      setActiveId(tid);
    }
    setSavedOf((m) => ({ ...m, [tid]: name }));
    if (x.form.transport === 'direct' && x.form.methodSource === 'reflection') {
      const [svc, method] = splitRpc(x.form.rpc);
      setReflSvcSel(svc);
      setReflMethodSel('');
      pendingPick.current[tid] = [svc, method, x.form.body];
    }
    setTab('response');
  };
  // a saved call opened from elsewhere (⌘K): as if picked here
  useEffect(() => {
    const on = (e: Event) => openSaved((e as CustomEvent<string>).detail);
    window.addEventListener(OPEN_GRPC_REQUEST, on);
    return () => window.removeEventListener(OPEN_GRPC_REQUEST, on);
  });

  // a header already there is not added twice: its line is shown instead
  const addQuickHeader = (name: string, v: string) => {
    if (hasMetadata(form.extraHeaders, name)) return flash(`${name} is already in Metadata: edit its line`);
    set('extraHeaders', form.extraHeaders ? `${form.extraHeaders.replace(/\n$/, '')}\n${v}` : v);
  };

  // ----------------------------------------------------------------- send --

  // history stores a bounded snapshot of the response for later review
  const RESP_SNAP_MAX = 20_000;
  // a server may echo what it was sent: the kept snapshot never carries a secret value
  const snapResponse = (res: CallResult, secrets: string[]): HistoryEntry['response'] => {
    const full = maskSecrets(res.ok ? res.decoded : res.error, secrets);
    return {
      ok: res.ok,
      text: full.slice(0, RESP_SNAP_MAX),
      truncated: full.length > RESP_SNAP_MAX,
      grpcStatus: res.ok ? res.grpcStatus : '',
      grpcMessage: res.ok ? res.grpcMessage : undefined,
      httpStatus: res.httpStatus,
      durationMs: res.durationMs,
      frames: res.ok ? res.frames : undefined,
      // a failure keeps why it failed and its record, masked, so a restored entry reads as it did
      ...(res.ok
        ? {}
        : {
            detail: res.detail ? (maskDeep(res.detail, secrets) as AttemptError) : undefined,
            log: res.log ? shareableLog(res.log, secrets) : undefined,
          }),
    };
  };

  const aborts = useRef<Record<number, AbortController>>({});
  /**
   * A server stream's messages so far, per tab, shown while the call is still out. Gathered here
   * as they come and drawn at most once a frame: a fast stream would otherwise copy the list and
   * redraw every message for each one that arrives.
   */
  const liveRef = useRef<Record<number, LiveMessage[]>>({});
  const [, setLiveTick] = useState(0);
  const liveFrame = useRef<number | null>(null);
  const liveTo = (tid: number) => (m: LiveMessage) => {
    if (closedTabs.current.has(tid)) return;
    (liveRef.current[tid] ??= []).push(m);
    liveFrame.current ??= requestAnimationFrame(() => {
      liveFrame.current = null;
      setLiveTick((t) => t + 1);
    });
  };
  useEffect(() => () => {
    if (liveFrame.current != null) cancelAnimationFrame(liveFrame.current);
  }, []);
  /** What a stream that failed or was cancelled had received by then, by its result: shown with
   *  the error rather than lost when the call ends. */
  const receivedOf = useRef(new WeakMap<CallResult, LiveMessage[]>());
  const keepReceived = (tid: number, r: CallResult) => {
    const got = liveRef.current[tid] ?? [];
    if (!r.ok && got.length) receivedOf.current.set(r, got);
    return r;
  };
  /**
   * What History and the masked views hide for a call: the secrets the request was sent with
   * (variables, the Auth box) and the values of its credential metadata (`x-api-key: …`), which a
   * server may echo back, as the HTTP panel hides them.
   */
  const hiddenFor = (f: FormState, filledForm: FormState, filled: string[]) => [
    ...aiSecrets({ env: activeEnv(envs), vars: f.vars.vars, auth: f.auth, filled }),
    ...credentialValues(headersOf(filledForm)),
  ];
  /** Tabs closed while a call was out: what comes back for them is dropped. */
  const closedTabs = useRef(new Set<number>());
  /**
   * Whether the call `ctl` belongs to was cancelled (Cancel, or its tab closed); if so the tab
   * says so. `finished`: the call is over, so its controller is let go.
   */
  const cancelled = (tid: number, ctl: AbortController, finished = true) => {
    if (finished && aborts.current[tid] === ctl) delete aborts.current[tid];
    if (!ctl.signal.aborted) return false;
    if (aborts.current[tid] === ctl) delete aborts.current[tid];
    if (!closedTabs.current.has(tid)) {
      setResultFor(tid, keepReceived(tid, { ok: false, stage: 'call', error: 'Cancelled: the response was not waited for.' }));
      setBusyMap((m) => ({ ...m, [tid]: false }));
    }
    return true;
  };

  /** Starts a call on tab `tid`: its controller exists before variables are filled, so Cancel works then too. */
  const begin = (tid: number) => {
    const ctl = new AbortController();
    aborts.current[tid] = ctl;
    // a new tab may take a closed one's number
    closedTabs.current.delete(tid);
    liveRef.current[tid] = [];
    setLiveTick((t) => t + 1);
    setBusyMap((m) => ({ ...m, [tid]: true }));
    setTab('response');
    return ctl;
  };

  /** Variables that could not be filled: nothing is sent; the assistant hears why, its tab kept. */
  const variablesFailed = (tid: number, ctl: AbortController, tag: AiTag | undefined, e: any) => {
    if (cancelled(tid, ctl)) return;
    const error = `variables: ${e?.message ?? e}`;
    setResultFor(tid, { ok: false, stage: 'encode', error });
    setBusyMap((m) => ({ ...m, [tid]: false }));
    if (tag) aiProblem(tag, error);
  };

  /** What a call goes out with besides its method: TLS choices for a direct call. */
  const tlsOf = (f: FormState) => (f.transport === 'direct' && !f.plaintext ? { skipVerify: f.skipVerify, authority: f.authority.trim() || undefined } : { authority: f.transport === 'direct' ? f.authority.trim() || undefined : undefined });

  /** A History entry for a call: the whole form as written, credentials and secret values left out. */
  const historyEntry = (f: FormState, rpc: string, gatewayUrl: string, res: CallResult, secrets: string[]): HistoryEntry => ({
    at: new Date().toISOString(),
    form: unsaved({ ...f, rpc }) as unknown as Record<string, unknown>,
    rpc,
    // as written, {{templates}} included: history never holds a filled-in secret
    url: f.transport === 'direct' ? `grpc://${buildTarget(f.targetHost, f.targetPort)}` : gatewayUrl,
    body: f.body,
    proto: f.proto,
    root: f.root,
    ok: res.ok && res.grpcStatus === '0',
    grpcStatus: res.ok ? res.grpcStatus : `ERR:${res.stage}`,
    httpStatus: res.httpStatus,
    durationMs: res.durationMs,
    response: snapResponse(res, secrets),
  });

  /** A Connect call (a JSON POST to /<service>/<method>); a protobuf-text body is turned into JSON first. */
  const connectCall = async (f: FormState, service: string, method: string, signal: AbortSignal, reqType?: string): Promise<CallResult> => {
    let body = f.body;
    if (reqType && body.trim() && !body.trim().startsWith('{')) {
      const j = await fetch('/api/grpc/json', {
        method: 'POST',
        signal,
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ root: f.root, proto: f.proto, type: reqType, body }),
      }).then(readJson);
      if (!j.ok) return { ok: false, stage: 'encode', error: j.error ?? 'the body could not be turned into JSON' };
      body = j.json;
    }
    const scheme = f.plaintext ? 'http' : 'https';
    return callConnect({
      base: `${scheme}://${buildTarget(f.targetHost, f.targetPort)}`,
      service,
      method,
      body,
      headers: headersOf(f),
      timeoutMs: Number(f.timeoutMs) || 15000,
      signal,
      insecure: !f.plaintext && f.skipVerify,
    });
  };

  const send = async () => {
    if (!current || !info || busyMap[active.id]) return; // no-op while in flight
    const tid = active.id; // pin the originating tab — user may switch mid-flight
    const sentForm = form;
    const sentEnv = envs.active; // extracted values go back to the environment that was used
    const tag = active.ai;
    const rpc = current;
    const pkg = info.pkg;
    const ctl = begin(tid);
    let filled: Awaited<ReturnType<typeof fillVars>>;
    try {
      filled = await fillVars(sentForm, url, ctl.signal);
    } catch (e: any) {
      return variablesFailed(tid, ctl, tag, e);
    }
    if (cancelled(tid, ctl, false)) return;
    setSecretsMap((m) => ({ ...m, [tid]: filled.secrets }));
    const direct = sentForm.transport === 'direct';
    let res: CallResult;
    if (direct && sentForm.rpcProtocol === 'connect') {
      try {
        res = await connectCall(filled.form, `${pkg}.${rpc.service}`, rpc.method, ctl.signal, fq(rpc.req));
      } catch (e) {
        res = { ok: false, stage: 'network', error: String(e) };
      }
    } else {
      const req: CallRequest = {
        url: filled.url,
        root: sentForm.root,
        proto: sentForm.proto,
        reqType: fq(rpc.req),
        resType: fq(rpc.res),
        textBody: filled.form.body,
        headers: headersOf(filled.form),
        timeoutMs: Number(sentForm.timeoutMs) || 15000,
        transport: sentForm.transport,
        target: buildTarget(filled.form.targetHost, filled.form.targetPort),
        plaintext: sentForm.plaintext,
        grpcPath: `/${pkg}.${rpc.service}/${rpc.method}`,
        encoding: direct ? undefined : sentForm.webEncoding,
        serverStream: direct && !!rpc.serverStream,
        ...tlsOf(sentForm),
      };
      try {
        // a server stream shows each message as it arrives; a unary call is one answer
        if (rpc.serverStream) res = await streamCall<CallResult>('/api/grpc/call', req, ctl.signal, liveTo(tid));
        else {
          const r = await fetch('/api/grpc/call', {
            method: 'POST',
            signal: ctl.signal,
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify(req),
          });
          res = (await readJson(r)) as CallResult;
        }
      } catch (e) {
        res = { ok: false, stage: 'network', error: String(e) };
      }
    }
    if (cancelled(tid, ctl)) return;
    setResultFor(tid, keepReceived(tid, res));
    // JSON comes back from Connect and from a gateway asked for JSON; protobuf text otherwise.
    // Extracted before the assistant is told, so the values are saved once it reads the result.
    const extracted = await extractAfter(sentForm, res, sentEnv, (direct && sentForm.rpcProtocol === 'connect') || (!direct && sentForm.webEncoding === 'json'));
    reportAi(tid, res, filled.secrets, extracted);
    pushHistory(historyEntry(sentForm, sentForm.rpc, url, res, hiddenFor(sentForm, filled.form, filled.secrets)));
    setBusyMap((m) => ({ ...m, [tid]: false }));
  };

  // ── reflection: list services/methods off the live server (direct mode) ──────
  const reflAbort = useRef<AbortController | null>(null);
  /** The secret values the last listing was sent with, masked out of its shown failure. */
  const [reflSecrets, setReflSecrets] = useState<string[]>([]);
  const runReflect = async (override?: { target: string; plaintext: boolean; pick?: [string, string, string]; tabId?: number }) => {
    const reflTab = override?.tabId ?? active.id;
    const f = form;
    setReflBusy(true);
    setReflErr(null);
    const ctl = new AbortController();
    reflAbort.current = ctl;
    let target: string;
    let headers: Record<string, string> = {};
    try {
      if (override) target = override.target;
      else {
        const d = await directTarget();
        ({ target, headers } = d);
        setReflSecrets(d.secrets);
      }
    } catch (e: any) {
      setReflErr({ ok: false, text: `variables: ${e?.message ?? e}` });
      setReflBusy(false);
      return;
    }
    try {
      const r = await fetch('/api/grpc/reflect', {
        method: 'POST',
        signal: ctl.signal,
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          target,
          plaintext: override ? override.plaintext : f.plaintext,
          // the request's metadata goes along: reflection is often behind the same auth
          headers,
          // a listing asks for many descriptors: never less time than a call gets
          timeoutMs: Math.max(20000, Number(f.timeoutMs) || 0),
          ...(override ? {} : tlsOf({ ...f, transport: 'direct' })),
        }),
      }).then(readJson);
      if (!r.ok) {
        // the record is kept: it says what was asked of which target, and what came back
        setReflErr({ ok: false, text: r.error || 'reflection failed', ms: r.durationMs, detail: r.detail, log: r.log });
        setReflFor(reflTab, null);
      } else {
        setReflFor(reflTab, { services: r.services, target, at: new Date().toISOString() });
        const pending = pendingPick.current[reflTab];
        delete pendingPick.current[reflTab];
        const [pSvcRaw, pMethod, pBody] = override?.pick ?? pending ?? [];
        // "Service/Method" names the same method as "package.Service/Method"
        const pSvc = r.services.some((s: ReflSvc) => s.service === pSvcRaw)
          ? pSvcRaw
          : r.services.find((s: ReflSvc) => pSvcRaw && s.service.endsWith(`.${pSvcRaw}`))?.service ?? pSvcRaw;
        const picked = r.services.find((s: ReflSvc) => s.service === pSvc && s.methods.some((m) => m.name === pMethod));
        const first = picked ?? r.services.find((s: ReflSvc) => s.methods.length);
        if (first) {
          setReflSvcSel(first.service);
          setReflMethodSel(picked ? pMethod! : '');
          if (picked) {
            skipBodySwap.current = true;
            const tid = reflTab;
            setReqTabs((ts) =>
              ts.map((t) => (t.id === tid ? { ...t, form: { ...t.form, rpc: `${pSvc}/${pMethod}`, body: pBody ?? '' } } : t)),
            );
          }
        }
        // the assistant hears at once when the method it named is not on the server
        const tag = reqTabs.find((t) => t.id === reflTab)?.ai;
        if (tag && pSvcRaw && !picked) aiProblem(tag, `${pSvcRaw}/${pMethod} is not among the server's methods`);
      }
    } catch (e: any) {
      setReflErr({ ok: false, text: ctl.signal.aborted ? 'Cancelled: the listing was not waited for.' : String(e?.message ?? e) });
    }
    if (reflAbort.current === ctl) reflAbort.current = null;
    setReflBusy(false);
  };

  // pick a reflected method → drop its template into the body for editing
  const pickReflMethod = (svc: string, methodName: string) => {
    setReflSvcSel(svc);
    setReflMethodSel(methodName);
    const m = reflSvcs?.find((s) => s.service === svc)?.methods.find((x) => x.name === methodName);
    if (!m) return;
    const rpc = `${svc}/${methodName}`;
    if (rpc !== form.rpc) skipBodySwap.current = true;
    const kept = bodies.current[`${form.proto}|${rpc}`];
    setActiveForm((f) => ({ ...f, rpc, body: kept?.trim() ? kept : m.template }));
  };

  const sendReflect = async () => {
    const svc = reflSvcs?.find((s) => s.service === reflSvcSel);
    const m = svc?.methods.find((x) => x.name === reflMethodSel);
    if (!m || busyMap[active.id]) return; // no-op while in flight
    const tid = active.id;
    const sentForm = form;
    const sentEnv = envs.active;
    const tag = active.ai;
    const service = reflSvcSel;
    const method = reflMethodSel;
    const ctl = begin(tid);
    let filled: Awaited<ReturnType<typeof fillVars>>;
    try {
      filled = await fillVars(sentForm, url, ctl.signal);
    } catch (e: any) {
      return variablesFailed(tid, ctl, tag, e);
    }
    if (cancelled(tid, ctl, false)) return;
    setSecretsMap((mm) => ({ ...mm, [tid]: filled.secrets }));
    let res: CallResult;
    if (sentForm.rpcProtocol === 'connect') {
      try {
        res = await connectCall(filled.form, service, method, ctl.signal);
      } catch (e) {
        res = { ok: false, stage: 'network', error: String(e) };
      }
    } else {
      try {
        const body = {
          target: buildTarget(filled.form.targetHost, filled.form.targetPort),
          plaintext: sentForm.plaintext,
          service,
          method,
          requestJson: filled.form.body,
          headers: headersOf(filled.form),
          timeoutMs: Number(sentForm.timeoutMs) || 15000,
          ...tlsOf(sentForm),
        };
        if (m.responseStream) res = await streamCall<CallResult>('/api/grpc/reflect/call', body, ctl.signal, liveTo(tid));
        else {
          const r = await fetch('/api/grpc/reflect/call', {
            method: 'POST',
            signal: ctl.signal,
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify(body),
          });
          res = (await readJson(r)) as CallResult;
        }
      } catch (e) {
        res = { ok: false, stage: 'network', error: String(e) };
      }
    }
    if (cancelled(tid, ctl)) return;
    setResultFor(tid, keepReceived(tid, res));
    const extracted = await extractAfter(sentForm, res, sentEnv, true);
    reportAi(tid, res, filled.secrets, extracted);
    pushHistory(historyEntry(sentForm, `${service}/${method}`, url, res, hiddenFor(sentForm, filled.form, filled.secrets)));
    setBusyMap((mm) => ({ ...mm, [tid]: false }));
  };

  // ------------------------------------------------------------------- UI --

  const source: 'proto' | 'reflection' =
    form.transport === 'gateway' ? 'proto' : form.methodSource;
  const reflecting = source === 'reflection';
  const reflStale =
    !!reflEntry && (reflEntry.stale || reflEntry.target !== buildTarget(form.targetHost, form.targetPort));

  const reflSvc = reflSvcs?.find((s) => s.service === reflSvcSel);
  const reflMethod = reflecting
    ? reflSvc?.methods.find((m) => m.name === reflMethodSel) ?? null
    : null;
  // what the picked method streams, from the server's list or the .proto
  const clientStreams = reflecting ? !!reflMethod?.requestStream : !!current?.clientStream;
  const serverStreams = reflecting ? !!reflMethod?.responseStream : !!current?.serverStream;
  const direct = form.transport === 'direct';
  const unsupported = !(reflecting ? reflMethod : current)
    ? ''
    : clientStreams
      ? 'Client and bidirectional streaming calls cannot be sent from here: pick a unary or server-streaming method.'
      : serverStreams && direct && form.rpcProtocol === 'connect'
        ? 'Server streaming needs the gRPC protocol, not Connect: switch Protocol to gRPC.'
        : '';
  // what the form itself lacks before anything can be sent, in the words the action bar shows
  const formProblem =
    timeoutProblem(form.timeoutMs) ||
    (direct
      ? !form.targetHost.trim()
        ? 'Enter a host first.'
        : portProblem(form.targetHost, form.targetPort)
      : !form.urlOverride.trim() && !form.base.trim()
        ? 'Enter a gateway base URL first.'
        : url && !/^https?:\/\/[^/\s]/i.test(url) && !/\{\{/.test(url)
          ? 'The gateway URL must start with http:// or https://.'
          : '');
  const canInvoke = (reflecting ? !!reflMethod : !!current) && !unsupported && !formProblem;
  const guard = useFlagGuard('gRPC', tabScope(active));
  // the assistant's marks belong to the tab they were made in
  useFlagTabs(
    'gRPC',
    reqTabs.map((t) => ({ scope: tabScope(t), title: tabLabel(t) })),
    tabScope(active),
    (scope) => {
      const t = reqTabs.find((x) => tabScope(x) === scope);
      if (t) setActiveId(t.id);
    },
  );
  const invoke = () => {
    if (busy || !canInvoke) return;
    // fields the assistant asked the user to fill, still empty: say so once before calling
    if (!guard.allow()) return;
    return reflecting ? sendReflect() : send();
  };

  const svcMatches = (reflSvcs ?? []).filter(
    (s) => s.service === reflSvcSel ||
      s.service.toLowerCase().includes(reflSvcFilter.trim().toLowerCase()),
  );
  const methodMatches = (reflSvc?.methods ?? []).filter(
    (m) => m.name === reflMethodSel ||
      m.name.toLowerCase().includes(reflMethodFilter.trim().toLowerCase()),
  );

  // the result of a call the AI assistant prepared, for it to read: secret values masked,
  // credential headers blanked
  const reportAi = (tid: number, res: CallResult, filled: string[], extracted?: Extracted) => {
    const tab = reqTabs.find((t) => t.id === tid);
    if (!tab?.ai) return;
    const tag = tab.ai;
    // the assistant reads the first call only: the tab is the user's from here
    setReqTabs((ts) => ts.map((t) => (t.id === tid ? { ...t, ai: undefined } : t)));
    const hidden = aiSecrets({ env: activeEnv(envs), vars: tab.form.vars.vars, auth: tab.form.auth, filled });
    if (!res.ok) {
      reportAiResult(tag, { sent: true, ok: false, stage: res.stage, httpStatus: res.httpStatus, error: maskSecrets(res.error, hidden) });
      return;
    }
    const body = aiBody(res.decoded, hidden);
    reportAiResult(tag, {
      sent: true,
      ok: true,
      grpcStatus: res.grpcStatus,
      grpcMessage: maskSecrets(res.grpcMessage, hidden),
      httpStatus: res.httpStatus,
      headers: aiHeaders(res.headers, hidden),
      trailers: aiHeaders(res.trailers, hidden),
      body: body.text,
      bodyCut: body.cut,
      durationMs: res.durationMs,
      ...(extracted ? { extracted: 'error' in extracted ? { error: maskSecrets(extracted.error, hidden) } : extracted } : {}),
    });
  };

  /** The service, method and body a tab picks once the user loads the server's methods: a prepared
   *  reflection call, or one put back from History or a saved call. */
  const pendingPick = useRef<Record<number, [string, string, string]>>({});
  /** Tells the assistant why the call it prepared cannot go as it was: its tab stays as it is. */
  const aiProblem = (tag: AiTag, error: string) => reportAiResult(tag, { sent: false, error }, true);
  // a problem with what the assistant prepared is told once, however often the effect that
  // finds it runs again (switching back to its tab reads the file again)
  const aiTold = useRef(new Set<string>());
  const aiProblemOnce = (tag: AiTag, error: string) => {
    const key = `${tag.id}\n${error}`;
    if (aiTold.current.has(key)) return;
    aiTold.current.add(key);
    aiProblem(tag, error);
  };
  const aiNextId = useRef(0);

  // a call the AI assistant prepared: always a new tab, marked, for the user to check and send
  useAiPrepare(
    'grpc',
    (
      tag,
      d: {
        source: 'reflection' | 'proto';
        transport: 'direct' | 'gateway';
        host?: string;
        port?: string;
        plaintext?: boolean | null;
        skipVerify?: boolean | null;
        authority?: string | null;
        base?: string;
        prefix?: string;
        root?: string;
        proto?: string;
        method: string;
        headers: Record<string, string>;
        body: string;
        protocol?: 'grpc' | 'connect' | null;
        encoding?: 'proto' | 'json' | null;
        timeoutMs?: number | null;
        vars?: PreparedVars | null;
      },
    ) => {
      const reflection = d.source === 'reflection';
      const prepared = preparedVars(d.vars, envs);
      // Conduit's own note for a secret left empty, unless the assistant named that field itself
      const named = new Set((tag.needs ?? []).map((n) => n.field.trim().toLowerCase()));
      tag = { ...tag, needs: [...(tag.needs ?? []), ...prepared.needs.filter((n) => !named.has(n.field.trim().toLowerCase()))] };
      const fields: FormState = {
        ...DEFAULTS,
        transport: reflection ? 'direct' : d.transport,
        methodSource: reflection ? 'reflection' : 'proto',
        targetHost: d.host ?? '',
        targetPort: d.port ?? '',
        // the panel's own default: a local server or a port-forward speaks plaintext
        plaintext: d.plaintext ?? true,
        skipVerify: !!d.skipVerify,
        authority: d.authority ?? '',
        ...(d.timeoutMs ? { timeoutMs: String(d.timeoutMs) } : {}),
        base: d.base ?? '',
        prefix: d.prefix ?? '',
        root: d.root ?? form.root,
        proto: d.proto ?? '',
        rpc: d.method,
        extraHeaders: Object.entries(d.headers ?? {})
          .map(([k, v]) => `${k}: ${v}`)
          .join('\n'),
        body: d.body ?? '',
        rpcProtocol: d.protocol ?? 'grpc',
        webEncoding: d.encoding ?? 'proto',
        vars: prepared.vars,
      };
      // ids come from a counter, not from the last render: two prepares in one moment get two tabs
      aiNextId.current = Math.max(aiNextId.current, ...reqTabs.map((t) => t.id)) + 1;
      const tabId = aiNextId.current;
      setReqTabs((ts) => [...ts, { id: tabId, form: fields, ai: tag }]);
      setActiveId(tabId);
      setTab('response');
      if (tag.needs?.length) addFlags('gRPC', tag.needs, tag.id);
      if (reflection) {
        // Nothing is contacted until the user loads the methods; then the prepared method and
        // body are picked from what the server lists.
        const [svc, method] = splitRpc(d.method);
        pendingPick.current[tabId] = [svc, method, fields.body];
      }
    },
  );

  const loadExample = (ex: typeof EXAMPLES.grpc) => {
    const fields: Partial<FormState> = {
      transport: 'direct',
      methodSource: 'reflection',
      targetHost: ex.host,
      targetPort: ex.port,
      plaintext: ex.plaintext,
      rpcProtocol: 'grpc',
    };
    let tabId = active.id;
    if (!form.rpc.trim() && !form.body.trim()) setActiveForm((f) => ({ ...f, ...fields }));
    else {
      tabId = Math.max(...reqTabs.map((t) => t.id)) + 1;
      setReqTabs((ts) => [...ts, { id: tabId, form: { ...DEFAULTS, ...fields } }]);
      setActiveId(tabId);
    }
    setTab('response');
    runReflect({
      target: buildTarget(ex.host, ex.port),
      plaintext: ex.plaintext,
      pick: ['addsvc.Add', 'Sum', '{\n  "a": 2,\n  "b": 3\n}'],
      tabId,
    });
  };
  useExample<typeof EXAMPLES.grpc>('grpc', loadExample);

  const statusOk = result?.ok && result.grpcStatus === '0';
  // a direct gRPC call as a grpcurl command (Connect is a plain JSON POST: not grpcurl's)
  const grpcurlMethod = !direct || form.rpcProtocol === 'connect' ? '' : reflecting ? (reflMethod ? `${reflSvcSel}/${reflMethodSel}` : '') : current && info ? `${info.pkg ? `${info.pkg}.` : ''}${current.service}/${current.method}` : '';
  const grpcurl = grpcurlMethod
    ? (reveal: boolean) =>
        grpcurlOf({
          target: buildTarget(form.targetHost, form.targetPort),
          plaintext: form.plaintext,
          skipVerify: form.skipVerify,
          authority: form.authority,
          method: grpcurlMethod,
          headers: headersOf(form),
          body: form.body,
          proto: reflecting ? undefined : { root: form.root, file: form.proto },
          timeoutMs: form.timeoutMs,
          reveal,
        })
    : null;
  // the secret variables a prepared call would send, named on its banner
  const aiSent = active.ai ? secretRefs(JSON.stringify({ ...form, vars: undefined }), activeEnv(envs), form.vars.vars, form.vars.computed) : [];

  // the active tab's stream so far (see liveTo)
  const liveNow = liveRef.current[active.id] ?? [];

  return (
    <div className="grpc-wrap">
      <ReqTabs
        tabs={reqTabs}
        activeId={activeId}
        ariaLabel="Request tabs"
        label={tabLabel}
        title={(t) => t.form.rpc || 'New request'}
        state={(t) => (busyMap[t.id] ? 'busy' : undefined)}
        onSelect={setActiveId}
        onClose={closeTab}
        onAdd={addTab}
        addTitle="New tab with the same connection, auth and metadata"
      />

      <div className="layout">
        <div className="left" data-ai-scope={tabScope(active)}>
          <PanelHead
            title="gRPC"
            badge={reflecting ? 'reflection' : 'proto files'}
            tagline="Call a method on a gRPC server directly, or through a gRPC-Web gateway."
          />
          {active.ai && (
            <AiNote tag={active.ai}>
              {reflecting ? 'Load the server\'s methods, check the call' : 'Check it'}, then Send; the assistant reads the response.
              {aiSent.length > 0 && (
                <>
                  {' '}
                  It sends your secret {aiSent.length === 1 ? 'variable' : 'variables'} {aiSent.join(', ')}: check the host
                  first.
                </>
              )}
            </AiNote>
          )}

          <div className="saved-bar">
            <select value={pickedSaved} aria-label="Saved requests" onChange={(e) => openSaved(e.target.value)}>
              <option value="">{saved.length ? 'Open a saved request…' : 'No saved requests yet'}</option>
              {saved.map((x) => (
                <option key={x.name} value={x.name}>
                  {x.name}
                </option>
              ))}
            </select>
            <SaveAs
              key={`save-${pickedSaved}`}
              suggested={pickedSaved}
              canSave={() => (form.rpc.trim() ? null : 'Pick a method first')}
              onSave={(name) => {
                // the call opened is saved over without asking; another one's name asks once more
                if (name !== pickedSaved && name !== replacing && saved.some((x) => x.name === name)) {
                  setReplacing(name);
                  return { keepOpen: `"${name}" already exists. Press Save again to replace it.` };
                }
                setReplacing('');
                // saved whole, auth included: saving is how a credential is kept past a reload
                persistSaved([...saved.filter((x) => x.name !== name), { name, form }]);
                setSavedOf((m) => ({ ...m, [active.id]: name }));
                return `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            {pickedSaved && (
              <SaveAs
                key={`rename-${pickedSaved}`}
                label="Rename"
                placeholder="New name"
                suggested={pickedSaved}
                onSave={(name) => {
                  if (name === pickedSaved) return;
                  if (saved.some((x) => x.name === name)) return { keepOpen: `"${name}" already exists: choose another name.` };
                  persistSaved(saved.map((x) => (x.name === pickedSaved ? { ...x, name } : x)));
                  setSavedOf((m) => Object.fromEntries(Object.entries(m).map(([k, v]) => [k, v === pickedSaved ? name : v])));
                  return `Renamed "${pickedSaved}" to "${name}"`;
                }}
                onMessage={flash}
              />
            )}
            <ConfirmButton
              action="delete"
              title={pickedSaved ? `Delete saved "${pickedSaved}"` : 'Open a saved request first'}
              disabled={!pickedSaved}
              onConfirm={() => {
                persistSaved(saved.filter((x) => x.name !== pickedSaved));
                flash(`Deleted "${pickedSaved}"`);
                setSavedOf((m) => Object.fromEntries(Object.entries(m).filter(([, v]) => v !== pickedSaved)));
              }}
            >
              Delete
            </ConfirmButton>
          </div>
          {toast && (
            <div className={`toast ${toastBad ? 'toast-bad' : ''}`} role={toastBad ? 'alert' : 'status'}>
              {toast}
            </div>
          )}

          <Section title="Connection">
            <div className="seg" role="group" aria-label="Send via">
              {(
                [
                  ['direct', 'Direct to host:port', 'Native gRPC (or Connect) straight to the server'],
                  ['gateway', 'Through a gateway', 'gRPC-Web through an HTTP gateway, like a browser frontend'],
                ] as const
              ).map(([t, label, title]) => (
                <button
                  type="button"
                  key={t}
                  className={form.transport === t ? 'on' : ''}
                  aria-pressed={form.transport === t}
                  title={title}
                  // a gateway always uses .proto files; going back to direct keeps the source chosen there
                  onClick={() => set('transport', t)}
                >
                  {label}
                </button>
              ))}
            </div>

            {form.transport === 'direct' && (
              <>
                <div className="saved-bar mt-3">
                  <select value={pickedTarget} aria-label="Saved targets" onChange={(e) => applyTarget(e.target.value)}>
                    <option value="">{savedTargets.length ? 'Open a saved target…' : 'No saved targets yet'}</option>
                    {savedTargets.map((t) => (
                      <option key={t.name} value={t.name}>
                        {t.name}
                      </option>
                    ))}
                  </select>
                  <SaveAs
                    canSave={() => (form.targetHost.trim() ? null : 'Enter a host first')}
                    onSave={(name) => {
                      persistTargets([
                        ...savedTargets.filter((t) => t.name !== name),
                        { name, host: form.targetHost.trim(), port: form.targetPort.trim() || '50051' },
                      ]);
                      setPickedTarget(name);
                      return `Saved "${name}"`;
                    }}
                    onMessage={flash}
                  />
                  <ConfirmButton
                    action="delete"
                    disabled={!pickedTarget}
                    title={pickedTarget ? `Delete saved target "${pickedTarget}"` : 'Pick a saved target first'}
                    onConfirm={deleteTarget}
                  >
                    Delete
                  </ConfirmButton>
                </div>
                <div className="conn-row">
                  <div className="grow">
                    <label>Host</label>
                    <LongField
                      value={form.targetHost}
                      aria-label="Host"
                      spellCheck={false}
                      placeholder="localhost"
                      onChange={(v) => set('targetHost', v)}
                    />
                  </div>
                  <div className="conn-sm">
                    <label htmlFor="grpc-port">Port</label>
                    <input
                      id="grpc-port"
                      value={form.targetPort}
                      aria-label="Port"
                      placeholder="50051"
                      inputMode="numeric"
                      aria-invalid={!!portProblem(form.targetHost, form.targetPort)}
                      onChange={(e) => set('targetPort', e.target.value)}
                    />
                  </div>
                  <label className="check" title="Plaintext means no TLS. Untick it for public TLS endpoints.">
                    <input type="checkbox" checked={form.plaintext} onChange={(e) => set('plaintext', e.target.checked)} />
                    Plaintext
                  </label>
                </div>
                {portProblem(form.targetHost, form.targetPort) ? (
                  <div className="hint text-bad">{portProblem(form.targetHost, form.targetPort)}.</div>
                ) : (
                  <div className="hint">
                    A local service or a kubectl port-forward. Plaintext means no TLS; untick it for public TLS endpoints.
                  </div>
                )}
                <div className="conn-row">
                  <div className="grow">
                    <label htmlFor="grpc-authority">Authority</label>
                    <LongField
                      id="grpc-authority"
                      value={form.authority}
                      aria-label="Authority"
                      spellCheck={false}
                      placeholder="same as host (optional)"
                      onChange={(v) => set('authority', v)}
                    />
                  </div>
                  {!form.plaintext && (
                    <label className="check" title="Accept any certificate: a self-signed or internal dev server. The connection is still encrypted.">
                      <input type="checkbox" checked={form.skipVerify} onChange={(e) => set('skipVerify', e.target.checked)} />
                      Skip certificate check
                    </label>
                  )}
                </div>
                <div className="hint">
                  Authority: the host name to ask for (<code>:authority</code>, the certificate&apos;s name) when it is not the one
                  dialled, as through a port-forward.
                </div>
                <div className="inline mt-3">
                  <span className="block-label m-0">Protocol</span>
                  <div className="seg seg-sm" role="group" aria-label="Protocol">
                    {(['grpc', 'connect'] as const).map((p) => (
                      <button
                        type="button"
                        key={p}
                        className={form.rpcProtocol === p ? 'on' : ''}
                        aria-pressed={form.rpcProtocol === p}
                        title={p === 'grpc' ? 'Native gRPC over HTTP/2' : 'Connect: a JSON POST to /<service>/<method>'}
                        onClick={() => set('rpcProtocol', p)}
                      >
                        {p === 'grpc' ? 'gRPC' : 'Connect'}
                      </button>
                    ))}
                  </div>
                  <span className="hint m-0">How the method is called.</span>
                </div>
                <HealthCheck
                  target={buildTarget(form.targetHost, form.targetPort)}
                  plaintext={form.plaintext}
                  tls={tlsOf(form)}
                  prepare={directTarget}
                />
              </>
            )}

            {form.transport === 'gateway' && (
              <>
                <label>Gateway base URL</label>
                <div className="saved-bar">
                  <select
                    value={pickedEnv}
                    aria-label="Saved gateways"
                    onChange={(e) => {
                      const name = e.target.value;
                      setPickedEnv(name);
                      const b = savedBases.find((x) => x.name === name);
                      if (b) {
                        set('base', b.url);
                        set('urlOverride', '');
                      }
                    }}
                  >
                    <option value="">{savedBases.length ? 'Open a saved gateway…' : 'No saved gateways yet'}</option>
                    {savedBases.map((b) => (
                      <option key={b.name} value={b.name}>
                        {b.name}
                      </option>
                    ))}
                  </select>
                  <SaveAs
                    canSave={() => (form.base.trim() ? null : 'Enter a base URL first')}
                    onSave={(name) => {
                      persistBases([
                        ...savedBases.filter((b) => b.name !== name),
                        { name, url: form.base.trim().replace(/\/$/, '') },
                      ]);
                      setPickedEnv(name);
                      return `Saved "${name}"`;
                    }}
                    onMessage={flash}
                  />
                  <ConfirmButton
                    action="delete"
                    disabled={!pickedEnv}
                    title={pickedEnv ? `Delete saved gateway "${pickedEnv}"` : 'Pick a saved gateway first'}
                    onConfirm={() => removeBase(pickedEnv)}
                  >
                    Delete
                  </ConfirmButton>
                </div>
                <LongField
                  url
                  className="mt-2"
                  value={form.base}
                  spellCheck={false}
                  aria-label="Gateway base URL"
                  placeholder="https://gateway.example.com"
                  onChange={(v) => {
                    set('base', v);
                    set('urlOverride', '');
                  }}
                />

                <label>Route prefix</label>
                <div className="row row-tight">
                  <LongField
                    url
                    className="grow"
                    suggestions={savedPrefixes}
                    value={form.prefix}
                    spellCheck={false}
                    aria-label="Route prefix"
                    placeholder="/myservice"
                    onChange={(v) => {
                      set('prefix', v);
                      set('urlOverride', '');
                    }}
                  />
                  {/* one action at a time: save a new prefix, or delete the saved one shown */}
                  {savedPrefixes.includes(form.prefix.trim()) ? (
                    <ConfirmButton
                      action="delete"
                      className="btn-ghost btn-danger"
                      title={`Delete the saved prefix "${form.prefix.trim()}"`}
                      onConfirm={() => removePrefix(form.prefix.trim())}
                    >
                      Delete
                    </ConfirmButton>
                  ) : (
                    <button className="btn-ghost" disabled={!form.prefix.trim()} title="Keep this prefix in the list to pick from" onClick={savePrefix}>
                      Save
                    </button>
                  )}
                </div>
                <div className="hint">
                  The gateway path inserted before /package.Service/Method.{savedPrefixes.length > 0 && ' Saved ones are offered as you type.'}
                </div>

                <div className="inline mt-3">
                  <span className="block-label m-0">Encoding</span>
                  <div className="seg seg-sm" role="group" aria-label="Encoding">
                    {(['proto', 'json'] as const).map((e) => (
                      <button
                        type="button"
                        key={e}
                        className={form.webEncoding === e ? 'on' : ''}
                        aria-pressed={form.webEncoding === e}
                        title={
                          e === 'proto'
                            ? 'Binary protobuf messages (application/grpc-web+proto)'
                            : 'Proto3 JSON messages (application/grpc-web+json), as JSON gRPC-Web clients send'
                        }
                        onClick={() => set('webEncoding', e)}
                      >
                        {e === 'proto' ? 'Proto' : 'JSON'}
                      </button>
                    ))}
                  </div>
                  <span className="hint m-0">
                    {form.webEncoding === 'json'
                      ? 'Write the body as JSON or proto text; it is sent as JSON.'
                      : 'How each message is written on the wire.'}
                  </span>
                </div>
              </>
            )}
          </Section>

          <Section
            title="Method"
            actions={
              form.transport === 'direct' &&
              (reflecting ? (
                <button className="btn-ghost btn-sm" onClick={useProtoInstead} title="Pick the method from local .proto files">
                  Use .proto files
                </button>
              ) : (
                <button
                  className="btn-ghost btn-sm"
                  onClick={() => {
                    set('methodSource', 'reflection');
                    // the listed method Send calls follows the form's own
                    const [svc, method] = splitRpc(form.rpc);
                    const listed = reflSvcs?.find((x) => x.service === svc);
                    if (listed) {
                      setReflSvcSel(svc);
                      setReflMethodSel(listed.methods.some((m) => m.name === method) ? method : '');
                    }
                  }}
                  title="Ask the server for its services instead"
                >
                  Use server reflection
                </button>
              ))
            }
          >
            {reflecting && !(reflSvcs && reflSvcs.length > 0) && (
              <>
                <div className="row">
                  {reflBusy ? (
                    <button className="btn-secondary" title="Stop waiting for the server's list" onClick={() => reflAbort.current?.abort()}>
                      Cancel
                    </button>
                  ) : (
                    <button className="btn-secondary" disabled={!form.targetHost.trim() || !!portProblem(form.targetHost, form.targetPort)} onClick={() => runReflect()}>
                      Reflect services
                    </button>
                  )}
                  <span className="hint grow">
                    {reflBusy ? 'Reflecting…' : "Lists the server's services and methods. Needs gRPC reflection enabled."}
                  </span>
                </div>
                <OutcomeView o={reflErr} secrets={reflSecrets} />
                {reflSvcs && reflSvcs.length === 0 && (
                  <div className="hint">The server exposes no services through reflection. Use .proto files instead.</div>
                )}
              </>
            )}
            {reflecting && reflSvcs && reflSvcs.length > 0 && reflErr && <OutcomeView o={reflErr} secrets={reflSecrets} />}
            {reflecting && reflSvcs && reflSvcs.length > 0 && (
              <div className="refl-box">
                <div className="refl-head">
                  <span className="hint m-0">
                    {reflSvcs.length} service{reflSvcs.length === 1 ? '' : 's'}
                    {reflStale && reflEntry && (
                      <span className="text-warn" title={`Listed ${new Date(reflEntry.at).toLocaleString()} from ${reflEntry.target}`}>
                        {' '}· saved list, may be stale
                      </span>
                    )}
                  </span>
                  <span className="spacer" />
                  {reflBusy ? (
                    <button className="btn-ghost btn-sm" title="Stop waiting for the server's list" onClick={() => reflAbort.current?.abort()}>
                      Cancel refresh
                    </button>
                  ) : (
                    <button className="btn-ghost btn-sm" onClick={() => runReflect()}>
                      Refresh
                    </button>
                  )}
                  <button className="btn-ghost btn-sm" onClick={clearReflect}>
                    Clear
                  </button>
                </div>
                <label>
                  Service <span className="count">({svcMatches.length}/{reflSvcs.length})</span>
                </label>
                <div className="filter-select">
                  <input
                    placeholder="Filter"
                    aria-label="Filter services"
                    value={reflSvcFilter}
                    spellCheck={false}
                    onChange={(e) => setReflSvcFilter(e.target.value)}
                  />
                  <select
                    value={reflSvcSel}
                    aria-label="Service"
                    onChange={(e) => {
                      setReflSvcSel(e.target.value);
                      setReflMethodSel('');
                      setReflMethodFilter('');
                    }}
                  >
                    {svcMatches.map((s) => (
                      <option key={s.service} value={s.service}>
                        {s.service}
                        {s.error ? ' (error)' : ''}
                      </option>
                    ))}
                  </select>
                </div>
                {reflSvc?.error && (
                  <div className="error break">Its methods could not be read: {reflSvc.error}</div>
                )}
                <label>
                  Method <span className="count">({methodMatches.length}/{reflSvc?.methods.length ?? 0})</span>
                </label>
                <div className="filter-select">
                  <input
                    placeholder="Filter"
                    aria-label="Filter methods"
                    value={reflMethodFilter}
                    spellCheck={false}
                    onChange={(e) => setReflMethodFilter(e.target.value)}
                  />
                  <select
                    value={reflMethodSel}
                    aria-label="Method"
                    onChange={(e) => pickReflMethod(reflSvcSel, e.target.value)}
                  >
                    <option value="">Pick a method…</option>
                    {methodMatches.map((m) => (
                      <option key={m.name} value={m.name}>
                        {m.name}
                        {m.requestStream || m.responseStream ? ' (stream)' : ''}
                      </option>
                    ))}
                  </select>
                </div>
                {reflMethod && (
                  <div className="hint break">
                    {reflMethod.requestType} → {reflMethod.responseType}. A request template is in the body below.
                  </div>
                )}
              </div>
            )}

            {!reflecting && (
              <>
                <label className="field-first">Proto folder</label>
                <LongField
                  aria-label="Proto folder"
                  value={form.root}
                  spellCheck={false}
                  placeholder="~/code/my-protos"
                  onChange={(v) => set('root', v)}
                />
                <div className="hint">Folder scanned for .proto files. A full path, or one starting with ~.</div>
                {rootError && <div className="error break">{rootError}</div>}

                <label>
                  Proto file <span className="count">({filteredProtos.length}/{protos.length})</span>
                </label>
                <div className="filter-select">
                  <input placeholder="Filter" aria-label="Filter proto files" value={filter} onChange={(e) => setFilter(e.target.value)} />
                  <select value={form.proto} aria-label="Proto file" onChange={(e) => set('proto', e.target.value)}>
                    {/* a file named (by the assistant, a saved call) that the folder does not have stays shown */}
                    {form.proto && !filteredProtos.includes(form.proto) && (
                      <option value={form.proto}>
                        {form.proto}
                        {protos.length && !protos.includes(form.proto) ? ' (not in this folder)' : ''}
                      </option>
                    )}
                    {filteredProtos.map((p) => (
                      <option key={p}>{p}</option>
                    ))}
                  </select>
                </div>
                {inspectErr && <div className="error break">Could not read {form.proto}: {inspectErr}</div>}
                {info?.warning && <div className="hint text-warn break">{info.warning}</div>}

                <label>Service / method</label>
                <div className="filter-select">
                  <input
                    placeholder="Filter"
                    aria-label="Filter methods"
                    value={methodFilter}
                    onChange={(e) => setMethodFilter(e.target.value)}
                  />
                  <select
                    value={form.rpc}
                    aria-label="Service and method"
                    onChange={(e) => {
                      set('rpc', e.target.value);
                      set('urlOverride', '');
                    }}
                  >
                    {/* the method Send calls is always the one shown: kept when the filter hides it, named when the file lacks it */}
                    {form.rpc && !current && (
                      <option value={form.rpc}>
                        {form.rpc}
                        {info ? ' (not in this file)' : ''}
                      </option>
                    )}
                    {info?.services.flatMap((s) =>
                      s.rpcs
                        .filter((r) => {
                          const v = `${s.service}/${r.method}`;
                          return v === form.rpc || !methodFilter || v.toLowerCase().includes(methodFilter.toLowerCase());
                        })
                        .map((r) => {
                          const v = `${s.service}/${r.method}`;
                          return (
                            <option key={v} value={v}>
                              {v}
                              {r.clientStream ? ' (client stream)' : r.serverStream ? ' (stream)' : ''}
                            </option>
                          );
                        }),
                    )}
                  </select>
                </div>
                {current && (
                  <div className="hint break">
                    {current.req} → {current.serverStream ? 'stream of ' : ''}
                    {current.res}
                    {current.serverStream ? '. Every message is read until the stream ends or the timeout.' : ''}
                  </div>
                )}
              </>
            )}
            {form.transport === 'gateway' && (
              <>
                <label>Full URL</label>
                <LongField url aria-label="Full URL" value={url} spellCheck={false} onChange={(v) => set('urlOverride', v)} />
                <div className="hint">Built from base URL + prefix + method. Edit it to override.</div>
              </>
            )}
          </Section>

          <RequestVarsBox
            panel="gRPC"
            key={active.id}
            value={form.vars}
            onChange={(v) => set('vars', v)}
            texts={Object.values(templatesOf(form, url))}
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

          <Section title="Metadata" hint={<>Extra headers, one <code>name: value</code> per line. Auth adds its own authorization.</>}>
            <textarea
              rows={3}
              value={form.extraHeaders}
              placeholder="x-request-id: 123"
              spellCheck={false}
              aria-label="Metadata"
              onChange={(e) => set('extraHeaders', e.target.value)}
            />
            {badMetadataLines(form.extraHeaders).length > 0 && (
              <div className="hint text-bad" role="alert">
                Not sent:{' '}
                {badMetadataLines(form.extraHeaders)
                  .map((b) => `line ${b.line} (${b.why})`)
                  .join(', ')}
                .
              </div>
            )}
            {authLineOverridden(form) && (
              <div className="hint text-warn">The Auth box&apos;s authorization is sent; the authorization line here is not.</div>
            )}
            <div className="chips">
              {Object.entries(QUICK_HEADERS).map(([k, v]) => (
                <button
                  type="button"
                  key={k}
                  className="chip chip-mono"
                  title={k === 'authorization' ? 'Add an authorization line. The Auth box above sets the same header, and wins when both are set.' : `Add the ${k} header`}
                  onClick={() => addQuickHeader(k, v)}
                >
                  + {k}
                </button>
              ))}
            </div>
          </Section>

          <Section
            title="Request body"
            hint={
              reflecting
                ? 'JSON. Conduit encodes it using the descriptor the server sent.'
                : 'Proto3 JSON ({"name": "value"}) or protobuf text (name: "value"). Fill a template writes protobuf text.'
            }
            actions={
              !reflecting && (
                <button className="btn-ghost btn-sm" onClick={generateTemplate} disabled={!current}>
                  Fill a template
                </button>
              )
            }
          >
            {reqFields.length > 0 && (
              <div className="fields">
                {reqFields.map((f) => {
                  const evs = enumValues(f.type);
                  return (
                    <div key={f.name} className="break">
                      <b>{f.name}</b>: {f.repeated ? 'repeated ' : ''}
                      {f.type}
                      {f.oneof && <span className="fcomment"> · oneof {f.oneof} (set one)</span>}
                      {evs && <span className="fcomment"> {'{ ' + evs.join(' | ') + ' }'}</span>}
                      {f.comment && <span className="fcomment"> · {f.comment}</span>}
                    </div>
                  );
                })}
              </div>
            )}
            <textarea
              rows={10}
              value={form.body}
              spellCheck={false}
              aria-label="Request body"
              placeholder={reflecting ? '{\n  "name": "value"\n}' : 'name: "value"\nlimit: 10'}
              onChange={(e) => set('body', e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) invoke();
              }}
            />
            <div className="chips">
              {grpcurl && (
                <>
                  <CopyButton
                    text={() => grpcurl(false)}
                    label="Copy as grpcurl"
                    title="This call as a grpcurl command, with credential metadata and body fields masked. {{variables}} are left as written."
                  />
                  <CopyButton
                    text={() => grpcurl(true)}
                    label="Copy with secrets"
                    title="The same grpcurl command exactly as it would be sent, credentials included"
                  />
                </>
              )}
              {/* protoc encodes protobuf text only: a JSON body has no script */}
              {form.transport === 'gateway' && current && form.webEncoding === 'proto' && !form.body.trim().startsWith('{') && (
                <>
                  <CopyButton
                    text={() => curlScript()}
                    label="Copy as cURL script"
                    title="A shell script that makes this call with protoc and curl, with credential headers and URL secrets masked. {{variables}} are left as written."
                  />
                  <CopyButton
                    text={() => curlScript(true)}
                    label="Copy with secrets"
                    title="The same script exactly as it would be sent, credentials included"
                  />
                </>
              )}
            </div>
          </Section>

          <div className="action-bar">
            {busy ? (
              <button className="btn-secondary" title="Stop waiting for this call" onClick={() => aborts.current[active.id]?.abort()}>
                Cancel
              </button>
            ) : (
              <button className="btn-primary" disabled={!canInvoke} onClick={invoke} title={unsupported}>
                Send
              </button>
            )}
            {/* the fields to fill are listed once, at the top; here only once Send has been pressed */}
            {guard.armed && guard.pending.length ? (
              <span className="hint text-bad" role="status">
                Still to fill: {guard.pending.map((f) => f.field).join(', ')}. Press Send again to call it anyway.
              </span>
            ) : unsupported ? (
              <span className="hint text-warn">{unsupported}</span>
            ) : !(reflecting ? reflMethod : current) ? (
              <span className="hint">
                {reflecting
                  ? 'Reflect and pick a method first.'
                  : inspectErr
                    ? 'The .proto file could not be read (see Method above).'
                    : 'Pick a method first.'}
              </span>
            ) : formProblem ? (
              <span className="hint text-bad">{formProblem.replace(/([^.])$/, '$1.')}</span>
            ) : (
              <span className="hint">
                <kbd>{SEND_KEY}</kbd> in the body also sends
              </span>
            )}
            <span className="spacer" />
            <label className="check" title="Request timeout in milliseconds">
              Timeout
              <input
                className="w-xs"
                value={form.timeoutMs}
                aria-label="Timeout in milliseconds"
                inputMode="numeric"
                aria-invalid={!!timeoutProblem(form.timeoutMs)}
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
              History <span className="count">{histEntries.length}</span>
            </button>
          </div>

          {tab === 'response' && (
            <>
              {busy && (
                <OutcomeView
                  o={{
                    ok: false,
                    busy: true,
                    text: liveNow.length
                      ? `Receiving the stream of ${form.rpc || 'the method'}: ${liveNow.length} message${liveNow.length === 1 ? '' : 's'} so far…`
                      : `Calling ${form.rpc || 'the method'}…`,
                  }}
                  secrets={[]}
                />
              )}
              {busy && liveNow.length > 0 && <LiveMessages messages={liveNow} live />}
              <div className={busy && result ? 'stale' : undefined}>
              {result && !result.ok && (
                <OutcomeView
                  o={{
                    ok: false,
                    // a gateway that answered with something other than gRPC: its HTTP status says what
                    text: result.httpStatus ? `HTTP ${result.httpStatus}: ${result.error}` : result.error,
                    ms: result.durationMs,
                    detail: result.detail,
                    log: result.log,
                  }}
                  secrets={secretsMap[active.id] ?? []}
                />
              )}
              {result && !result.ok && receivedOf.current.has(result) && <LiveMessages messages={receivedOf.current.get(result)!} />}
              {result?.ok && (
                <div className={`status ${statusOk ? 'ok' : 'bad'}`} role="status">
                  <span>{statusLabel(result.grpcStatus)}</span>
                  {result.grpcMessage && (
                    <>
                      <span className="sep">·</span>
                      <span className="break">{result.grpcMessage}</span>
                    </>
                  )}
                  <span className="sep">·</span>
                  <span>HTTP {result.httpStatus}</span>
                  <span className="sep">·</span>
                  <span>{result.durationMs} ms</span>
                  <span className="sep">·</span>
                  <span>{fmtBytes(result.rawBytes)}</span>
                  {result.frames > 1 && (
                    <>
                      <span className="sep">·</span>
                      <span>{result.frames} messages (stream)</span>
                    </>
                  )}
                </div>
              )}

              {result?.ok && (
                <div className="result-bar">
                  <BodyViewSeg
                    views={respViews.views}
                    view={respViews.view}
                    inactive={logOpen}
                    onChange={(v) => {
                      setRespView(v);
                      setLogOpen(false);
                    }}
                  />
                  {(result.headers || result.trailers || result.reqHeaders) && (
                    <button
                      type="button"
                      className={`btn-ghost btn-sm ${showHeaders ? 'btn-on' : ''}`}
                      aria-pressed={showHeaders}
                      title="The headers sent and received, and the trailers"
                      onClick={() => setShowHeaders((s) => !s)}
                    >
                      Headers
                    </button>
                  )}
                  <AttemptLogBar log={result.log} secrets={secretsMap[active.id] ?? []} open={logOpen} onOpenChange={setLogOpen} />
                  <span className="spacer" />
                  {result.decoded && <CopyButton text={result.decoded} label="Copy response" title="Copy the decoded response" />}
                </div>
              )}

              {result?.ok && showHeaders && (
                <div className="mb-3">
                  <HeaderTable
                    title="Request headers (sent by Conduit)"
                    rows={result.reqHeaders}
                    mask={secretsMap[active.id] ?? []}
                    blankCredentials
                  />
                  <HeaderTable title="Response headers" rows={result.headers} />
                  {result.trailers && Object.keys(result.trailers).length > 0 && (
                    <HeaderTable title="Trailers" rows={result.trailers} />
                  )}
                </div>
              )}

              {result == null ? (
                !busy && (
                  <Empty
                    icon="↗"
                    title="No response yet"
                    hint={
                      reflecting && reflSvcs?.length ? (
                        <>
                          {reflSvcs.length} service{reflSvcs.length === 1 ? '' : 's'} reflected from {reflEntry?.target}. Pick a method on the
                          left, edit its JSON body, then press <kbd>Send</kbd>.
                        </>
                      ) : !reflecting && current ? (
                        <>
                          Edit the body of <code>{current.method}</code> on the left, then press <kbd>Send</kbd>.
                        </>
                      ) : (
                        <>
                          For a direct call: enter host and port, press <kbd>Reflect services</kbd>, pick a method, edit the
                          JSON body, then <kbd>Send</kbd>. Try the public test server <code>grpcb.in:9000</code>.
                        </>
                      )
                    }
                  >
                    {!(reflecting && reflSvcs?.length) && !(!reflecting && current) && (
                      <button className="btn-secondary btn-sm" onClick={() => loadExample(EXAMPLES.grpc)}>
                        Try grpcb.in:9000
                      </button>
                    )}
                  </Empty>
                )
              ) : (
                result.ok && !(logOpen && result.log) && <GrpcBody result={result} view={respViews.view} />
              )}
              </div>
            </>
          )}

          {tab === 'history' && (
            <div className="history">
              {pins.length > 0 && (
                <>
                  <div className="list-label">Pinned</div>
                  {pins.map((h, i) => (
                    <HistItem
                      key={'pin' + i}
                      h={h}
                      index={i}
                      pinned
                      onRestore={() => restoreHistory(h)}
                      onPin={() => togglePin(h)}
                    />
                  ))}
                  <div className="list-label">Recent</div>
                </>
              )}
              {histEntries.length === 0 && pins.length === 0 && (
                <Empty
                  icon="↺"
                  title="No calls yet"
                  hint={
                    <>
                      Every call you <kbd>Send</kbd> is recorded here with its response. Click one to restore it; star it to
                      keep it.
                    </>
                  }
                />
              )}
              {histEntries.map((h, i) => (
                <HistItem
                  key={i}
                  h={h}
                  index={i}
                  pinned={isPinned(h)}
                  onRestore={() => restoreHistory(h)}
                  onPin={() => togglePin(h)}
                />
              ))}
              {histEntries.length > 0 && (
                <div className="mt-2">
                  <button
                    className="btn-secondary btn-danger btn-sm"
                    title="Delete every entry in the call history, and the request bodies remembered for each method"
                    onClick={() => {
                      setHistEntries([]);
                      localStorage.removeItem(LS_HISTORY);
                      // the bodies kept per method are a record of what was sent too
                      bodies.current = {};
                      localStorage.removeItem(LS_BODIES);
                    }}
                  >
                    Clear history
                  </button>
                </div>
              )}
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

/** A call the server answered: its error details, if any, then the decoded response. */
/** The marker line the server puts before each message of a stream. */
const MESSAGE_MARK = /^──── message (\d+)(?: of \d+)? ────$/m;

/** A decoded answer as its messages: one for a unary call, each of a stream apart (its JSON
 *  parsed when it is JSON), so a stream reads as a tree per message too. */
export function messagesOf(decoded: string): { n: number; text: string; parsed: unknown }[] {
  if (!MESSAGE_MARK.test(decoded)) return [{ n: 1, text: decoded, parsed: parseBody(decoded) }];
  const parts = decoded.split(/^──── message (\d+)(?: of \d+)? ────\n?/m).slice(1);
  const out: { n: number; text: string; parsed: unknown }[] = [];
  for (let i = 0; i + 1 < parts.length; i += 2) {
    const text = parts[i + 1].replace(/\n$/, '');
    out.push({ n: Number(parts[i]), text, parsed: parseBody(text) });
  }
  return out;
}

const GrpcBody = memo(function GrpcBody({ result, view }: { result: Extract<CallResult, { ok: true }>; view: BodyViewKind }) {
  const messages = useMemo(() => (result.decoded ? messagesOf(result.decoded) : []), [result.decoded]);
  return (
    <>
      {result.statusDetails && (
        <div className="mb-2">
          <div className="block-label">Error details</div>
          <pre>{JSON.stringify(result.statusDetails, null, 2)}</pre>
        </div>
      )}
      {!result.decoded ? (
        <pre>{result.grpcStatus === '0' ? '(empty response body)' : '(no response body)'}</pre>
      ) : view === 'raw' || messages.length < 2 ? (
        <BodyView text={view === 'raw' ? result.decoded : messages[0].text} parsed={view === 'raw' ? undefined : messages[0].parsed} view={view} />
      ) : (
        messages.map((m) => (
          <div key={m.n}>
            <div className="list-label">Message {m.n}</div>
            <BodyView text={m.text} parsed={m.parsed} view={view} />
          </div>
        ))
      )}
    </>
  );
});

function HistItem({
  h,
  index,
  pinned,
  onRestore,
  onPin,
}: {
  h: HistoryEntry;
  index: number;
  pinned: boolean;
  onRestore: () => void;
  onPin: () => void;
}) {
  return (
    <div
      className={`hist-item ${h.ok ? 'hist-ok' : 'hist-bad'}`}
      role="button"
      tabIndex={rowTabIndex(index)}
      onClick={onRestore}
      onKeyDown={rowKeyDown(onRestore)}
      title="Restore this request and its response"
    >
      <div className="hist-head">
        <b className="break">{h.rpc}</b>
        <span>
          <span className={h.grpcStatus === '0' ? 'text-ok' : 'text-bad'}>{h.grpcStatus === '0' ? 'OK' : h.grpcStatus}</span>
          {h.durationMs != null ? `· ${h.durationMs} ms` : ''} · {new Date(h.at).toLocaleTimeString()}
          <button
            type="button"
            className={`pin ${pinned ? 'pin-on' : ''}`}
            aria-pressed={pinned}
            aria-label={pinned ? 'Unpin' : 'Pin'}
            title={pinned ? 'Unpin' : 'Pin: keep it past the 30-entry history limit'}
            onClick={(e) => {
              e.stopPropagation();
              onPin();
            }}
          >
            ★
          </button>
        </span>
      </div>
      {h.body && <div className="hist-body" title={h.body}>{h.body}</div>}
    </div>
  );
}

/**
 * `grpc.health.v1.Health/Check` against the direct target. An empty service asks about the
 * server as a whole; a name asks about that one (servers often use `live` / `ready`). The
 * request's auth and extra headers go with it, `{{variables}}` filled in by `prepare`.
 */
function HealthCheck({
  target,
  plaintext,
  tls,
  prepare,
}: {
  target: string;
  plaintext: boolean;
  /** the TLS choices the call itself goes with */
  tls: { skipVerify?: boolean; authority?: string };
  prepare: () => Promise<{ target: string; headers: Record<string, string>; secrets: string[] }>;
}) {
  const [service, setService] = useState('');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<Outcome | null>(null);
  /** the secret values the check went with, masked out of its shown failure */
  const [secrets, setSecrets] = useState<string[]>([]);

  // a result is about the target it was taken against
  useEffect(() => setResult(null), [target, plaintext, tls.skipVerify, tls.authority]);

  const check = async () => {
    if (busy) return;
    setBusy(true);
    setResult(null);
    let prepared: { target: string; headers: Record<string, string>; secrets: string[] };
    try {
      prepared = await prepare();
    } catch (e: any) {
      setResult({ ok: false, text: `variables: ${e?.message ?? e}` });
      setBusy(false);
      return;
    }
    const { target: filled, headers } = prepared;
    setSecrets(prepared.secrets);
    try {
      const r = await fetch('/api/grpc/health', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ target: filled, plaintext, service: service.trim(), headers, ...tls }),
      }).then(readJson);
      setResult(
        r.ok
          ? r.status === 'SERVING'
            ? { ok: true, text: 'SERVING', ms: r.durationMs, log: r.log }
            : { ok: false, text: `The server answered ${r.status}`, ms: r.durationMs, log: r.log }
          : { ok: false, text: r.error ?? 'health check failed', ms: r.durationMs, detail: r.detail, log: r.log },
      );
    } catch (e: any) {
      setResult({ ok: false, text: String(e?.message ?? e) });
    }
    setBusy(false);
  };

  return (
    <>
      <label htmlFor="grpc-health-service">
        Health check{' '}
        <span
          className="help"
          title="Calls grpc.health.v1.Health/Check. SERVING means the server (or the named service) is up and ready. Leave the service empty to check the whole server."
        >
          ?
        </span>
      </label>
      <div className="row">
        <LongField
          id="grpc-health-service"
          className="grow"
          value={service}
          spellCheck={false}
          placeholder="service (optional)"
          title="A service name, or empty to check the whole server"
          aria-label="Health check service"
          onChange={setService}
          onEnter={() => check()}
        />
        <button className="btn-secondary" disabled={busy} onClick={check} title="grpc.health.v1.Health/Check">
          {busy ? 'Checking…' : 'Check'}
        </button>
      </div>
      <OutcomeView o={busy ? { ok: false, busy: true, text: 'Checking…' } : result} secrets={secrets} />
      <div className="hint">
        Calls <code>grpc.health.v1.Health/Check</code> to see whether the server is <code>SERVING</code>. Name a service to
        check just that one.
      </div>
    </>
  );
}

/** How many of a stream's latest messages are drawn while it runs: the list of every message
 *  comes with the response when it ends. */
const LIVE_SHOWN = 50;

/**
 * A server stream's messages: arriving (`live`), only the latest {@link LIVE_SHOWN} drawn so a
 * long stream stays quick; or every one received before the call failed or was cancelled, drawn
 * once.
 */
function LiveMessages({ messages, live = false }: { messages: LiveMessage[]; live?: boolean }) {
  const shown = live ? messages.slice(-LIVE_SHOWN) : messages;
  const hidden = messages.length - shown.length;
  return (
    <div className="live-msgs mb-3" aria-live={live ? 'polite' : undefined}>
      {!live && (
        <div className="list-label">
          Received before it stopped: {messages.length} message{messages.length === 1 ? '' : 's'}
        </div>
      )}
      {hidden > 0 && (
        <div className="hint">
          The latest {LIVE_SHOWN} of {messages.length} are shown while the stream runs; every one is listed when it ends.
        </div>
      )}
      {shown.map((m) => (
        <div key={m.n}>
          <div className="list-label">Message {m.n}</div>
          <pre>{m.text}</pre>
        </div>
      ))}
    </div>
  );
}
