import { useEffect, useSyncExternalStore } from 'react';
import { useStableCallback } from '../components/ui';
import { authHeader, type AuthState } from '../components/AuthBox';
import { parseJson, stringifyJson } from '../lib/json';
import { isSensitiveHeader, maskDeep, maskHeaders, maskProtoText } from '../lib/share';
import { maskSecrets, type Env, type RequestVars, type Var } from '../lib/vars';
import { flagFromAssistant, removeFlagsOf } from './AiFlags';
import { StreamSource } from '../lib/streams';

/** What an AI assistant connected to Conduit does through it: requests it prepares, which open
 *  as new tabs for the user to send, and a list of everything it did. The server pushes both on
 *  one event stream; results of the prepared requests go back with their secrets masked. */

export type AiTarget = 'http' | 'grpc' | 'deploy' | 'ws' | 'diag' | 'utils' | 'kafka' | 'pulsar' | 'db' | 'redis' | 'webhook';

/** Each panel the assistant prepares in, by the name its tab shows. */
export const AI_TARGET_LABEL: Record<AiTarget, string> = {
  http: 'HTTP',
  grpc: 'gRPC',
  deploy: 'Deploy',
  ws: 'WS/SSE',
  diag: 'Diag',
  utils: 'Utils',
  kafka: 'Kafka',
  pulsar: 'Pulsar',
  db: 'DB',
  redis: 'Redis',
  webhook: 'Webhook',
};

/** A tab that holds a request the assistant prepared; its result is reported under `id`. */
export interface AiTag {
  id: string;
  note?: string | null;
  /** fields the assistant could not fill, for the user: marked red in the tab */
  needs?: { field: string; note: string }[];
  /** when it arrived (ms since the epoch) */
  at?: number;
}

const handlers = new Map<AiTarget, (tag: AiTag, data: any) => void>();
/** Brings a panel forward, named by its id or its tab's label; its label, or null when there is
 *  no such panel. */
let onOpenPanel: ((panel: string) => string | null) | null = null;

/** Start listening, once, for the whole app. `openPanel` brings a panel forward. */
export function startAi(openPanel: (panel: string) => string | null) {
  onOpenPanel = openPanel;
  let es: StreamSource | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const connect = () => {
    es = new StreamSource('/api/ai/events');
    es.onmessage = (e) => {
      let m: any;
      try {
        m = JSON.parse(e.data);
      } catch {
        return;
      }
      // opened only by the window that takes it first: another window, or this one seeing it
      // again after a reconnect, leaves it
      if (m.type === 'prepare' && handlers.has(m.target) && typeof m.id === 'string')
        void fetch('/api/ai/take', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ id: m.id }) })
          .then((r) => r.json())
          .then((d) => {
            if (!d?.first) return;
            // opened where it belongs without taking the user away from what they are doing: the
            // panel's tab counts it, and a notice offers to go there
            const tag = { id: m.id, note: m.data?.note, needs: Array.isArray(m.data?.needs) ? m.data.needs : undefined, at: Date.now() };
            keepOpened(m.id, { target: m.target, tag, data: m.data });
            handlers.get(m.target)!(tag, m.data);
            window.dispatchEvent(new CustomEvent<AiArrived>(AI_ARRIVED, { detail: { id: m.id, target: m.target, note: tag.note ?? null } }));
          })
          .catch(() => undefined);
      // a prepared change another window answered: this one drops its own confirmation of it
      if (m.type === 'resolved' && typeof m.id === 'string') window.dispatchEvent(new CustomEvent(AI_RESOLVED, { detail: m.id }));
      // fields the assistant asks the user to fill: marked in their panel, and what was found said
      if (m.type === 'flag') {
        const panel = onOpenPanel?.(String(m.panel ?? '')) ?? null;
        const fields = (Array.isArray(m.fields) ? m.fields : []).filter((f: any) => typeof f?.field === 'string').map((f: any) => ({ field: f.field, note: String(f.note ?? '') }));
        void flagFromAssistant(panel, fields, !!m.clear).then((result) => reportAiResult({ id: m.id }, result));
      }
    };
    // a stream the browser gave up on is opened again a few seconds later
    es.onerror = () => {
      if (es?.readyState !== StreamSource.CLOSED) return;
      timer = setTimeout(connect, 3000);
    };
  };
  connect();
  return () => {
    clearTimeout(timer);
    es?.close();
  };
}

