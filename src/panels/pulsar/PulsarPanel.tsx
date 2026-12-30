import { Halves } from '../../components/Fold';
import { useEffect, useRef, useState } from 'react';
import { reportAiResult, useAiPrepare, type AiTag } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { useFlash } from '../../hooks/useFlash';
import { SaveAs } from '../../components/SaveAs';
import { SecretField } from '../../components/SecretField';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { AiReadToggle, Empty, FeedRow, LongField, PanelHead, ReqTabs, Section, persistLater } from '../../components/ui';
import { CopyButton, Outcome, OutcomeView } from '../../components/AttemptLog';
import { downloadJson } from '../../lib/share';
import { looksProd } from '../../components/KubeTarget';
import { ConfirmChange } from '../../components/ConfirmChange';
import { useStaleGuard } from '../../hooks/useStaleGuard';
import { targetOf } from '../../lib/queryChanges';
import { fmtWhen, isLoopback, type FeedWarning, type StreamState } from '../../lib/feed';
import { plural } from '../../lib/text';
import type { AttemptError, AttemptLog, PulsarConnConfig, PulsarMessageIn } from '../../lib/types';
import { dropKey, useStreamTabs } from '../streams/useStreamTabs';
import { ConnectButton, LiveFeed, StreamStatus } from '../streams/LiveFeed';
import { ViewTabs } from '../streams/ViewTabs';
import { parsePairs } from '../streams/pairs';

/** A consumed message as the server streams it now: the full id, key and event time too. */
interface PMsg extends PulsarMessageIn {
  topic?: string;
  key?: string | null;
  eventTime?: number | null;
  /** 'base64' when the payload was not UTF-8 (the note says so); 'protobuf' when decoded */
  payloadEncoding?: 'utf8' | 'base64' | 'protobuf' | null;
  payloadNote?: string | null;
}
/** A line in the live feed: a message, or a warning such as a failed ack or a skipped message. */
type PFeed = PMsg | FeedWarning;

interface PeekMsg {
  pos: number;
  /** which part of a partitioned topic it is from */
  partition?: number;
  /** its place in a batch entry */
  batchIndex?: number;
  payload: string;
  payloadEncoding?: 'utf8' | 'base64' | null;
  payloadNote?: string | null;
  publishTime?: string | null;
  eventTime?: string | number | null;
  messageId?: string | null;
  key?: string | null;
  batchSize?: number | string | null;
  properties?: Record<string, string>;
}

interface SubRow {
  name: string;
  type: string;
  backlog: number;
  consumers: number;
  msgRateOut: number;
  lastConsumedTimestamp: number;
}

type Op = 'admin' | 'produce' | 'subs' | 'peek' | 'stats';

/** What a tab has loaded and done (memory only): never shown on another tab. */
interface TabRun {
  subs?: SubRow[] | null;
  /** the topic's partitions, when it is a partitioned one */
  partitions?: number;
  peeked?: PeekMsg[] | null;
  /** the end the shown peek read from */
  peekFrom?: 'latest' | 'earliest';
  peekWarning?: string;
  /** the peek found fewer messages than asked: all the topic holds, said plainly */
  peekNote?: string;
  stats?: unknown;
  /** the id of the last message published from this tab */
  published?: string;
  outcomes: Partial<Record<Op, Outcome>>;
}
const NO_RUN: TabRun = { outcomes: {} };

const SEND_KEY = navigator.platform.includes('Mac') ? '⌘↵' : 'Ctrl↵';
const TOPIC_PREFIX = 'persistent://public/default/';

/** The feed's filter: any case, over what a person reads (payload, id, key, properties). */
function matchesFilter(m: PMsg, q: string): boolean {
  if (!q) return true;
  return (
    m.payload.toLowerCase().includes(q) ||
    m.messageId.toLowerCase().includes(q) ||
    (m.key ?? '').toLowerCase().includes(q) ||
    JSON.stringify(m.properties ?? {}).toLowerCase().includes(q)
  );
}

/** One line of metadata for a message: key, times, properties, and a note about its bytes. */
function msgMeta(m: {
  key?: string | null;
  publishTime?: number | string | null;
  eventTime?: number | string | null;
  properties?: Record<string, string>;
  payloadNote?: string | null;
}): string | undefined {
  const parts: string[] = [];
  if (m.key != null) parts.push(`key ${m.key === '' ? '""' : m.key}`);
  if (m.publishTime) parts.push(`published ${fmtWhen(m.publishTime)}`);
  if (m.eventTime) parts.push(`event ${fmtWhen(m.eventTime)}`);
  if (m.properties && Object.keys(m.properties).length) parts.push(JSON.stringify(m.properties));
  if (m.payloadNote) parts.push(`payload ${m.payloadNote}`);
  return parts.length ? parts.join('  ·  ') : undefined;
}

/** The state a stream's `error` event leaves: the server sends `{error, detail, log}`; a native
 *  failure (blocked, broker down) has no data. */
function streamFailure(data: string | undefined): StreamState {
  let failure: { error?: string; detail?: AttemptError; log?: AttemptLog } = {};
  try {
    if (data) failure = JSON.parse(data);
  } catch {
    failure = { error: data };
  }
  const msg = failure.error || 'The connection failed before the broker answered: check the service URL, auth and network.';
  return { s: 'error', msg, detail: failure.detail, log: failure.log };
}

const LS_CONNS = 'conduit.pulsar.conns.v1';
const LS_LAST = 'conduit.pulsar.last.v1';
const LS_TABS = 'conduit.pulsar.tabs.v1';

function loadConns(): PulsarConnConfig[] {
  try {
    const v = JSON.parse(localStorage.getItem(LS_CONNS) ?? '[]');
    return Array.isArray(v) ? v : [];
  } catch {
    return [];
  }
}

const EMPTY: PulsarConnConfig = {
  name: '',
  serviceUrl: 'pulsar://localhost:6650',
  authType: 'none',
  token: '',
  oauth: { issuerUrl: '', clientId: '', clientSecret: '', audience: '' },
  tlsCaPath: '',
  tlsAllowInsecure: false,
};

// ── Chrome-style tabs: connection is SHARED across all tabs (left panel); each
// tab is an independent consumer/producer (topic + subscription + filter + its
// own live feed). Every tab's stream keeps streaming in the background even
// when another tab is active — so e.g. a bet-stream probe and a reward-stream
// probe run at the same time.
interface PTab {
  id: number;
  topic: string;
  subscription: string;
  subType: string;
  position: string;
  /** the feed's filter (only what is shown; every message is received and acked) */
  filter: string;
  payload: string;
  /** the payload is base64 of the bytes to send */
  payloadBase64?: boolean;
  props: string;
  key: string; // produce: partition key (optional)
  delayMs: string; // produce: deliverAfter in ms (optional — delayed message)
  /** decode payloads as this Protobuf message: a .proto file and the message's full name */
  protoFile?: string;
  protoType?: string;
  /** a message the AI assistant prepared on the saved connection `conn`; kept (across a reload too) until it is published once */
  ai?: AiTag & { conn: string };
}