/** What this window opened for the assistant that the user has not acted on yet, so a reload does
 *  not lose it: panels that keep their tabs (HTTP, gRPC, WS/SSE, Kafka, Pulsar, DB) bring theirs
 *  back themselves; the others (Diag, Webhook, Utils, Redis, Deploy) get it again from here. Kept
 *  in sessionStorage: a reload keeps it, another window never sees it, so each item still opens
 *  in one window only. An item goes once it is answered (its result reported), turned down, or let
 *  go by its panel. */
const OPENED_KEY = 'conduit.ai.opened.v1';
/** At most this many are kept, the oldest dropped first (as the server keeps untaken ones). */
const OPENED_MAX = 50;
interface Opened {
  target: AiTarget;
  tag: AiTag;
  data: unknown;
}
function readOpened(): Record<string, Opened> {
  try {
    const v = JSON.parse(sessionStorage.getItem(OPENED_KEY) ?? '{}');
    return v && typeof v === 'object' ? v : {};
  } catch {
    return {};
  }
}
function writeOpened(all: Record<string, Opened>) {
  try {
    sessionStorage.setItem(OPENED_KEY, JSON.stringify(all));
  } catch {
    /* storage refused (private mode, full): a reload then loses what was open, as before */
  }
}
function keepOpened(id: string, item: Opened) {
  const all = readOpened();
  all[id] = item;
  const ids = Object.keys(all).sort((a, b) => (all[a].tag.at ?? 0) - (all[b].tag.at ?? 0));
  for (const old of ids.slice(0, Math.max(0, ids.length - OPENED_MAX))) delete all[old];
  writeOpened(all);
}
function forgetOpened(id: string) {
  const all = readOpened();
  if (!(id in all)) return;
  delete all[id];
  writeOpened(all);
}
/** Ids a panel has held since this page loaded: one no longer held was let go, and is forgotten. */
const seenHeld = new Set<string>();
/** The panels given back what they had opened before the reload, since this page loaded. */
const reopened = new Set<AiTarget>();
/** What this window had opened in `target` before it was reloaded and the panel did not bring back
 *  from its own saved tabs, opened again: when the panel is first there to take it (a panel that
 *  mounts late, lazily, still gets its own), two frames on so one that keeps its tabs has said
 *  which it holds. */
function reopenKept(target: AiTarget) {
  const holding = new Set(waiting.map((w) => w.id));
  for (const [id, o] of Object.entries(readOpened())) {
    if (o.target !== target || holding.has(id)) continue;
    handlers.get(target)?.(o.tag, o.data);
  }
}
const frames = (n: number): Promise<void> => new Promise((done) => (n ? requestAnimationFrame(() => void frames(n - 1).then(done)) : done()));

/** A window event naming a prepared change that has been answered (in any window). */
export const AI_RESOLVED = 'conduit:ai-resolved';

/** A window event: the assistant prepared something in a panel (for the notice that offers it). */
export const AI_ARRIVED = 'conduit:ai-arrived';
export interface AiArrived {
  id: string;
  target: AiTarget;
  note: string | null;
}

/** What the assistant prepared that the user has not acted on yet, as the panels hold it. */
interface AiWaiting extends AiTag {
  target: AiTarget;
}
interface Holder {
  tags: AiTag[];
  /** let one go (the user said not now) */
  drop: (id: string) => void;
  /** bring forward the tab that holds one */
  show?: (id: string) => void;
}
const held = new Map<AiTarget, Holder>();
let waiting: AiWaiting[] = [];
const waitingListeners = new Set<() => void>();
function publishWaiting() {
  waiting = [...held.entries()].flatMap(([target, h]) => h.tags.map((t) => ({ ...t, target }))).sort((a, b) => (b.at ?? 0) - (a.at ?? 0));
  const now = new Set(waiting.map((w) => w.id));
  for (const id of seenHeld) if (!now.has(id)) (seenHeld.delete(id), forgetOpened(id));
  for (const id of now) seenHeld.add(id);
  waitingListeners.forEach((l) => l());
}

/** A panel says which of the assistant's items it holds now, how to let one go, and (one that
 *  holds them in tabs) how to bring one's tab forward. */
export function useAiHeld(target: AiTarget, tags: (AiTag | null | undefined)[], drop: (id: string) => void, show?: (id: string) => void) {
  const stableDrop = useStableCallback(drop);
  const stableShow = useStableCallback(show ?? (() => undefined));
  const key = JSON.stringify(tags.filter(Boolean).map((t) => [t!.id, t!.note, t!.at]));
  useEffect(() => {
    held.set(target, { tags: tags.filter((t): t is AiTag => !!t), drop: stableDrop, show: stableShow });
    publishWaiting();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [target, key, stableDrop, stableShow]);
  useEffect(
    () => () => {
      held.delete(target);
      publishWaiting();
    },
    [target],
  );
}

/** Everything the assistant prepared that waits for the user, newest first. */
export function useAiWaiting(): AiWaiting[] {
  return useSyncExternalStore(
    (l) => {
      waitingListeners.add(l);
      return () => waitingListeners.delete(l);
    },
    () => waiting,
  );
}

/** What the assistant reads when the user turns down what it prepared. */
const DECLINED = { opened: false, error: 'the user said not now; nothing was run or saved' };

/** Go to what the assistant prepared in `target`: its panel, and the tab holding `id`. */
export function aiOpen(target: AiTarget, id?: string) {
  onOpenPanel?.(target);
  if (id) held.get(target)?.show?.(id);
}

/** The user turns down an item the assistant prepared: it is told, and the panel lets it go. */
export function aiNotNow(id: string) {
  reportAiResult({ id }, DECLINED);
  forgetOpened(id);
  removeFlagsOf(id);
  for (const h of held.values()) if (h.tags.some((t) => t.id === id)) h.drop(id);
}

/** Let a panel open what the assistant prepares for it. */
export function useAiPrepare(target: AiTarget, fn: (tag: AiTag, data: any) => void) {
  const stable = useStableCallback(fn);
  useEffect(() => {
    handlers.set(target, stable);
    if (!reopened.has(target)) {
      reopened.add(target);
      void frames(2).then(() => reopenKept(target));
    }
    return () => {
      if (handlers.get(target) === stable) handlers.delete(target);
    };
  }, [target, stable]);
}

/** What the assistant reads of an item it prepared that a newer one replaced before the user acted. */
export const REPLACED = { opened: false, error: 'a newer item you prepared replaced it before the user acted on it' };
/** What it reads when the user put back what was there before it. */
export const PUT_BACK = { opened: false, error: 'the user put back what they had; nothing was run or saved' };

/** Report the result of a prepared request; `result` must already have its secrets masked.
 *  `live`: a stream's state, replaced by each newer report rather than settled by the first. */
export function reportAiResult(tag: AiTag, result: unknown, live = false) {
  // answered: nothing left to open again after a reload (a stream's live state is not an answer)
  if (!live) forgetOpened(tag.id);
  fetch('/api/ai/result', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ id: tag.id, result, live }),
  }).catch(() => undefined);
}

/** The most of a body sent to the assistant, as the server caps it too. */
const AI_BODY_MAX = 64 * 1024;

/** `text` cut to what the assistant is sent, saying so when cut. */
export function forAi(text: string): { text: string; cut: boolean } {
  return text.length > AI_BODY_MAX ? { text: text.slice(0, AI_BODY_MAX), cut: true } : { text, cut: false };
}

/** Every value the assistant must not see in a result: the secret variables of the active
 *  environment and of the request (whether or not the request used them, since a server can
 *  echo anything), the values a send filled in, and the Auth box's credentials. */