const NEW_TAB = (id: number, over: Partial<PTab> = {}): PTab => ({
  id,
  topic: '',
  subscription: '',
  subType: 'Exclusive',
  position: 'latest',
  filter: '',
  payload: '',
  payloadBase64: false,
  props: '',
  key: '',
  delayMs: '',
  protoFile: '',
  protoType: '',
  ...over,
});

function loadTabs(): { tabs: PTab[]; activeId: number } {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_TABS) ?? 'null');
    if (raw && Array.isArray(raw.tabs) && raw.tabs.length) {
      // a topic that ends in / (the prefix a new tab used to start with) names no topic
      const tabs: PTab[] = raw.tabs.map((t: any, i: number) => NEW_TAB(t.id ?? i + 1, { ...t, topic: /\/$/.test(t.topic ?? '') ? '' : (t.topic ?? '') }));
      const activeId = tabs.some((t) => t.id === raw.activeId) ? raw.activeId : tabs[0].id;
      return { tabs, activeId };
    }
  } catch {
    /* fall through */
  }
  return { tabs: [NEW_TAB(1)], activeId: 1 };
}

type RTab = 'consume' | 'produce' | 'subs' | 'peek' | 'stats';
const RTABS: [RTab, string][] = [
  ['consume', 'Consume'],
  ['produce', 'Publish'],
  ['subs', 'Subscriptions'],
  ['peek', 'Peek'],
  ['stats', 'Stats'],
];