export function aiSecrets(p: { env?: Env; vars: Var[]; auth?: AuthState; filled: string[] }): string[] {
  const out = [...p.filled];
  for (const v of [...(p.env?.vars ?? []), ...p.vars]) if (v.secret && v.value) out.push(v.value);
  const a = p.auth;
  if (a) {
    const header = authHeader(a);
    for (const v of [header, header.replace(/^\S+\s+/, ''), a.bearer, a.basicPass, a.raw, a.oauthClientSecret])
      if (v?.trim()) out.push(v.trim());
  }
  return out;
}

/** A body as the assistant reads it: JSON fields with credential names blanked, every secret
 *  value masked wherever it appears, then cut to size. */
export function aiBody(text: string, secrets: string[]): { text: string; cut: boolean } {
  let shown: string;
  try {
    shown = stringifyJson(maskDeep(parseJson(text), secrets, true), 2);
  } catch {
    // not JSON: a gRPC answer decoded from a .proto is protobuf text, blanked by field name too
    shown = maskProtoText(text);
  }
  return forAi(maskSecrets(shown, secrets));
}

/** Header values as the assistant reads them: credential headers blanked, secrets masked. */
export function aiHeaders(h: Record<string, string> | undefined, secrets: string[]) {
  if (!h) return undefined;
  return Object.fromEntries(Object.entries(maskHeaders(h)).map(([k, v]) => [k, maskSecrets(v, secrets)]));
}

/** The secret variables `text` sends (as `{{name}}`), for a warning on the prepared tab. */
export function secretRefs(text: string, env: Env | undefined, vars: Var[], computed: { name: string; secret?: boolean }[] = []): string[] {
  // marked secret, or named like a credential (the server masks those as secrets too), and
  // computed values marked secret (a token a recipe makes)
  const secret = new Set([
    ...[...(env?.vars ?? []), ...vars].filter((v) => v.secret || isSensitiveHeader(v.name)).map((v) => v.name),
    ...computed.filter((b) => b.secret).map((b) => b.name),
  ]);
  const found = new Set<string>();
  for (const m of text.matchAll(/\{\{\s*([^{}\s]+)\s*\}\}/g)) if (secret.has(m[1])) found.add(m[1]);
  return [...found];
}

/** The Variables the assistant prepared with a request (see `http_prepare`). */
export interface PreparedVars {
  variables?: { name: string; value?: string | null; secret?: boolean | null }[] | null;
  computed?: { name: string; recipe: string }[] | null;
  extract?: { name: string; from: 'json' | 'header'; path: string; secret?: boolean | null }[] | null;
  environment?: string | null;
}

/** A prepared request's variables as the form keeps them, and what is left to the user: a secret
 *  to fill (its value is never the assistant's), and the environment to switch to when another is
 *  active (switching it changes every request, so it is the user's). */
export function preparedVars(p: PreparedVars | undefined | null, envs: { active: string; envs: Env[] }): { vars: RequestVars; needs: { field: string; note: string }[] } {
  const needs: { field: string; note: string }[] = [];
  const vars = (p?.variables ?? []).map((v) => ({ name: v.name, value: v.secret ? '' : (v.value ?? ''), secret: !!v.secret }));
  for (const v of vars) if (v.secret) needs.push({ field: `Value of ${v.name}`, note: `Fill in the secret ${v.name}` });
  const want = p?.environment?.trim();
  if (want && want !== envs.active) {
    const exists = envs.envs.some((e) => e.name === want);
    needs.push({ field: 'Active environment', note: exists ? `Switch to ${want} for this request` : `Create the environment ${want}, then switch to it` });
  }
  return {
    vars: {
      vars,
      computed: (p?.computed ?? []).map((c) => ({ name: c.name, recipe: c.recipe, secret: false })),
      extract: (p?.extract ?? []).map((x) => ({ name: x.name, from: x.from, path: x.path, secret: !!x.secret })),
    },
    needs,
  };
}