export default function PulsarPanel() {
  const [conn, setConn] = useState<PulsarConnConfig>(() => {
    try {
      return { ...EMPTY, ...JSON.parse(localStorage.getItem(LS_LAST) ?? 'null') };
    } catch {
      return EMPTY;
    }
  });
  const [conns, setConns] = useState<PulsarConnConfig[]>(loadConns);
  const [pickedConn, setPickedConn] = useState('');

  // admin API (topic list / stats) — separate from the broker URL
  const [adminUrl, setAdminUrl] = useState<string>(() => localStorage.getItem('conduit.pulsar.adminUrl.v1') ?? '');
  const [topics, setTopics] = useState<string[]>([]);
  const [partitionedTopics, setPartitionedTopics] = useState<string[]>([]);

  // tenant / namespace for topic listing (defaults match a stock Pulsar)
  const [tenants, setTenants] = useState<string[]>([]);
  const [namespaces, setNamespaces] = useState<string[]>([]);
  const [tenant, setTenant] = useState<string>(() => localStorage.getItem('conduit.pulsar.tenant.v1') ?? 'public');
  const [namespace, setNamespace] = useState<string>(() => localStorage.getItem('conduit.pulsar.namespace.v1') ?? 'default');

  const [peekPos, setPeekPos] = useState<'latest' | 'earliest'>('latest');
  const [peekCount, setPeekCount] = useState('5');

  // ── tabs (persisted, minus runtime feed state) ─────────────────────────────
  // per-tab runtime (in memory only): live feed + consuming flag + stream; the connection
  // state per tab: idle | connecting | live (subscribed) | error
  const { tabs, setTabs, activeId, setActiveId, active, tabsRef, setA, addTab, closeTab, feed: rawFeed, dropped: fell, consuming: isConsuming, stateOf, streaming, isOpen, toggleConsume, clearFeed } = useStreamTabs<
    PTab,
    PFeed
  >({
    system: 'pulsar',
    storeKey: LS_TABS,
    load: loadTabs,
    newTab: NEW_TAB,
    // the settings (the token, the OAuth secret) go in a POST; the stream's URL names only a
    // ticket. A blank subscription is named by the server (conduit-<time>); a typed one needs the
    // confirmation.
    open: (t, id) => {
      const sub = t.subscription.trim();
      return call('consume-open', {
        conn,
        topic: t.topic.trim(),
        subscription: sub,
        type: t.subType,
        position: t.position,
        confirmJoin: !!sub && joinOk[id] === sub,
        proto: { file: (t.protoFile ?? '').trim(), type: (t.protoType ?? '').trim() },
      });
    },
    // a warning: e.g. a failed ack, or a message that could not be read: the stream goes on, the feed says so
    frames: ['message', 'warning'],
    closed: (data) => data || 'Disconnected by the broker',
    failed: streamFailure,
    onClose: (id) => {
      setRuns((m) => dropKey(m, id));
      setJoinOk((m) => dropKey(m, id));
    },
  });
  // the subscription name a tab's person agreed to join (valid only while the name is unchanged)
  const [joinOk, setJoinOk] = useState<Record<number, string>>({});
  const [protoOpen, setProtoOpen] = useState(() => !!(active.protoFile || active.protoType));

  // per-tab results: subscriptions, peeked messages, stats and every operation's outcome
  const [runs, setRuns] = useState<Record<number, TabRun>>({});
  const patchRun = (id: number, fn: (r: TabRun) => Partial<TabRun>) =>
    setRuns((m) => {
      const r = m[id] ?? NO_RUN;
      return { ...m, [id]: { ...r, ...fn(r) } };
    });
  const note = (id: number, op: Op, r: { ok?: boolean; error?: string; durationMs?: number; detail?: AttemptError; log?: AttemptLog }, done: string) =>
    patchRun(id, (x) => ({
      outcomes: { ...x.outcomes, [op]: { ok: !!r.ok, text: r.ok ? done : r.error, ms: r.durationMs ?? r.log?.durationMs, detail: r.detail, log: r.log } },
    }));
  const working = (id: number, op: Op, text: string) => patchRun(id, (x) => ({ outcomes: { ...x.outcomes, [op]: { ok: true, busy: true, text } } }));
  /** Whether tab `id` still shows `topic`: a reply for a topic the tab has left is dropped. */
  const stillOn = (id: number, topic: string) => tabsRef.current.find((t) => t.id === id)?.topic.trim() === topic;

  // What is listed and loaded belongs to the servers it came from. Once either URL changes (another
  // saved connection, or edited by hand) it is cleared, so Delete and Clear backlog can never act
  // on a subscription of the same name on another cluster, and an answer still on its way is
  // dropped. So is the consent to join a subscription: it was given for the old one.
  const [subAsk, setSubAsk] = useState<{ title: string; confirm: string; what: string; run: () => void } | null>(null);
  const guard = useStaleGuard({ server: `${adminUrl.trim()}\n${conn.serviceUrl.trim()}` }, () => {
    setRuns({});
    setJoinOk({});
    setTopics([]);
    setPartitionedTopics([]);
    setTenants([]);
    setNamespaces([]);
    setSubAsk(null);
    armed.disarm();
  });
  /** A call about tab `id`, as it is sent: whether its answer is still wanted when it comes. */
  const asking = (id: number, op: Op) => guard.begin('server', `${id}|${op}`);

  const setC = <K extends keyof PulsarConnConfig>(k: K, v: PulsarConnConfig[K]) => setConn((c) => ({ ...c, [k]: v }));
  // editing a consume field while live → auto-stop so stale params can't keep
  // running silently (you always re-consume to apply the change).
  const editConsumeField = <K extends keyof PTab>(k: K, v: PTab[K]) => {
    if (isOpen(active.id)) toggleConsume(active.id);
    // what was loaded for the old topic does not describe the new one
    if (k === 'topic' && v !== active.topic) {
      setRuns((m) => ({ ...m, [active.id]: { outcomes: { admin: m[active.id]?.outcomes.admin } } }));
    }
    setA(k, v);
  };

  useEffect(() => {
    persistLater(LS_LAST, () => JSON.stringify(conn));
  }, [conn]);
  useEffect(() => {
    localStorage.setItem('conduit.pulsar.adminUrl.v1', adminUrl);
  }, [adminUrl]);

  useEffect(() => {
    localStorage.setItem('conduit.pulsar.tenant.v1', tenant);
    localStorage.setItem('conduit.pulsar.namespace.v1', namespace);
  }, [tenant, namespace]);

  // a call can be cancelled: the page stops waiting (the broker may still have done it)
  const aborts = useRef<Record<string, AbortController>>({});
  const cancelOp = (id: number, op: Op) => aborts.current[`${id}|${op}`]?.abort();
  /** POST to the server, never rejecting: a network failure, a non-JSON answer or a cancel comes
   *  back as `{ ok:false, error }` (`cancelled` set for the last). */
  const call = (path: string, body: Record<string, unknown>, id?: number, op?: Op) => {
    const ctl = new AbortController();
    if (id != null && op) aborts.current[`${id}|${op}`] = ctl;
    return fetch(`/api/pulsar/${path}`, {
      method: 'POST',
      signal: ctl.signal,
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    })
      .then((x) => x.json())
      .catch((e) => (ctl.signal.aborted ? { ok: false, cancelled: true, error: 'Cancelled: the answer was not waited for.' } : { ok: false, error: String(e?.message ?? e) }))
      .finally(() => {
        if (id != null && op && aborts.current[`${id}|${op}`] === ctl) delete aborts.current[`${id}|${op}`];
      });
  };
  // the admin API signs in the way the connection does: a token only for Token, OAuth2 through
  // its issuer, nothing for None
  const auth = () => ({
    authType: conn.authType,
    token: conn.authType === 'token' ? conn.token : undefined,
    oauth: conn.authType === 'oauth2' ? conn.oauth : undefined,
    tlsCaPath: conn.tlsCaPath?.trim() || undefined,
    tlsAllowInsecure: !!conn.tlsAllowInsecure,
  });
  const adminPost = (path: string, body: Record<string, unknown>, id?: number, op?: Op) => call(path, { adminUrl, ...auth(), ...body }, id, op);

  const loadTenants = async () => {
    const id = active.id;
    working(id, 'admin', 'Loading tenants…');
    const current = asking(id, 'admin');
    const r = await adminPost('tenants', {}, id, 'admin');
    if (!current()) return;
    note(id, 'admin', r, r.ok ? plural(r.tenants.length, 'tenant') : '');
    if (!r.ok) return;
    setTenants(r.tenants);
    const r2 = await adminPost('namespaces', { tenant }, id, 'admin');
    if (!current()) return;
    if (r2.ok) setNamespaces(r2.namespaces);
    else note(id, 'admin', r2, '');
  };

  const pickTenant = async (t: string) => {
    const id = active.id;
    setTenant(t);
    working(id, 'admin', 'Loading namespaces…');
    const current = asking(id, 'admin');
    const r = await adminPost('namespaces', { tenant: t }, id, 'admin');
    if (!current()) return;
    note(id, 'admin', r, r.ok ? `${plural(r.namespaces.length, 'namespace')} in ${t}` : '');
    if (!r.ok) return;
    setNamespaces(r.namespaces);
    if (!r.namespaces.includes(namespace)) setNamespace(r.namespaces[0] ?? 'default');
  };

  const listTopics = async () => {
    const id = active.id;
    working(id, 'admin', 'Listing topics…');
    const current = asking(id, 'admin');
    const r = await adminPost('topics', { tenant, namespace }, id, 'admin');
    if (!current()) return;
    note(id, 'admin', r, r.ok ? `${plural(r.topics.length, 'topic')} in ${tenant}/${namespace}` : '');
    if (!r.ok) return;
    setTopics(r.topics);
    setPartitionedTopics(r.partitioned ?? []);
  };

  const loadSubs = async () => {
    const id = active.id;
    const topic = active.topic.trim();
    patchRun(id, () => ({ subs: null }));
    working(id, 'subs', 'Loading subscriptions…');
    const current = asking(id, 'subs');
    const r = await adminPost('subs', { topic }, id, 'subs');
    if (!current() || !stillOn(id, topic)) return;
    note(id, 'subs', r, r.ok ? `${plural(r.subs.length, 'subscription')}${r.partitions ? ` · across ${plural(r.partitions, 'partition')}` : ''}` : '');
    if (r.ok) patchRun(id, () => ({ subs: r.subs, partitions: r.partitions }));
  };

  const armed = useArmedConfirm();

  const skipBacklog = async (sub: string) => {
    armed.disarm();
    const id = active.id;
    const topic = active.topic.trim();
    working(id, 'subs', `Clearing the backlog of ${sub}…`);
    const current = asking(id, 'subs');
    const r = await adminPost('sub-skip', { topic, sub }, id, 'subs');
    if (!current() || !stillOn(id, topic)) return;
    note(id, 'subs', r, `Backlog cleared for ${sub}`);
    if (r.ok) loadSubs();
  };

  const deleteSub = async (sub: string) => {
    armed.disarm();
    const id = active.id;
    const topic = active.topic.trim();
    working(id, 'subs', `Deleting ${sub}…`);
    const current = asking(id, 'subs');
    const r = await adminPost('sub-delete', { topic, sub }, id, 'subs');
    if (!current() || !stillOn(id, topic)) return;
    note(id, 'subs', r, `Deleted ${sub}`);
    if (r.ok) loadSubs();
  };

  // where those two act, named by their confirmation; in production it is a dialog, in red
  const adminAt = targetOf(adminUrl);
  const prodHere = [pickedConn, adminUrl, conn.serviceUrl].some(looksProd);
  const skipClick = (s: SubRow) => {
    const confirm = `skip ${plural(s.backlog, 'message')}`;
    if (prodHere)
      return setSubAsk({
        title: `Clear the backlog of ${s.name}?`,
        confirm: `S${confirm.slice(1)}`,
        what: `${plural(s.backlog, 'message')} waiting for ${s.name} on ${active.topic.trim()} will never be delivered to it.`,
        run: () => void skipBacklog(s.name),
      });
    return armed.isArmed(`skip:${s.name}`) ? void skipBacklog(s.name) : armed.arm(`skip:${s.name}`);
  };
  const deleteClick = (s: SubRow) => {
    if (prodHere)
      return setSubAsk({
        title: `Delete the subscription ${s.name}?`,
        confirm: 'Delete it',
        what: `${s.name} on ${active.topic.trim()} is removed, with its place in the topic and its backlog (${plural(s.backlog, 'message')}).`,
        run: () => void deleteSub(s.name),
      });
    return armed.isArmed(`del:${s.name}`) ? void deleteSub(s.name) : armed.arm(`del:${s.name}`);
  };

  const doPeek = async () => {
    const id = active.id;
    const topic = active.topic.trim();
    const from = peekPos;
    patchRun(id, () => ({ peeked: null, peekWarning: '', peekNote: '' }));
    working(id, 'peek', 'Peeking…');
    const current = asking(id, 'peek');
    const r = await adminPost('peek', { topic, position: from, count: Number(peekCount) || 5 }, id, 'peek');
    if (!current() || !stillOn(id, topic)) return;
    note(id, 'peek', r, r.ok ? `${plural(r.messages.length, 'message')} peeked${r.partitions ? ` from ${plural(r.partitions, 'partition')}` : ''}, nothing consumed` : '');
    if (r.ok) patchRun(id, () => ({ peeked: r.messages, peekFrom: from, peekWarning: r.warning ?? '', peekNote: r.note ?? '', partitions: r.partitions }));
  };

  const loadStats = async () => {
    const id = active.id;
    const topic = active.topic.trim();
    if (!topic) return;
    patchRun(id, () => ({ stats: undefined }));
    working(id, 'stats', 'Loading stats…');
    const current = asking(id, 'stats');
    const r = await adminPost('stats', { topic }, id, 'stats');
    if (!current() || !stillOn(id, topic)) return;
    note(id, 'stats', r, r.partitions ? `Stats loaded · ${plural(r.partitions, 'partition')} added together` : 'Stats loaded');
    if (r.ok) patchRun(id, () => ({ stats: r.stats, partitions: r.partitions }));
  };

  const persistConns = (next: PulsarConnConfig[]) => {
    setConns(next);
    localStorage.setItem(LS_CONNS, JSON.stringify(next));
  };
  const applyConn = (name: string) => {
    setPickedConn(name);
    armed.disarm();
    const c = conns.find((x) => x.name === name);
    if (c) {
      setConn({ ...EMPTY, ...c });
      // a connection saved before admin URLs were saved with it keeps the one in use
      if (c.adminUrl !== undefined) setAdminUrl(c.adminUrl);
    }
  };
  // still on the default broker with connections saved: the first saved one, as if picked; one
  // in use that is saved is named in the picker
  useEffect(() => {
    if (pickedConn || !conns.length) return;
    const same = conns.find((c) => c.serviceUrl === conn.serviceUrl);
    if (same) setPickedConn(same.name);
    else if (conn.serviceUrl === EMPTY.serviceUrl) applyConn(conns[0].name);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const [flashMsg, flash] = useFlash();

  const deleteConn = () => {
    persistConns(conns.filter((c) => c.name !== pickedConn));
    setPickedConn('');
    armed.disarm();
  };

  // a line that is not `name: value`, or a name typed twice, blocks Publish rather than going
  // missing from what is sent
  const propsRead = parsePairs(active.props, { what: 'Properties', unique: true });

  const run = runs[active.id] ?? NO_RUN;
  const outcomes = run.outcomes;
  const publishing = !!outcomes.produce?.busy;
  const delayText = active.delayMs.trim();
  const delayBad = delayText !== '' && !/^\d+$/.test(delayText);
  const topicSet = !!active.topic.trim();
  const publishBlock = !topicSet
    ? 'Enter a topic first.'
    : delayBad
      ? 'Deliver after is a whole number of milliseconds, or blank.'
      : propsRead.problems.length
        ? `${propsRead.problems[0]}.`
        : '';

  // ── publishing: a second click where a slip would cost ───────────────────
  const savedNow = conns.find((c) => c.name === pickedConn);
  const aiConn = active.ai ? conns.find((c) => c.name === active.ai!.conn) : undefined;
  const sameAsSaved =
    !!savedNow &&
    savedNow.serviceUrl === conn.serviceUrl &&
    savedNow.authType === conn.authType &&
    (savedNow.token ?? '') === (conn.token ?? '') &&
    JSON.stringify(savedNow.oauth ?? null) === JSON.stringify(conn.oauth ?? null);
  const publishRisks: string[] = [];
  if (!isLoopback(conn.serviceUrl) && !sameAsSaved) publishRisks.push('this connection is not saved as it is now');
  if (looksProd(pickedConn) || looksProd(conn.serviceUrl)) publishRisks.push('its name or service URL says production');
  if (active.ai && aiConn && aiConn.serviceUrl.trim() !== conn.serviceUrl.trim()) publishRisks.push(`this is not ${active.ai.conn}'s broker`);

  const produce = async () => {
    const id = active.id;
    const topic = active.topic.trim();
    if (publishBlock || publishing) return;
    armed.disarm();
    working(id, 'produce', 'Publishing…');
    patchRun(id, () => ({ published: undefined }));
    const current = asking(id, 'produce');
    const r = await call(
      'produce',
      {
        conn,
        topic,
        payload: active.payload,
        payloadBase64: !!active.payloadBase64,
        properties: Object.fromEntries(propsRead.pairs),
        key: active.key,
        deliverAfterMs: delayText ? Number(delayText) : 0,
      },
      id,
      'produce',
    );
    if (r.cancelled) return void (current() && note(id, 'produce', r, ''));
    if (!stillOn(id, topic)) return;
    // the connection changed meanwhile: not shown as published there, but still told to the assistant
    if (current()) {
      note(id, 'produce', r, r.ok ? (r.messageId ? `Published · id ${r.messageId}` : 'Published · no id in the receipt') : '');
      if (r.ok && r.messageId) patchRun(id, () => ({ published: r.messageId }));
    }
    const tag = tabsRef.current.find((t) => t.id === id)?.ai;
    if (tag) {
      reportAiResult(tag, r.ok ? { published: true, topic, messageId: r.messageId ?? null } : { published: false, error: r.error });
      setTabs((ts) => ts.map((t) => (t.id === id ? { ...t, ai: undefined } : t)));
    }
  };
  /** Publish, or the first of two clicks where the target needs a second look. */
  const publishClick = () => {
    if (publishBlock || publishing) return;
    if (publishRisks.length && !armed.isArmed('publish')) {
      if (!armed.showsArmed('publish')) armed.arm('publish');
      return;
    }
    void produce();
  };
  const secrets = [conn.token, conn.oauth?.clientSecret].filter((s): s is string => !!s);

  // ── tab operations ─────────────────────────────────────────────────────────
  const tabLabel = (t: PTab) => {
    const leaf = t.topic.replace(/\/$/, '').split('/').pop();
    return leaf || 'new';
  };

  // right-column sub-tabs — Consume first (the primary probe action)
  const [rtab, setRtab] = useState<RTab>('consume');

  // a message the assistant prepares opens in a tab of its own, on its saved connection
  useAiPrepare(
    'pulsar',
    (tag, d: { connection: string; topic: string; value: string; valueBase64?: boolean; key?: string | null; headers?: Record<string, string>; deliverAfterMs?: number | null }) => {
      const c = conns.find((x) => x.name.toLowerCase() === d.connection.toLowerCase());
      if (!c) return reportAiResult(tag, { opened: false, error: `no saved connection named ${d.connection} in this window` });
      applyConn(c.name);
      const props = Object.entries(d.headers ?? {})
        .map(([k, v]) => `${k}: ${v}`)
        .join('\n');
      addTab({
        topic: d.topic,
        payload: d.value ?? '',
        payloadBase64: !!d.valueBase64,
        props,
        key: d.key ?? '',
        delayMs: d.deliverAfterMs ? String(d.deliverAfterMs) : '',
        ai: { ...tag, conn: c.name },
      });
      setRtab('produce');
    },
  );

  const activeState = stateOf(active.id);
  const cs = activeState?.s ?? 'idle';

  const needAdmin = !adminUrl.trim();
  const urlBad = !!conn.serviceUrl.trim() && !/^pulsar(\+ssl)?:\/\/\S/i.test(conn.serviceUrl.trim());
  // a typed subscription name joins a real subscription: Connect waits for the confirmation
  const typedSub = active.subscription.trim();
  const joinConfirmed = !!typedSub && joinOk[active.id] === typedSub;
  const protoBlock = !!(active.protoFile ?? '').trim() !== !!(active.protoType ?? '').trim() ? 'Give both the .proto file and the message type, or neither.' : '';
  const connectBlock = !topicSet ? 'Enter a topic first.' : typedSub && !joinConfirmed ? 'Tick the confirmation above first.' : protoBlock;
  const statsText = run.stats !== undefined ? JSON.stringify(run.stats, null, 2) : '';
  const subs = run.subs;
  const subExists = subs ? subs.some((x) => x.name === typedSub) : null;
  const joinWhat =
    subExists === true
      ? `joins the existing subscription ${typedSub}`
      : subExists === false
        ? `creates the subscription ${typedSub} on the broker, which stays after this tab disconnects,`
        : `joins the subscription ${typedSub} if it exists, or creates it on the broker,`;
  const peeked = run.peeked;
  const adminHint = needAdmin ? 'Set the Admin URL on the left first.' : !topicSet ? 'Enter a topic first.' : '';
  const tls = conn.serviceUrl.trim().startsWith('pulsar+ssl://') || adminUrl.trim().startsWith('https://');
  const authHint =
    conn.authType === 'oauth2'
      ? 'The broker and the admin API both sign in with a token from the issuer (client credentials).'
      : conn.authType === 'token'
        ? 'Sent to the broker and, as a bearer token, to the admin API.'
        : '';

  return (
    <div className="grpc-wrap">
      <ReqTabs
        tabs={tabs}
        activeId={activeId}
        ariaLabel="Pulsar tabs"
        label={tabLabel}
        title={(t) => t.topic}
        state={(t) => {
          const s = stateOf(t.id)?.s;
          return s === 'idle' ? undefined : s;
        }}
        onSelect={setActiveId}
        onClose={closeTab}
        onAdd={() => addTab()}
        addTitle="New tab with the same connection"
      />
      {subAsk && (
        <ConfirmChange
          title={subAsk.title}
          where={[pickedConn, adminAt].filter(Boolean).join(' · ')}
          prod
          confirm={subAsk.confirm}
          onConfirm={() => {
            setSubAsk(null);
            subAsk.run();
          }}
          onCancel={() => setSubAsk(null)}
        >
          <p className="confirm-what">{subAsk.what}</p>
        </ConfirmChange>
      )}

      <Halves>
        <div className="left">
          <PanelHead title="Pulsar" badge="pulsar-rs" tagline="Connect to a broker, then consume, publish, peek or inspect a topic. Each tab is its own consumer." />
          {active.ai && (
            <AiNote tag={active.ai}>
              For {active.ai.conn}: it publishes to {conn.serviceUrl || 'no service URL yet'}
              {aiConn?.serviceUrl !== conn.serviceUrl ? ` (the broker in use now, not ${active.ai.conn}'s)` : ''}. Check the message, then Publish;
              the assistant reads how it went.
            </AiNote>
          )}

          <div className="saved-bar">
            <select value={pickedConn} aria-label="Saved connections" onChange={(e) => applyConn(e.target.value)}>
              <option value="">{conns.length ? 'Open a saved connection…' : 'No saved connections yet'}</option>
              {conns.map((c) => (
                <option key={c.name} value={c.name}>
                  {c.name}
                  {c.aiRead ? ' (AI can read)' : ''}
                </option>
              ))}
            </select>
            <SaveAs
              existing={conns.map((c) => c.name)}
              current={pickedConn}
              canSave={() => (conn.serviceUrl?.trim() ? null : 'Enter a service URL first')}
              onSave={(name) => {
                // saving again under the same name keeps whether the assistant may read through it,
                // as long as it still points at the same broker and admin API (its token goes to
                // both); another starts unticked
                const old = conns.find((x) => x.name === name);
                const same = old?.serviceUrl.trim() === conn.serviceUrl.trim() && (old?.adminUrl ?? '').trim() === adminUrl.trim();
                const c = { ...conn, name, adminUrl: adminUrl.trim(), aiRead: same ? old!.aiRead : undefined };
                persistConns([...conns.filter((x) => x.name !== name), c]);
                setConn(c);
                setPickedConn(name);
                return `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            <button
              className="btn-secondary btn-danger"
              disabled={!pickedConn}
              title={pickedConn ? `Delete the saved connection ${pickedConn}` : undefined}
              onClick={() => (armed.isArmed('delete') ? deleteConn() : armed.arm('delete'))}
              onMouseLeave={armed.disarm}
              onBlur={armed.disarm}
            >
              {armed.showsArmed('delete') ? confirmLabel('delete') : 'Delete'}
            </button>
          </div>
          {pickedConn && conns.some((c) => c.name === pickedConn) && (
            <AiReadToggle
              name={pickedConn}
              checked={!!savedNow?.aiRead}
              onChange={(on) => persistConns(conns.map((c) => (c.name === pickedConn ? { ...c, aiRead: on } : c)))}
              offHint="The assistant cannot read here on its own. A message it prepares you publish, and it learns only how that went."
            />
          )}
          {flashMsg && <div className="toast">{flashMsg}</div>}

          <Section title="Broker" hint="Shared by every tab in this panel.">
            <label className="field-first" htmlFor="pulsar-service-url">
              Service URL
            </label>
            <LongField url id="pulsar-service-url" aria-invalid={urlBad} value={conn.serviceUrl} spellCheck={false} placeholder="pulsar://localhost:6650" onChange={(v) => setC('serviceUrl', v)} />
            {/* said as it is typed, as Connect and Publish would refuse it */}
            <div className={`hint ${urlBad ? 'text-bad' : ''}`}>
              {urlBad ? 'A service URL starts with ' : ''}
              <code>pulsar://host:6650</code> or <code>pulsar+ssl://host:6651</code>.
            </div>

            <label id="pulsar-auth-label">Auth</label>
            <div className="seg" role="group" aria-label="Auth">
              {(['none', 'token', 'oauth2'] as const).map((t) => (
                <button type="button" key={t} className={conn.authType === t ? 'on' : ''} aria-pressed={conn.authType === t} onClick={() => setC('authType', t)}>
                  {t === 'none' ? 'None' : t === 'token' ? 'Token' : 'OAuth2'}
                </button>
              ))}
            </div>
            {conn.authType === 'token' && (
              <div className="mt-2">
                <SecretField secret multiline ariaLabel="Token" placeholder="eyJhbGciOi…" value={conn.token ?? ''} onChange={(v) => setC('token', v)} />
              </div>
            )}
            {conn.authType === 'oauth2' && (
              <>
                <label htmlFor="pulsar-issuer">Issuer URL</label>
                <LongField url id="pulsar-issuer" value={conn.oauth!.issuerUrl} spellCheck={false} onChange={(v) => setC('oauth', { ...conn.oauth!, issuerUrl: v })} />
                <div className="conn-row">
                  <div className="grow">
                    <label htmlFor="pulsar-client-id">Client ID</label>
                    <LongField id="pulsar-client-id" value={conn.oauth!.clientId} spellCheck={false} onChange={(v) => setC('oauth', { ...conn.oauth!, clientId: v })} />
                  </div>
                  <div className="grow">
                    <label htmlFor="pulsar-client-secret">Client secret</label>
                    <input id="pulsar-client-secret" type="password" value={conn.oauth!.clientSecret} onChange={(e) => setC('oauth', { ...conn.oauth!, clientSecret: e.target.value })} />
                  </div>
                </div>
                <label htmlFor="pulsar-audience">Audience</label>
                <LongField id="pulsar-audience" value={conn.oauth!.audience} spellCheck={false} onChange={(v) => setC('oauth', { ...conn.oauth!, audience: v })} />
              </>
            )}
            {authHint && <div className="hint">{authHint}</div>}
            {tls && (
              <div className="refl-box">
                <label className="field-first" htmlFor="pulsar-tls-ca">
                  CA certificate file
                </label>
                <LongField id="pulsar-tls-ca" value={conn.tlsCaPath ?? ''} spellCheck={false} placeholder="blank: this machine's CA bundle" onChange={(v) => setC('tlsCaPath', v)} />
                <div className="hint">A PEM file on the machine running Conduit: the CA that signed the broker's (and the admin API's) certificate.</div>
                <label className="check mt-2">
                  <input type="checkbox" checked={!!conn.tlsAllowInsecure} onChange={(e) => setC('tlsAllowInsecure', e.target.checked)} />
                  Skip certificate verification (insecure)
                </label>
                {conn.tlsAllowInsecure && (
                  <div className="hint text-warn">Any certificate is accepted, so a machine in the middle can read and change the traffic. Use it only against a test cluster.</div>
                )}
              </div>
            )}
          </Section>

          <Section title="Admin API" hint="Optional. Lists topics and enables Subscriptions, Peek and Stats. Saved with the connection.">
            <div className="row row-tight">
              <LongField url className="grow" value={adminUrl} spellCheck={false} aria-label="Admin URL" placeholder="http://localhost:8080" onChange={setAdminUrl} />
              {outcomes.admin?.busy ? (
                <button className="btn-secondary" title="Stop waiting for the admin API" onClick={() => cancelOp(active.id, 'admin')}>
                  Cancel
                </button>
              ) : (
                <button className="btn-secondary" disabled={needAdmin} onClick={loadTenants}>
                  Load tenants
                </button>
              )}
            </div>
            <label id="pulsar-tenant-ns">Tenant / namespace</label>
            <div className="row">
              <select value={tenant} aria-label="Tenant" onChange={(e) => pickTenant(e.target.value)}>
                {!tenants.includes(tenant) && <option value={tenant}>{tenant}</option>}
                {tenants.map((t) => (
                  <option key={t} value={t}>
                    {t}
                  </option>
                ))}
              </select>
              <select value={namespace} aria-label="Namespace" onChange={(e) => setNamespace(e.target.value)}>
                {!namespaces.includes(namespace) && <option value={namespace}>{namespace}</option>}
                {namespaces.map((n) => (
                  <option key={n} value={n}>
                    {n}
                  </option>
                ))}
              </select>
              <button className="btn-secondary" disabled={needAdmin || !!outcomes.admin?.busy} onClick={listTopics}>
                {outcomes.admin?.busy ? 'Listing…' : 'List topics'}
              </button>
            </div>
            {needAdmin && <div className="hint">Enter the Admin URL first.</div>}
            <OutcomeView o={outcomes.admin} secrets={secrets} />
            {topics.length > 0 && (
              <div className="keylist">
                {topics.map((t) => (
                  <button
                    type="button"
                    key={t}
                    className={`keyrow ${t === active.topic ? 'keyrow-active' : ''}`}
                    title="Use this topic in the current tab"
                    aria-pressed={t === active.topic}
                    onClick={() => editConsumeField('topic', t)}
                  >
                    <span className="kname" title={t}>
                      {t}
                    </span>
                    {partitionedTopics.includes(t) && <span className="badge">partitioned</span>}
                  </button>
                ))}
              </div>
            )}
          </Section>
        </div>

        <div className="right">
          <label className="field-first" htmlFor="pulsar-topic">
            Topic <span className="count">(this tab)</span>
          </label>
          <LongField url id="pulsar-topic" suggestions={topics} value={active.topic} spellCheck={false} onChange={(v) => editConsumeField('topic', v)} placeholder={`${TOPIC_PREFIX}my-topic`} />

          <ViewTabs idPrefix="pulsar" ariaLabel="Pulsar view" views={RTABS} value={rtab} onChange={setRtab} live={isConsuming ? 'consume' : undefined} />

          <div hidden={rtab !== 'produce'} role="tabpanel" id="pulsar-view-produce" aria-labelledby="pulsar-tab-produce">
            <label className="field-first" htmlFor="pulsar-payload">
              Payload
            </label>
            <textarea
              id="pulsar-payload"
              rows={7}
              value={active.payload}
              spellCheck={false}
              placeholder={active.payloadBase64 ? 'The bytes as base64, e.g. /wAQ' : '{"event":"order-created"}'}
              onChange={(e) => setA('payload', e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                  e.preventDefault();
                  publishClick();
                }
              }}
            />
            <div className="inline">
              <label className="check m-0" title="The payload is the base64 of the bytes to send: binary data">
                <input type="checkbox" checked={!!active.payloadBase64} onChange={(e) => setA('payloadBase64', e.target.checked)} />
                Base64
              </label>
              <span className="hint m-0">{active.payloadBase64 ? 'Sent as the bytes it decodes to.' : 'JSON or plain text.'}</span>
            </div>
            <label htmlFor="pulsar-props">Properties</label>
            <textarea
              id="pulsar-props"
              rows={2}
              value={active.props}
              spellCheck={false}
              placeholder="source: conduit"
              aria-invalid={propsRead.problems.length > 0}
              onChange={(e) => setA('props', e.target.value)}
            />
            <div className={`hint ${propsRead.problems.length ? 'text-bad' : ''}`}>
              {propsRead.problems.length ? (
                propsRead.problems.join('. ') + '.'
              ) : (
                <>
                  Per-message metadata, one <code>name: value</code> per line.
                </>
              )}
            </div>
            <div className="conn-row">
              <div className="grow">
                <label htmlFor="pulsar-key">Key</label>
                <LongField id="pulsar-key" value={active.key} spellCheck={false} placeholder="order-123" onChange={(v) => setA('key', v)} />
              </div>
              <div className="w-md">
                <label htmlFor="pulsar-delay">Deliver after (ms)</label>
                <input id="pulsar-delay" value={active.delayMs} inputMode="numeric" placeholder="blank = now" aria-invalid={delayBad} onChange={(e) => setA('delayMs', e.target.value)} />
              </div>
            </div>
            <div className={`hint ${delayBad ? 'text-bad' : ''}`}>
              {delayBad ? (
                'Deliver after is a whole number of milliseconds, or blank.'
              ) : (
                <>
                  Key routes the message and orders Key_Shared consumers.
                  {Number(delayText) > 0 && ' Delayed messages are only honoured by Shared and Key_Shared subscriptions.'}
                </>
              )}
            </div>
            <div className="inline mt-3">
              {publishing ? (
                <button className="btn-secondary" title="Stop waiting for the broker" onClick={() => cancelOp(active.id, 'produce')}>
                  Cancel
                </button>
              ) : (
                <button
                  className={armed.showsArmed('publish') ? 'btn-primary btn-danger' : 'btn-primary'}
                  disabled={!!publishBlock}
                  title={publishBlock || undefined}
                  onClick={publishClick}
                  onMouseLeave={armed.disarm}
                  onBlur={armed.disarm}
                >
                  {armed.showsArmed('publish') ? confirmLabel('publish', conn.serviceUrl.trim()) : 'Publish'}
                </button>
              )}
              <span className={`hint m-0 ${publishRisks.length && !publishBlock ? 'text-warn' : ''}`}>
                {publishBlock ||
                  (publishRisks.length ? (
                    <>
                      To {conn.serviceUrl.trim()}: {publishRisks.join('; ')}. {armed.showsArmed('publish') ? '' : 'Publish asks twice.'}
                    </>
                  ) : (
                    <>
                      <kbd>{SEND_KEY}</kbd> in the payload also publishes
                    </>
                  ))}
              </span>
            </div>
            <OutcomeView o={outcomes.produce} secrets={secrets} />
            {run.published && outcomes.produce?.ok && !outcomes.produce.busy && (
              <div className="result-bar">
                <span className="spacer" />
                <CopyButton text={run.published} label="Copy message ID" />
              </div>
            )}
          </div>

          <div hidden={rtab !== 'subs'} role="tabpanel" id="pulsar-view-subs" aria-labelledby="pulsar-tab-subs">
            <div className="inline">
              {outcomes.subs?.busy ? (
                <button className="btn-secondary" onClick={() => cancelOp(active.id, 'subs')}>
                  Cancel
                </button>
              ) : (
                <button className="btn-secondary" disabled={!!adminHint} onClick={loadSubs}>
                  Load subscriptions
                </button>
              )}
              <span className="hint m-0">{adminHint || 'Who consumes this topic, and how far behind they are.'}</span>
            </div>
            <OutcomeView o={outcomes.subs} secrets={secrets} />
            {subs && subs.length === 0 && (
              <Empty
                className="mt-3"
                compact
                title="No subscriptions yet"
                hint={
                  <>
                    Nothing is subscribed to this topic. Press <kbd>Connect</kbd> on the Consume tab, then load again.
                  </>
                }
              />
            )}
            {!subs && !outcomes.subs?.busy && (
              <Empty
                className="mt-3"
                compact
                title="No subscriptions loaded yet"
                hint={
                  <>
                    Press <kbd>Load subscriptions</kbd> to see consumers and backlog.
                  </>
                }
              />
            )}
            {subs && subs.length > 0 && (
              <div className="table-scroll mt-3">
                <table className="rtable">
                  <thead>
                    <tr>
                      <th>subscription</th>
                      <th>type</th>
                      <th>backlog</th>
                      <th>consumers</th>
                      <th>rate out</th>
                      <th>last consumed</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    {subs.map((s) => (
                      <tr key={s.name}>
                        <td>{s.name}</td>
                        <td>{s.type}</td>
                        <td className={s.backlog > 0 ? 'text-warn' : undefined}>{s.backlog}</td>
                        <td className={s.consumers === 0 ? 'text-bad' : undefined}>{s.consumers}</td>
                        <td>{s.msgRateOut}/s</td>
                        <td>{s.lastConsumedTimestamp ? fmtWhen(s.lastConsumedTimestamp) : '-'}</td>
                        <td className="nowrap">
                          <button
                            className="btn-secondary btn-sm btn-danger"
                            title={`Skip the whole backlog (${plural(s.backlog, 'message')}) for ${s.name}: those messages are never delivered to it`}
                            onClick={() => skipClick(s)}
                            onMouseLeave={armed.disarm}
                            onBlur={armed.disarm}
                          >
                            {armed.showsArmed(`skip:${s.name}`) ? confirmLabel(`skip ${plural(s.backlog, 'message')}`, adminAt) : 'Clear backlog'}
                          </button>{' '}
                          <button
                            className="btn-secondary btn-sm btn-danger"
                            title={`Delete subscription ${s.name}; fails if consumers are still connected`}
                            onClick={() => deleteClick(s)}
                            onMouseLeave={armed.disarm}
                            onBlur={armed.disarm}
                          >
                            {armed.showsArmed(`del:${s.name}`) ? confirmLabel('delete', adminAt) : 'Delete'}
                          </button>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
            {subs && subs.length > 0 && (
              <div className="hint mt-2">
                Backlog above 0 with no consumers means nobody is reading (stuck or not deployed). A high backlog with consumers attached means they
                are too slow.{run.partitions ? ` A partitioned topic: its ${run.partitions} partitions added together.` : ''}
              </div>
            )}
          </div>

          <div hidden={rtab !== 'peek'} role="tabpanel" id="pulsar-view-peek" aria-labelledby="pulsar-tab-peek">
            <div className="row">
              <select className="w-sm" value={peekPos} aria-label="Peek from" onChange={(e) => setPeekPos(e.target.value as 'latest' | 'earliest')} title="Read from the newest or the oldest end">
                <option value="latest">latest</option>
                <option value="earliest">earliest</option>
              </select>
              <input className="w-xs" value={peekCount} inputMode="numeric" aria-label="How many messages to peek" title="How many messages to read (max 20)" onChange={(e) => setPeekCount(e.target.value)} />
              {outcomes.peek?.busy ? (
                <button className="btn-secondary" onClick={() => cancelOp(active.id, 'peek')}>
                  Cancel
                </button>
              ) : (
                <button className="btn-secondary" disabled={!!adminHint} onClick={doPeek}>
                  Peek
                </button>
              )}
              <span className="hint grow">{adminHint || 'Reads without consuming: nothing is acked and no subscription is touched.'}</span>
            </div>
            <OutcomeView o={outcomes.peek} secrets={secrets} />
            {run.peekWarning && <div className="text-warn break mt-2">{run.peekWarning}</div>}
            {run.peekNote && peeked && peeked.length > 0 && <div className="hint break mt-2">{run.peekNote}</div>}
            {!peeked && !outcomes.peek?.busy && (
              <Empty
                className="mt-3"
                compact
                title="No messages peeked yet"
                hint={
                  <>
                    Choose an end of the topic and press <kbd>Peek</kbd>.
                  </>
                }
              />
            )}
            {peeked && peeked.length === 0 && (
              <Empty
                className="mt-3"
                compact
                title="No messages yet"
                hint={
                  <>
                    No messages are retained on this topic. Press <kbd>Publish</kbd> on the Publish tab, then peek again.
                  </>
                }
              />
            )}
            {peeked && peeked.length > 0 && (
              <>
                <div className="feed-head">
                  <span className="count">{plural(peeked.length, 'message')} peeked</span>
                  <span className="spacer" />
                  <button className="btn-ghost btn-sm" title="Save the peeked messages as a JSON file" onClick={() => downloadJson('pulsar', 'peek', peeked)}>
                    Export JSON
                  </button>
                </div>
                <div className="feed">
                  {peeked.map((m, i) => (
                    <FeedRow
                      key={`${m.partition ?? ''}|${m.pos}|${m.batchIndex ?? ''}|${i}`}
                      channel={[
                        `#${m.pos} from ${run.peekFrom ?? 'latest'}`,
                        m.partition != null ? `partition ${m.partition}` : '',
                        m.messageId ?? '',
                        m.batchIndex != null ? `message ${m.batchIndex + 1} of a batch of ${m.batchSize}` : m.batchSize ? `batch of ${m.batchSize}` : '',
                      ]
                        .filter(Boolean)
                        .join(' · ')}
                      at={m.publishTime ?? undefined}
                      text={m.payload}
                      pretty={m.payloadEncoding !== 'base64'}
                      meta={msgMeta(m)}
                      copy
                      clip
                    />
                  ))}
                </div>
              </>
            )}
          </div>

          <div hidden={rtab !== 'consume'} role="tabpanel" id="pulsar-view-consume" aria-labelledby="pulsar-tab-consume">
            <div className="row">
              <LongField className="grow min-field" placeholder="subscription (blank = new, unique)" aria-label="Subscription name" value={active.subscription} onChange={(v) => editConsumeField('subscription', v)} />
              <select className="w-sm" value={active.subType} aria-label="Subscription type" onChange={(e) => editConsumeField('subType', e.target.value)} title="Subscription type">
                <option>Exclusive</option>
                <option>Shared</option>
                <option>Failover</option>
                <option>KeyShared</option>
              </select>
              <select className="w-sm" value={active.position} aria-label="Start position" onChange={(e) => editConsumeField('position', e.target.value)} title="Where the subscription starts reading">
                <option value="latest">latest</option>
                <option value="earliest">earliest</option>
              </select>
              <ConnectButton state={activeState} consuming={isConsuming} connectBlock={connectBlock} onToggle={() => toggleConsume(active.id)} />
            </div>
            {typedSub && (
              <div className="mt-2">
                <div className="hint text-warn m-0">
                  This tab {joinWhat} and every message it receives is acked. With {active.subType === 'KeyShared' ? 'Key_Shared' : active.subType}
                  {active.subType === 'Exclusive'
                    ? ' it fails if a consumer is already attached; if none is, the messages it acks are gone from that subscription for good.'
                    : ', the broker splits messages between this tab and the live consumers: what this tab takes, they never get.'}
                </div>
                <label className="check" htmlFor="pulsar-join-ok">
                  <input
                    id="pulsar-join-ok"
                    type="checkbox"
                    checked={joinConfirmed}
                    onChange={(e) => {
                      if (streaming(active.id)) toggleConsume(active.id);
                      setJoinOk((m) => ({ ...m, [active.id]: e.target.checked ? typedSub : '' }));
                    }}
                  />
                  I understand this {joinWhat.replace(/,$/, '')} and acks the messages it receives
                </label>
              </div>
            )}
            <button type="button" className="disclosure mt-2" aria-expanded={protoOpen} onClick={() => setProtoOpen((o) => !o)}>
              <span className={`caret ${protoOpen ? 'open' : ''}`} aria-hidden>
                ▶
              </span>
              Decode payloads as Protobuf
              {(active.protoType ?? '').trim() && <span className="count">({(active.protoType ?? '').trim()})</span>}
            </button>
            {protoOpen && (
              <div className="refl-box">
                <div className="conn-row mt-0">
                  <div className="grow">
                    <label className="field-first" htmlFor="pulsar-proto-file">
                      .proto file
                    </label>
                    <LongField id="pulsar-proto-file" value={active.protoFile ?? ''} spellCheck={false} placeholder="~/proto/orders.proto" onChange={(v) => editConsumeField('protoFile', v)} />
                  </div>
                  <div className="grow">
                    <label className="field-first" htmlFor="pulsar-proto-type">
                      Message type
                    </label>
                    <LongField id="pulsar-proto-type" value={active.protoType ?? ''} spellCheck={false} placeholder="shop.OrderCreated" onChange={(v) => editConsumeField('protoType', v)} />
                  </div>
                </div>
                <div className="hint">Binary payloads are shown as that message in JSON; the Schema Registry framing is taken off first. Its imports are looked for next to it.</div>
              </div>
            )}
            <StreamStatus state={activeState} consuming={isConsuming} connectBlock={connectBlock} secrets={secrets} />
            <LiveFeed<PMsg>
              system="pulsar"
              noun="message"
              entries={rawFeed}
              dropped={fell}
              filter={active.filter}
              onFilter={(v) => setA('filter', v)}
              match={matchesFilter}
              record={(m) => (
                <FeedRow
                  key={`${m.at}|${m.topic ?? ''}|${m.messageId}`}
                  channel={m.topic && m.topic !== active.topic.trim() ? `${m.messageId} · ${m.topic}` : m.messageId}
                  at={m.at}
                  text={m.payload}
                  pretty={m.payloadEncoding !== 'base64'}
                  meta={msgMeta(m)}
                  copy
                  clip
                />
              )}
              emptyHint={
                cs === 'live' ? (
                  <>
                    Connected. Messages published to this topic appear here; press <kbd>Publish</kbd> on the Publish tab to check the path end to end.
                  </>
                ) : (
                  <>
                    Set a topic such as <code>{TOPIC_PREFIX}my-topic</code> and press <kbd>Connect</kbd>.
                  </>
                )
              }
              // the filter only hides: every message was received and acked all the same
              notes={active.filter.trim() && <div className="hint">Only what is shown changes: every message is still received and acked.</div>}
              onClear={() => clearFeed(active.id)}
            />
          </div>

          <div hidden={rtab !== 'stats'} role="tabpanel" id="pulsar-view-stats" aria-labelledby="pulsar-tab-stats">
            <div className="inline">
              {outcomes.stats?.busy ? (
                <button className="btn-secondary" onClick={() => cancelOp(active.id, 'stats')}>
                  Cancel
                </button>
              ) : (
                <button className="btn-secondary" disabled={!!adminHint} onClick={loadStats}>
                  Load stats
                </button>
              )}
              <span className="hint m-0">{adminHint || 'Rates, backlog and subscriptions for this topic.'}</span>
              {statsText && (
                <button className="btn-ghost btn-sm spacer" title="Discard the loaded stats" onClick={() => patchRun(active.id, () => ({ stats: undefined }))}>
                  Clear
                </button>
              )}
            </div>
            <OutcomeView o={outcomes.stats} secrets={secrets} />
            {!statsText && !outcomes.stats?.busy && (
              <Empty
                className="mt-3"
                compact
                title="No stats yet"
                hint={
                  <>
                    Press <kbd>Load stats</kbd> for throughput and backlog counters.
                  </>
                }
              />
            )}
            {statsText && (
              <>
                <div className="result-bar">
                  <span className="spacer" />
                  <CopyButton text={statsText} label="Copy stats" />
                  <button className="btn-ghost btn-sm" title="Save the stats as a JSON file" onClick={() => downloadJson('pulsar', 'stats', run.stats)}>
                    Export JSON
                  </button>
                </div>
                <pre className="mt-2">{statsText}</pre>
              </>
            )}
          </div>
        </div>
      </Halves>
    </div>
  );
}
