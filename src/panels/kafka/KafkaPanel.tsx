import { Halves } from '../../components/Fold';
import { useEffect, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { SaveAs } from '../../components/SaveAs';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { AiReadToggle, Empty, FeedRow, LongField, PanelHead, ReqTabs, Section, persistLater } from '../../components/ui';
import { Outcome, OutcomeView } from '../../components/AttemptLog';
import type { AttemptError, AttemptLog } from '../../lib/types';
import { reportAiResult, useAiPrepare, type AiTag } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { looksProd } from '../../components/KubeTarget';
import { useStaleGuard } from '../../hooks/useStaleGuard';
import { fmtWhen, isFeedWarning, isLoopback, localInputToMs, type FeedNotice, type FeedWarning } from '../../lib/feed';
import { plural } from '../../lib/text';
import { dropKey, useStreamTabs } from '../streams/useStreamTabs';
import { ConnectButton, LiveFeed, StreamStatus } from '../streams/LiveFeed';
import { ViewTabs } from '../streams/ViewTabs';
import { parsePairs } from '../streams/pairs';

const SEND_KEY = navigator.platform.includes('Mac') ? '⌘↵' : 'Ctrl↵';

const LS_CONN = 'conduit.kafka.conn.v1';
const LS_CONNS = 'conduit.kafka.conns.v1';
const LS_TABS = 'conduit.kafka.tabs.v1';

// shared connection (all tabs use it — like the Pulsar panel)
const SASL_MECHANISMS = ['PLAIN', 'SCRAM-SHA-256', 'SCRAM-SHA-512'] as const;
type SaslMechanism = (typeof SASL_MECHANISMS)[number];
interface KConn {
  brokers: string;
  ssl: boolean;
  sslCaLocation: string;
  sslCertLocation: string;
  sslKeyLocation: string;
  sslSkipVerify: boolean;
  saslUser: string;
  saslPass: string;
  saslMechanism: SaslMechanism;
}
const CONN_DEFAULT: KConn = {
  brokers: 'localhost:9092',
  ssl: false,
  sslCaLocation: '',
  sslCertLocation: '',
  sslKeyLocation: '',
  sslSkipVerify: false,
  saslUser: '',
  saslPass: '',
  saslMechanism: 'PLAIN',
};
const LS_TOPICS = 'conduit.kafka.topics.v1';

function loadTopics(brokers: string): string[] {
  try {
    const all = JSON.parse(localStorage.getItem(LS_TOPICS) ?? '{}');
    const list = all?.[brokers.trim()];
    return Array.isArray(list) ? list : [];
  } catch {
    return [];
  }
}

function saveTopics(brokers: string, topics: string[]) {
  let all: Record<string, string[]> = {};
  try {
    all = JSON.parse(localStorage.getItem(LS_TOPICS) ?? '{}') || {};
  } catch {
    /* start over */
  }
  all[brokers.trim()] = topics;
  localStorage.setItem(LS_TOPICS, JSON.stringify(all));
}

/** The consumer's own retry of IPv6 localhost when the broker listens on IPv4 only. */
function isLoopbackV6Noise(w: string): boolean {
  return /BrokerTransportFailure/i.test(w) && /\[::1\]|(^|[^:])::1([^:\d]|$)/.test(w);
}

/** A topic only the cluster itself uses (`__consumer_offsets`, `_schemas`). */
const isInternal = (t: string) => t.startsWith('_');

interface SavedConn extends KConn {
  name: string;
  /** the AI assistant may wait for records through it */
  aiRead?: boolean;
}

/** Where a tab starts reading: now, the oldest retained record, a time, or one partition's offset. */
type StartAt = 'latest' | 'earliest' | 'time' | 'offset';

// per-tab: an independent consumer + producer against one topic
interface KTab {
  id: number;
  topic: string;
  group: string;
  start: StartAt;
  /** `start: time`: a datetime-local value (this machine's time) */
  startAt: string;
  startPartition: string;
  startOffset: string;
  /** decode values as this Protobuf message: a .proto file and the message's full name */
  protoFile: string;
  protoType: string;
  key: string;
  /** a partition chosen by hand; blank: the key picks it */
  partition: string;
  headers: string;
  value: string;
  /** publish a record with no value at all (a tombstone) */
  valueNull: boolean;
  /** the value is base64 of the bytes to send */
  valueBase64: boolean;
  /** a record the AI assistant prepared on the saved connection `conn`; kept (across a reload too) until it is published once */
  ai?: AiTag & { conn: string };
}
const NEW_TAB = (id: number, over: Partial<KTab> = {}): KTab => ({
  id,
  topic: '',
  group: '',
  start: 'latest',
  startAt: '',
  startPartition: '',
  startOffset: '',
  protoFile: '',
  protoType: '',
  key: '',
  partition: '',
  headers: '',
  value: '',
  valueNull: false,
  valueBase64: false,
  ...over,
});

/** A record's headers as they came: an ordered list of `[name, value]` (a name may repeat, a
 *  value may be null); older streams sent a map. */
type HeaderList = [string, string | null][];
interface Msg {
  at: string;
  partition: number;
  offset: number;
  /** ms since the epoch, and whether the producer (create) or the broker (logAppend) set it */
  timestamp?: number | null;
  timestampType?: 'create' | 'logAppend' | null;
  /** null: the record has no key; '' : an empty key */
  key: string | null;
  keyEncoding?: 'utf8' | 'base64' | null;
  keyNote?: string | null;
  headers?: HeaderList | Record<string, string>;
  payload: string | null;
  payloadEncoding?: 'utf8' | 'base64' | 'protobuf' | null;
  payloadNote?: string | null;
  schemaId?: number | null;
}
/** A line in the live feed: a record, a warning the consumer reported and carried on from, or a
 *  notice about the stream (the topic created, partitions added). */
type KFeed = Msg | FeedWarning | FeedNotice;
/** A tab's operation outcomes (memory only): never shown on another tab. */
type TabOutcomes = Partial<Record<'topics' | 'produce', Outcome>>;

interface Group {
  name: string;
  state: string;
  protocolType: string;
  members: { clientId: string; host: string; assigned: { topic: string; partitions: number[] }[] }[];
  topics: string[];
  /** 'committed': no live members, so the topics are those it committed offsets on */
  topicsFrom?: 'committed';
  /** why its topics are not known (not looked up, or the offsets could not be read) */
  topicsNote?: string;
}
interface LagRow {
  topic: string;
  partition: number;
  committed: number | null;
  low: number;
  high: number;
  lag: number;
  owner?: string | null;
}
interface Lag {
  group: string;
  state: string;
  partitions: LagRow[];
  totalLag: number;
  cut?: number | null;
  missingTopics?: string[];
}

const headerPairs = (h: Msg['headers']): HeaderList => (Array.isArray(h) ? h : Object.entries(h ?? {}));

/** How a record reads in the feed header: where it is, and its key (absent and empty differ). */
function recordChannel(m: Msg): string {
  const key = m.key === null ? 'no key' : m.key === '' ? 'key ""' : `key ${m.keyEncoding === 'base64' ? `(base64) ${m.key}` : m.key}`;
  return `p${m.partition} · offset ${m.offset} · ${key}`;
}

/** The metadata line under a record: its timestamp, headers, and any note about its bytes. */
function recordMeta(m: Msg): string | undefined {
  const parts: string[] = [];
  if (m.timestamp != null) {
    parts.push(`${m.timestampType === 'logAppend' ? 'log-append time' : 'create time'} ${fmtWhen(m.timestamp)}`);
  }
  const headers = headerPairs(m.headers);
  if (headers.length) {
    parts.push(headers.map(([k, v]) => `${k}: ${v === null ? '(null)' : v}`).join('  ·  '));
  }
  if (m.keyNote) parts.push(`key ${m.keyNote}`);
  if (m.payloadNote) parts.push(`value ${m.payloadNote}`);
  if (m.payload === null) parts.push('value is null (a tombstone)');
  return parts.length ? parts.join('  ·  ') : undefined;
}

/** The server's error event: a JSON failure (with detail and log) or a plain message. */
function parseStreamError(data: string | undefined): { msg?: string; detail?: AttemptError; log?: AttemptLog } {
  if (!data) return {};
  try {
    const v = JSON.parse(data);
    if (v && typeof v === 'object' && typeof v.error === 'string') return { msg: v.error, detail: v.detail, log: v.log };
  } catch {
    /* plain text */
  }
  return { msg: data };
}

/** Headers typed one `name: value` per line, in order: a name may come twice; a line that is not
 *  one blocks Publish rather than being left out. */
const parseHeaders = (text: string) => parsePairs(text, { what: 'Header', unique: false });
function loadJson<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}
function loadTabs(): { tabs: KTab[]; activeId: number } {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_TABS) ?? 'null');
    if (raw && Array.isArray(raw.tabs) && raw.tabs.length) {
      // a tab saved with "From beginning" before Start at existed starts at the earliest
      const tabs: KTab[] = raw.tabs.map((t: any, i: number) => {
        const { fromBeginning, ...rest } = t ?? {};
        return NEW_TAB(t.id ?? i + 1, { ...(fromBeginning && !t.start ? { start: 'earliest' as const } : {}), ...rest });
      });
      const activeId = tabs.some((t) => t.id === raw.activeId) ? raw.activeId : tabs[0].id;
      return { tabs, activeId };
    }
  } catch {
    /* fall through */
  }
  return { tabs: [NEW_TAB(1)], activeId: 1 };
}

type RTab = 'consume' | 'produce' | 'groups';
const RTABS: [RTab, string][] = [
  ['consume', 'Consume'],
  ['produce', 'Publish'],
  ['groups', 'Groups'],
];

export default function KafkaPanel() {
  const [conn, setConnState_] = useState<KConn>(() => ({ ...CONN_DEFAULT, ...loadJson(LS_CONN, {}) }));
  const [conns, setConns] = useState<SavedConn[]>(() => loadJson(LS_CONNS, []));
  // the saved connection in use, named in the picker
  const [picked, setPicked] = useState(() => conns.find((c) => c.brokers === conn.brokers)?.name ?? '');
  // still on the default brokers with connections saved: the first saved one, as if picked
  useEffect(() => {
    if (picked || !conns.length || conn.brokers !== CONN_DEFAULT.brokers) return;
    const { name, aiRead: _aiRead, ...saved } = conns[0];
    setPicked(name);
    setConnState_({ ...CONN_DEFAULT, ...saved });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const [topics, setTopics] = useState<string[]>(() => loadTopics(loadJson<Partial<KConn>>(LS_CONN, {}).brokers ?? CONN_DEFAULT.brokers));
  const [topicFilter, setTopicFilter] = useState('');
  const [showInternal, setShowInternal] = useState(false);
  const [outcomes, setOutcomes] = useState<Record<number, TabOutcomes>>({});
  const [rtab, setRtab] = useState<RTab>('consume');

  // the tabs, each its own consumer with a live feed
  const { tabs, setTabs, activeId, setActiveId, active, tabsRef, setA, addTab, closeTab, feed: allFeed, dropped: fell, consuming: isConsuming, stateOf, streaming, isOpen, toggleConsume, clearFeed } = useStreamTabs<
    KTab,
    KFeed
  >({
    system: 'kafka',
    storeKey: LS_TABS,
    load: loadTabs,
    newTab: NEW_TAB,
    canOpen: (t) => !!t.topic.trim(),
    open: (t, id) => {
      const group = t.group.trim();
      // a named group resumes from its committed offsets: a time or an offset is for reads without one
      const start = group && (t.start === 'time' || t.start === 'offset') ? 'latest' : t.start;
      // the settings (the SASL password among them) go in a POST; the stream's URL names only a ticket
      return post('consume-open', {
        cfg: cfg(),
        topic: t.topic.trim(),
        group,
        start,
        at: start === 'time' ? localInputToMs(t.startAt) : null,
        partition: start === 'offset' ? Number(t.startPartition) : null,
        offset: start === 'offset' ? Number(t.startOffset) : null,
        commit: !!group && commit[id] === group,
        confirmJoin: !!group && joinOk[id] === group,
        proto: { file: t.protoFile.trim(), type: t.protoType.trim() },
      });
    },
    // the consumer hit an error it recovers from by itself (a warning): say so and keep streaming
    frames: ['message', 'warning', 'notice'],
    failed: (data) => {
      const parsed = parseStreamError(data);
      const msg = parsed.msg || 'The connection failed before the brokers answered: check the brokers, SASL and SSL settings.';
      return { s: 'error', msg, detail: parsed.detail, log: parsed.log };
    },
    onClose: (id) => {
      setFeedFilter((m) => dropKey(m, id));
      setOutcomes((m) => dropKey(m, id));
      setCommit((m) => dropKey(m, id));
      setJoinOk((m) => dropKey(m, id));
    },
  });

  // per-tab runtime (memory only)
  const [feedFilter, setFeedFilter] = useState<Record<number, string>>({});
  // per tab: the named group whose offsets may be committed (valid only while the name is unchanged)
  const [commit, setCommit] = useState<Record<number, string>>({});
  // per tab: the named group the person agreed to join (valid only while the name is unchanged,
  // memory only, so a saved tab never rejoins a real group on one click after a restart)
  const [joinOk, setJoinOk] = useState<Record<number, string>>({});
  const [protoOpen, setProtoOpen] = useState(() => !!(active.protoFile || active.protoType));

  // consumer groups: of the connection, not of a tab
  const [groupList, setGroupList] = useState<Group[] | null>(null);
  const [groupFilter, setGroupFilter] = useState('');
  const [lag, setLag] = useState<Lag | null>(null);
  const [groupOutcome, setGroupOutcome] = useState<Outcome | undefined>();
  const [lagOutcome, setLagOutcome] = useState<Outcome | undefined>();
  const [lagGroup, setLagGroup] = useState('');
  // the topic the lag was measured on (the tab's topic then): another tab's is not this one's
  const [lagTopic, setLagTopic] = useState('');

  const armed = useArmedConfirm();

  const setConn = <K extends keyof KConn>(k: K, v: KConn[K]) => setConnState_((c) => ({ ...c, [k]: v }));
  // editing a consume param while live → stop so a stale consumer can't run on
  const editConsumeField = <K extends keyof KTab>(k: K, v: KTab[K]) => {
    if (isOpen(active.id)) toggleConsume(active.id);
    // a publish result for the old topic does not describe the new one
    if (k === 'topic' && v !== active.topic) setOutcome(active.id, 'produce', undefined);
    setA(k, v);
  };
  const setOutcome = (id: number, op: keyof TabOutcomes, o: Outcome | undefined) => setOutcomes((m) => ({ ...m, [id]: { ...m[id], [op]: o } }));
  /** The outcome of a call: `done` on success, the server's failure otherwise. */
  const settle = (r: { ok?: boolean; error?: string; durationMs?: number; detail?: AttemptError; log?: AttemptLog }, done: string): Outcome => ({
    ok: !!r.ok,
    text: r.ok ? done : r.error,
    ms: r.durationMs,
    detail: r.detail,
    log: r.log,
  });

  useEffect(() => persistLater(LS_CONN, () => JSON.stringify(conn)), [conn]);
  const guard = useStaleGuard({ brokers: conn.brokers }, () => {
    setTopics(loadTopics(conn.brokers));
    // another cluster's groups are not this one's, nor the lag measured there, what the tabs did
    // there, or the consent given to join a group and commit its offsets
    setOutcomes({});
    setCommit({});
    setJoinOk({});
    setGroupList(null);
    setLag(null);
    setLagGroup('');
    setLagTopic('');
    setGroupOutcome(undefined);
    setLagOutcome(undefined);
  });

  const persistConns = (next: SavedConn[]) => {
    setConns(next);
    localStorage.setItem(LS_CONNS, JSON.stringify(next));
  };

  const [flashMsg, flash] = useFlash();

  const cfgOf = (c: KConn) => ({
    brokers: c.brokers.trim(),
    ssl: c.ssl,
    sslCaLocation: c.ssl ? c.sslCaLocation.trim() : '',
    sslCertLocation: c.ssl ? c.sslCertLocation.trim() : '',
    sslKeyLocation: c.ssl ? c.sslKeyLocation.trim() : '',
    sslSkipVerify: c.ssl && c.sslSkipVerify,
    saslUser: c.saslUser,
    saslPass: c.saslPass,
    saslMechanism: c.saslMechanism,
  });
  const cfg = () => cfgOf(conn);
  const secrets = conn.saslPass ? [conn.saslPass] : [];

  const tabOutcomes = outcomes[active.id] ?? {};
  const listing = !!tabOutcomes.topics?.busy;
  const publishing = !!tabOutcomes.produce?.busy;
  const brokersSet = !!conn.brokers.trim();

  const aborts = useRef<Record<string, AbortController>>({});
  const cancelOp = (key: string) => aborts.current[key]?.abort();
  // never rejects: a network or non-JSON failure comes back as { ok:false, error }
  const post = (path: string, body: unknown, signal?: AbortSignal) =>
    fetch(`/api/kafka/${path}`, {
      method: 'POST',
      signal,
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    })
      .then((x) => x.json())
      .catch((e) => (signal?.aborted ? { ok: false, cancelled: true, error: 'Cancelled' } : { ok: false, error: String(e?.message ?? e) }));
  const startOp = (key: string) => {
    const ctl = new AbortController();
    aborts.current[key] = ctl;
    return ctl;
  };
  const opKey = (id: number, op: keyof TabOutcomes) => `${id}|${op}`;
  const endOp = (id: number, op: keyof TabOutcomes, r: { cancelled?: boolean }) => {
    delete aborts.current[opKey(id, op)];
    if (r.cancelled) setOutcome(id, op, { ok: false, text: 'Cancelled: the answer was not waited for.' });
    return !!r.cancelled;
  };

  const listTopics = async () => {
    const id = active.id;
    if (listing || !brokersSet) return;
    const brokers = conn.brokers;
    setOutcome(id, 'topics', { ok: true, busy: true, text: `Listing topics on ${brokers.trim()}…` });
    const ctl = startOp(opKey(id, 'topics'));
    const current = guard.begin('brokers', opKey(id, 'topics'));
    const r = await post('topics', cfg(), ctl.signal);
    // the brokers' own list is kept for them, shown or not
    if (r.ok) saveTopics(brokers, r.topics);
    if (!current()) return;
    if (endOp(id, 'topics', r)) return;
    setOutcome(id, 'topics', settle(r, r.ok ? plural(r.topics.length, 'topic') : ''));
    if (r.ok) setTopics(r.topics);
  };

  // ── publishing: a second click where a slip would cost ───────────────────
  const pickedConn = conns.find((c) => c.name === picked);
  const aiConn = active.ai ? conns.find((c) => c.name === active.ai!.conn) : undefined;
  const publishRisks: string[] = [];
  if (!isLoopback(conn.brokers) && !(pickedConn && JSON.stringify(cfgOf({ ...CONN_DEFAULT, ...pickedConn })) === JSON.stringify(cfg()))) {
    publishRisks.push('this connection is not saved as it is now');
  }
  if (looksProd(picked) || looksProd(conn.brokers)) publishRisks.push('its name or brokers say production');
  if (active.ai && aiConn && aiConn.brokers.trim() !== conn.brokers.trim()) publishRisks.push(`these are not ${active.ai.conn}'s brokers`);
  const partitionText = active.partition.trim();
  const partitionBad = partitionText !== '' && !/^\d+$/.test(partitionText);
  const headerRead = parseHeaders(active.headers);
  const publishBlock = !active.topic.trim()
    ? 'Enter a topic first.'
    : partitionBad
      ? 'The partition is a whole number, or blank.'
      : headerRead.problems.length
        ? `${headerRead.problems[0]}.`
        : '';

  const produce = async () => {
    const id = active.id;
    const topic = active.topic.trim();
    if (publishBlock || publishing) return;
    armed.disarm();
    setOutcome(id, 'produce', { ok: true, busy: true, text: `Publishing to ${topic}…` });
    const ctl = startOp(opKey(id, 'produce'));
    const current = guard.begin('brokers', opKey(id, 'produce'));
    const r = await post(
      'produce',
      {
        ...cfg(),
        topic,
        key: active.key,
        headers: headerRead.pairs,
        value: active.valueNull ? null : active.value,
        valueBase64: !active.valueNull && active.valueBase64,
        partition: partitionText === '' ? null : Number(partitionText),
      },
      ctl.signal,
    );
    if (current() && endOp(id, 'produce', r)) return;
    if (r.cancelled) return;
    // the tab moved to another topic meanwhile: this result is not about it
    if (tabsRef.current.find((t) => t.id === id)?.topic.trim() !== topic) return;
    // the brokers changed meanwhile: not shown as published there, but still told to the assistant
    if (current()) setOutcome(id, 'produce', settle(r, r.ok ? `Published · partition ${r.result.partition} · offset ${r.result.offset}` : ''));
    const tag = tabsRef.current.find((t) => t.id === id)?.ai;
    if (tag) {
      reportAiResult(tag, r.ok ? { published: true, topic, partition: r.result.partition, offset: r.result.offset } : { published: false, error: r.error });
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

  // a record the assistant prepares opens in a tab of its own, on its saved connection
  useAiPrepare(
    'kafka',
    (tag, d: { connection: string; topic: string; value: string | null; valueBase64?: boolean; key?: string | null; headers?: Record<string, string> }) => {
      const c = conns.find((x) => x.name.toLowerCase() === d.connection.toLowerCase());
      if (!c) return reportAiResult(tag, { opened: false, error: `no saved connection named ${d.connection} in this window` });
      setPicked(c.name);
      const { name: _name, aiRead: _aiRead, ...saved } = c;
      setConnState_({ ...CONN_DEFAULT, ...saved });
      const headers = Object.entries(d.headers ?? {})
        .map(([k, v]) => `${k}: ${v}`)
        .join('\n');
      addTab({
        topic: d.topic,
        key: d.key ?? '',
        headers,
        value: d.value ?? '',
        valueNull: d.value === null,
        valueBase64: !!d.valueBase64,
        ai: { ...tag, conn: c.name },
      });
      setRtab('produce');
    },
  );

  // ── consumer groups ──────────────────────────────────────────────────────
  const loadGroups = async () => {
    setGroupOutcome({ ok: true, busy: true, text: `Listing the groups on ${conn.brokers.trim()}…` });
    const ctl = startOp('groups');
    const current = guard.begin('brokers', 'groups');
    const r = await post('groups', cfg(), ctl.signal);
    if (!current()) return;
    delete aborts.current.groups;
    if (r.cancelled) return setGroupOutcome({ ok: false, text: 'Cancelled: the answer was not waited for.' });
    setGroupOutcome(settle(r, r.ok ? plural(r.groups.length, 'group') : ''));
    if (r.ok) setGroupList(r.groups);
  };
  const loadLag = async (group: string, on = active.topic.trim()) => {
    const topic = on;
    setLagGroup(group);
    setLagTopic(topic);
    setLag(null);
    setLagOutcome({ ok: true, busy: true, text: `Reading the offsets of ${group}…` });
    const ctl = startOp('lag');
    const current = guard.begin('brokers', 'lag');
    const r = await post('group-lag', { ...cfg(), group, topics: topic ? [topic] : [] }, ctl.signal);
    if (!current()) return;
    delete aborts.current.lag;
    if (r.cancelled) return setLagOutcome({ ok: false, text: 'Cancelled: the answer was not waited for.' });
    setLagOutcome(settle(r, r.ok ? `${plural(r.partitions.length, 'partition')} · total lag ${r.totalLag}` : ''));
    if (r.ok) setLag(r);
  };

  // ── tabs ─────────────────────────────────────────────────────────────────
  const tabLabel = (t: KTab) => t.topic.trim() || 'new';

  const activeState = stateOf(active.id);
  const cs = activeState?.s ?? 'idle';
  const rawFeed = allFeed.filter((m) => !(isFeedWarning(m) && isLoopbackV6Noise(m.warning)));
  const hiddenNoise = allFeed.length - rawFeed.length;
  const typedGroup = active.group.trim();
  const commits = !!typedGroup && commit[active.id] === typedGroup;
  const joinConfirmed = !!typedGroup && joinOk[active.id] === typedGroup;
  // a named group resumes from its committed offsets: a time or an offset is for reads without one
  const start: StartAt = typedGroup && (active.start === 'time' || active.start === 'offset') ? 'latest' : active.start;
  const startBlock =
    start === 'time' && localInputToMs(active.startAt) == null
      ? 'Pick the time to start at first.'
      : start === 'offset' && !(/^\d+$/.test(active.startPartition.trim()) && /^\d+$/.test(active.startOffset.trim()))
        ? 'Enter the partition and the offset to start at first.'
        : '';
  const protoBlock = !!active.protoFile.trim() !== !!active.protoType.trim() ? 'Give both the .proto file and the message type, or neither.' : '';
  const connectBlock = !brokersSet
    ? 'Enter at least one broker first.'
    : !active.topic.trim()
      ? 'Enter a topic first.'
      : typedGroup && !joinConfirmed
        ? 'Tick the confirmation above first, or clear the group to read without one.'
        : startBlock || protoBlock;

  const visibleTopics = topics.filter((t) => (showInternal || !isInternal(t)) && (!topicFilter.trim() || t.toLowerCase().includes(topicFilter.trim().toLowerCase())));
  const internalCount = topics.filter(isInternal).length;
  const gq = groupFilter.trim().toLowerCase();
  const visibleGroups = (groupList ?? []).filter((g) => !gq || g.name.toLowerCase().includes(gq) || g.topics.some((t) => t.toLowerCase().includes(gq)));

  const deleteConn = () => {
    persistConns(conns.filter((c) => c.name !== picked));
    setPicked('');
    armed.disarm();
  };

  return (
    <div className="grpc-wrap">
      <ReqTabs
        tabs={tabs}
        activeId={activeId}
        ariaLabel="Kafka tabs"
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

      <Halves>
        <div className="left">
          <PanelHead title="Kafka" badge="rdkafka" tagline="Connect to brokers, pick a topic, then consume live or publish a record. Each tab is its own consumer." />
          {active.ai && (
            <AiNote tag={active.ai}>
              For {active.ai.conn}: it publishes to {conn.brokers || 'no brokers yet'}
              {aiConn?.brokers !== conn.brokers ? ` (the brokers in use now, not ${active.ai.conn}'s)` : ''}. Check the record, then
              Publish; the assistant reads how it went.
            </AiNote>
          )}

          <div className="saved-bar">
            <select
              value={picked}
              aria-label="Saved connections"
              onChange={(e) => {
                setPicked(e.target.value);
                armed.disarm();
                const c = conns.find((x) => x.name === e.target.value);
                if (c) {
                  const { name: _name, aiRead: _aiRead, ...saved } = c;
                  setConnState_({ ...CONN_DEFAULT, ...saved });
                }
              }}
            >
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
              current={picked}
              canSave={() => (conn.brokers.trim() ? null : 'Enter at least one broker first')}
              onSave={(name) => {
                // saving again under the same name keeps whether the assistant may read through it,
                // as long as it still points at the same brokers; others start unticked
                const old = conns.find((c) => c.name === name);
                const aiRead = old?.brokers.trim() === cfg().brokers.trim() ? old.aiRead : undefined;
                persistConns([...conns.filter((c) => c.name !== name), { name, ...cfg(), aiRead }]);
                setPicked(name);
                return `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            <button
              className="btn-secondary btn-danger"
              disabled={!picked}
              title={picked ? `Delete the saved connection ${picked}` : undefined}
              onClick={() => (armed.isArmed('delete') ? deleteConn() : armed.arm('delete'))}
              onMouseLeave={armed.disarm}
              onBlur={armed.disarm}
            >
              {armed.showsArmed('delete') ? confirmLabel('delete') : 'Delete'}
            </button>
          </div>
          {picked && conns.some((c) => c.name === picked) && (
            <AiReadToggle
              name={picked}
              checked={!!pickedConn?.aiRead}
              onChange={(on) => persistConns(conns.map((c) => (c.name === picked ? { ...c, aiRead: on } : c)))}
              offHint="The assistant cannot read here on its own. A message it prepares you publish, and it learns only how that went."
            />
          )}
          {flashMsg && <div className="toast">{flashMsg}</div>}

          <Section title="Connection" hint="Shared by every tab in this panel.">
            <label className="field-first" htmlFor="kafka-brokers">
              Brokers
            </label>
            <div className="row row-tight">
              <LongField url id="kafka-brokers" className="grow" value={conn.brokers} spellCheck={false} placeholder="localhost:9092" onChange={(v) => setConn('brokers', v)} />
              {listing ? (
                <button className="btn-secondary" title="Stop waiting for the topic list" onClick={() => cancelOp(opKey(active.id, 'topics'))}>
                  Cancel
                </button>
              ) : (
                <button className="btn-secondary" disabled={!brokersSet} onClick={listTopics}>
                  List topics
                </button>
              )}
            </div>
            <div className="hint">
              One or more <code>host:port</code>, comma-separated.
            </div>
            <div className="conn-row">
              <div className="grow">
                <label htmlFor="kafka-sasl-user">SASL user</label>
                <input id="kafka-sasl-user" placeholder="optional" value={conn.saslUser} onChange={(e) => setConn('saslUser', e.target.value)} />
              </div>
              <div className="grow">
                <label htmlFor="kafka-sasl-pass">SASL password</label>
                <input id="kafka-sasl-pass" type="password" placeholder="optional" value={conn.saslPass} onChange={(e) => setConn('saslPass', e.target.value)} />
              </div>
            </div>
            <div className="conn-row">
              <div className="grow">
                <label htmlFor="kafka-sasl-mech">Mechanism</label>
                <select id="kafka-sasl-mech" value={conn.saslMechanism} title="Used when a SASL user and password are set" onChange={(e) => setConn('saslMechanism', e.target.value as SaslMechanism)}>
                  {SASL_MECHANISMS.map((m) => (
                    <option key={m}>{m}</option>
                  ))}
                </select>
              </div>
              <label className="check" title="Connect to the brokers over SSL">
                <input type="checkbox" checked={conn.ssl} onChange={(e) => setConn('ssl', e.target.checked)} />
                SSL
              </label>
            </div>
            {conn.ssl && (
              <div className="refl-box">
                <label className="field-first" htmlFor="kafka-ssl-ca">
                  CA certificate file
                </label>
                <LongField id="kafka-ssl-ca" value={conn.sslCaLocation} spellCheck={false} placeholder="blank: this machine's CA bundle" onChange={(v) => setConn('sslCaLocation', v)} />
                <div className="conn-row">
                  <div className="grow">
                    <label htmlFor="kafka-ssl-cert">Client certificate file</label>
                    <LongField id="kafka-ssl-cert" value={conn.sslCertLocation} spellCheck={false} placeholder="optional, for mTLS" onChange={(v) => setConn('sslCertLocation', v)} />
                  </div>
                  <div className="grow">
                    <label htmlFor="kafka-ssl-key">Client key file</label>
                    <LongField id="kafka-ssl-key" value={conn.sslKeyLocation} spellCheck={false} placeholder="optional, for mTLS" onChange={(v) => setConn('sslKeyLocation', v)} />
                  </div>
                </div>
                <div className="hint">PEM files on the machine running Conduit.</div>
                <label className="check mt-2">
                  <input type="checkbox" checked={conn.sslSkipVerify} onChange={(e) => setConn('sslSkipVerify', e.target.checked)} />
                  Skip certificate verification (insecure)
                </label>
                {conn.sslSkipVerify && (
                  <div className="hint text-warn">
                    Any certificate is accepted, so a machine in the middle can read and change the traffic. Use it only against a test broker.
                  </div>
                )}
              </div>
            )}
            <OutcomeView o={tabOutcomes.topics} secrets={secrets} />
          </Section>

          <Section
            title={
              <>
                Topics{' '}
                {topics.length > 0 && (
                  <span className="count">({visibleTopics.length === topics.length ? topics.length : `${visibleTopics.length} of ${topics.length}`})</span>
                )}
              </>
            }
          >
            {topics.length > 0 ? (
              <>
                <div className="row row-tight">
                  <input className="grow" placeholder="Filter topics" aria-label="Filter topics" value={topicFilter} spellCheck={false} onChange={(e) => setTopicFilter(e.target.value)} />
                  {internalCount > 0 && (
                    <label className="check m-0" title="The cluster's own topics: __consumer_offsets, _schemas and the like">
                      <input type="checkbox" checked={showInternal} onChange={(e) => setShowInternal(e.target.checked)} />
                      Internal ({internalCount})
                    </label>
                  )}
                </div>
                {visibleTopics.length > 0 ? (
                  <div className="keylist">
                    {visibleTopics.map((t) => (
                      <button
                        type="button"
                        key={t}
                        className={`keyrow ${t === active.topic ? 'keyrow-active' : ''}`}
                        aria-pressed={t === active.topic}
                        onClick={() => editConsumeField('topic', t)}
                        title="Use this topic in the current tab"
                      >
                        <span className="kname" title={t}>
                          {t}
                        </span>
                      </button>
                    ))}
                  </div>
                ) : (
                  <div className="hint">No topic matches.</div>
                )}
              </>
            ) : (
              <Empty
                compact
                title="No topics yet"
                hint={
                  <>
                    Press <kbd>List topics</kbd>, then click one to use it in this tab.
                  </>
                }
              />
            )}
          </Section>
        </div>

        <div className="right">
          <label className="field-first" htmlFor="kafka-topic">
            Topic <span className="count">(this tab)</span>
          </label>
          <LongField url id="kafka-topic" suggestions={topics} value={active.topic} spellCheck={false} placeholder="orders" onChange={(v) => editConsumeField('topic', v)} />

          <ViewTabs idPrefix="kafka" ariaLabel="Direction" views={RTABS} value={rtab} onChange={setRtab} live={isConsuming ? 'consume' : undefined} />

          <div hidden={rtab !== 'produce'} role="tabpanel" id="kafka-view-produce" aria-labelledby="kafka-tab-produce">
            <div className="conn-row mt-0">
              <div className="grow">
                <label className="field-first" htmlFor="kafka-key">
                  Key
                </label>
                <LongField id="kafka-key" placeholder="order-123" value={active.key} spellCheck={false} onChange={(v) => setA('key', v)} />
              </div>
              <div className="w-sm">
                <label className="field-first" htmlFor="kafka-partition">
                  Partition
                </label>
                <input id="kafka-partition" inputMode="numeric" placeholder="by key" value={active.partition} aria-invalid={partitionBad} onChange={(e) => setA('partition', e.target.value)} />
              </div>
            </div>
            <div className="hint">The key picks the partition, so records with the same key stay in order. A partition typed here wins.</div>
            <label htmlFor="kafka-headers">Headers</label>
            <textarea
              id="kafka-headers"
              rows={2}
              value={active.headers}
              spellCheck={false}
              placeholder="trace-id: abc"
              aria-invalid={headerRead.problems.length > 0}
              onChange={(e) => setA('headers', e.target.value)}
            />
            <div className={`hint ${headerRead.problems.length ? 'text-bad' : ''}`}>
              {headerRead.problems.length ? (
                headerRead.problems.join('. ') + '.'
              ) : (
                <>
                  Per-record metadata, one <code>name: value</code> per line; a name may come twice.
                </>
              )}
            </div>
            <label htmlFor="kafka-value">Value</label>
            <textarea
              id="kafka-value"
              rows={7}
              value={active.valueNull ? '' : active.value}
              disabled={active.valueNull}
              spellCheck={false}
              placeholder={active.valueNull ? 'No value: a tombstone' : active.valueBase64 ? 'The bytes as base64, e.g. /wAQ' : '{"event":"order-created"}'}
              onChange={(e) => setA('value', e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
                  e.preventDefault();
                  publishClick();
                }
              }}
            />
            <div className="inline">
              <label className="check m-0" title="A record with no value at all: on a compacted topic it deletes its key">
                <input type="checkbox" checked={active.valueNull} onChange={(e) => setA('valueNull', e.target.checked)} />
                Null (a tombstone)
              </label>
              <label className="check m-0" title="The value is the base64 of the bytes to send: binary data">
                <input type="checkbox" checked={active.valueBase64} disabled={active.valueNull} onChange={(e) => setA('valueBase64', e.target.checked)} />
                Base64
              </label>
              <span className="hint m-0">{active.valueNull ? 'Sent with no value.' : active.valueBase64 ? 'Sent as the bytes it decodes to.' : 'JSON or plain text.'}</span>
            </div>
            <div className="inline mt-3">
              {publishing ? (
                <button className="btn-secondary" title="Stop waiting for the broker" onClick={() => cancelOp(opKey(active.id, 'produce'))}>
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
                  {armed.showsArmed('publish') ? confirmLabel('publish', conn.brokers.trim()) : 'Publish'}
                </button>
              )}
              <span className={`hint m-0 ${publishRisks.length && !publishBlock ? 'text-warn' : ''}`}>
                {publishBlock ||
                  (publishRisks.length ? (
                    <>
                      To {conn.brokers.trim()}: {publishRisks.join('; ')}. {armed.showsArmed('publish') ? '' : 'Publish asks twice.'}
                    </>
                  ) : (
                    <>
                      <kbd>{SEND_KEY}</kbd> in the value also publishes
                    </>
                  ))}
              </span>
            </div>
            <OutcomeView o={tabOutcomes.produce} secrets={secrets} />
          </div>

          <div hidden={rtab !== 'groups'} role="tabpanel" id="kafka-view-groups" aria-labelledby="kafka-tab-groups">
            <div className="inline">
              {groupOutcome?.busy ? (
                <button className="btn-secondary" title="Stop waiting for the list" onClick={() => cancelOp('groups')}>
                  Cancel
                </button>
              ) : (
                <button className="btn-secondary" disabled={!brokersSet} onClick={loadGroups}>
                  {groupList ? 'Reload groups' : 'Load groups'}
                </button>
              )}
              <span className="hint m-0">{brokersSet ? 'The consumer groups on these brokers, and how far behind each one is.' : 'Enter at least one broker first.'}</span>
            </div>
            <OutcomeView o={groupOutcome} secrets={secrets} />
            {!groupList && !groupOutcome?.busy && (
              <Empty
                className="mt-3"
                compact
                title="No groups loaded yet"
                hint={
                  <>
                    Press <kbd>Load groups</kbd>, then pick one to see its lag per partition. Reading offsets never joins a group.
                  </>
                }
              />
            )}
            {groupList && groupList.length === 0 && <Empty className="mt-3" compact title="No consumer groups" hint="Nothing has joined a group or committed offsets on these brokers." />}
            {groupList && groupList.length > 0 && (
              <>
                <input className="mt-3" placeholder="Filter groups (name or topic)" aria-label="Filter groups" value={groupFilter} spellCheck={false} onChange={(e) => setGroupFilter(e.target.value)} />
                <div className="table-scroll capped mt-2">
                  <table className="rtable">
                    <thead>
                      <tr>
                        <th>group</th>
                        <th>state</th>
                        <th>members</th>
                        <th>topics</th>
                        <th />
                      </tr>
                    </thead>
                    <tbody>
                      {visibleGroups.map((g) => (
                        <tr key={g.name} className={g.name === lagGroup ? 'row-current' : undefined}>
                          <td>{g.name}</td>
                          <td className={g.state === 'Empty' || g.state === 'Dead' ? 'text-warn' : undefined}>{g.state || '-'}</td>
                          <td>{g.members.length}</td>
                          <td className={g.topics.length ? undefined : 'cell-null'} title={g.topicsFrom === 'committed' ? 'No live members: the topics it has committed offsets on' : g.topicsNote}>
                            {g.topics.length ? g.topics.join(', ') : g.topicsNote ? 'unknown' : 'none'}
                            {g.topicsFrom === 'committed' && g.topics.length > 0 && <span className="faint"> (committed)</span>}
                          </td>
                          <td className="nowrap">
                            <button className="btn-secondary btn-sm" disabled={!!lagOutcome?.busy} onClick={() => loadLag(g.name)} title={`Committed offsets and lag of ${g.name}`}>
                              Lag
                            </button>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
                {visibleGroups.length === 0 && <div className="hint">No group matches.</div>}
              </>
            )}
            {lagGroup && (
              <div className="mt-3">
                <div className="inline">
                  <b className="break">
                    Lag of {lagGroup}
                    {lagTopic && <span className="faint"> on {lagTopic}</span>}
                  </b>
                  {lag && <span className={`badge ${lag.totalLag > 0 ? 'badge-warn' : 'badge-ok'}`}>total {lag.totalLag}</span>}
                  <span className="spacer" />
                  {lagOutcome?.busy ? (
                    <button className="btn-ghost btn-sm" onClick={() => cancelOp('lag')}>
                      Cancel
                    </button>
                  ) : (
                    <button className="btn-ghost btn-sm" title={lagTopic ? `Measure ${lagGroup} on ${lagTopic} again` : `Measure ${lagGroup} again`} onClick={() => loadLag(lagGroup, lagTopic)}>
                      Refresh
                    </button>
                  )}
                </div>
                <OutcomeView o={lagOutcome} secrets={secrets} />
                {lag && lag.partitions.length === 0 && (
                  <Empty
                    className="mt-2"
                    compact
                    title="No committed offsets"
                    hint={
                      lagTopic
                        ? `${lagGroup} has no live members and no offsets committed on ${lagTopic}.`
                        : `${lagGroup} has no live members and no committed offsets: set this tab's topic to measure it there.`
                    }
                  />
                )}
                {lag && lag.partitions.length > 0 && (
                  <div className="table-scroll capped mt-2">
                    <table className="rtable">
                      <thead>
                        <tr>
                          <th>topic</th>
                          <th>partition</th>
                          <th>committed</th>
                          <th>end</th>
                          <th>lag</th>
                          <th>consumer</th>
                        </tr>
                      </thead>
                      <tbody>
                        {lag.partitions.map((p) => (
                          <tr key={`${p.topic}|${p.partition}`}>
                            <td>{p.topic}</td>
                            <td>{p.partition}</td>
                            <td className={p.committed == null ? 'cell-null' : undefined}>{p.committed ?? 'none'}</td>
                            <td>{p.high}</td>
                            <td className={p.lag > 0 ? 'text-warn' : undefined}>{p.lag}</td>
                            <td className={p.owner ? undefined : 'cell-null'}>{p.owner ?? 'nobody'}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                )}
                {lag && (
                  <div className="hint mt-2">
                    Lag is a partition&apos;s end offset less what the group committed; with nothing committed, everything still retained. A lag
                    with nobody consuming means the group is stopped.
                    {lag.cut ? ` Only the first ${lag.cut} partitions were measured.` : ''}
                    {lag.missingTopics?.length ? ` Not on these brokers: ${lag.missingTopics.join(', ')}.` : ''}
                  </div>
                )}
              </div>
            )}
          </div>

          <div hidden={rtab !== 'consume'} role="tabpanel" id="kafka-view-consume" aria-labelledby="kafka-tab-consume">
            <div className="row">
              <LongField className="grow min-field" placeholder="group id (blank = no group)" aria-label="Consumer group id" value={active.group} onChange={(v) => editConsumeField('group', v)} />
              <select
                className="w-md"
                aria-label="Start at"
                value={start}
                title={typedGroup ? 'Where the group starts when it has no committed offsets; with some, it resumes from them' : 'Where this tab starts reading'}
                onChange={(e) => editConsumeField('start', e.target.value as StartAt)}
              >
                <option value="latest">{typedGroup ? 'New: latest' : 'Latest'}</option>
                <option value="earliest">{typedGroup ? 'New: earliest' : 'Earliest'}</option>
                {!typedGroup && <option value="time">A time…</option>}
                {!typedGroup && <option value="offset">An offset…</option>}
              </select>
              <ConnectButton state={activeState} consuming={isConsuming} connectBlock={connectBlock} onToggle={() => toggleConsume(active.id)} />
            </div>
            {start === 'time' && (
              <div className="row mt-2">
                <label className="m-0" htmlFor="kafka-start-at">
                  From
                </label>
                <input id="kafka-start-at" type="datetime-local" step={1} className="grow" value={active.startAt} onChange={(e) => editConsumeField('startAt', e.target.value)} />
              </div>
            )}
            {start === 'offset' && (
              <div className="row mt-2">
                <label className="m-0" htmlFor="kafka-start-partition">
                  Partition
                </label>
                <input
                  id="kafka-start-partition"
                  className="w-sm"
                  inputMode="numeric"
                  aria-label="Partition to start in"
                  value={active.startPartition}
                  onChange={(e) => editConsumeField('startPartition', e.target.value)}
                />
                <label className="m-0" htmlFor="kafka-start-offset">
                  Offset
                </label>
                <input
                  id="kafka-start-offset"
                  className="grow"
                  inputMode="numeric"
                  aria-label="Offset to start at"
                  value={active.startOffset}
                  onChange={(e) => editConsumeField('startOffset', e.target.value)}
                />
              </div>
            )}
            <div className="hint">
              {typedGroup
                ? `${typedGroup} resumes from its committed offsets; the start applies only to partitions it has none for.`
                : start === 'time'
                  ? 'Each partition from its first record at or after this time (this machine’s time).'
                  : start === 'offset'
                    ? 'That one partition only, from that offset.'
                    : start === 'earliest'
                      ? 'From the oldest record each partition still holds.'
                      : 'Only records written from now on.'}{' '}
              {!typedGroup && 'No group is joined and nothing is committed: nothing is left on the brokers.'}
            </div>
            {typedGroup && (
              <div className="mt-2">
                <div className="hint text-warn m-0">
                  Joining the group <code>{typedGroup}</code> rebalances its live consumers: while this tab is connected, the partitions assigned to
                  it are not processed by them.{' '}
                  {commits ? 'Offsets are committed, so the records this tab reads are skipped by the group when it resumes.' : 'Offsets are not committed, so the group resumes where it was.'}
                </div>
                <label className="check" htmlFor="kafka-join-ok">
                  <input
                    id="kafka-join-ok"
                    type="checkbox"
                    checked={joinConfirmed}
                    onChange={(e) => {
                      if (streaming(active.id)) toggleConsume(active.id);
                      setJoinOk((m) => ({ ...m, [active.id]: e.target.checked ? typedGroup : '' }));
                    }}
                  />
                  I understand this joins the group {typedGroup} and rebalances its live consumers
                </label>
                <label className="check" htmlFor="kafka-commit">
                  <input
                    id="kafka-commit"
                    type="checkbox"
                    disabled={!joinConfirmed}
                    checked={commits}
                    onChange={(e) => {
                      if (streaming(active.id)) toggleConsume(active.id);
                      setCommit((m) => ({ ...m, [active.id]: e.target.checked ? typedGroup : '' }));
                    }}
                  />
                  Commit offsets for this group
                </label>
              </div>
            )}
            <button type="button" className="disclosure mt-2" aria-expanded={protoOpen} onClick={() => setProtoOpen((o) => !o)}>
              <span className={`caret ${protoOpen ? 'open' : ''}`} aria-hidden>
                ▶
              </span>
              Decode values as Protobuf
              {active.protoType.trim() && <span className="count">({active.protoType.trim()})</span>}
            </button>
            {protoOpen && (
              <div className="refl-box">
                <div className="conn-row mt-0">
                  <div className="grow">
                    <label className="field-first" htmlFor="kafka-proto-file">
                      .proto file
                    </label>
                    <LongField id="kafka-proto-file" value={active.protoFile} spellCheck={false} placeholder="~/proto/orders.proto" onChange={(v) => editConsumeField('protoFile', v)} />
                  </div>
                  <div className="grow">
                    <label className="field-first" htmlFor="kafka-proto-type">
                      Message type
                    </label>
                    <LongField id="kafka-proto-type" value={active.protoType} spellCheck={false} placeholder="shop.OrderCreated" onChange={(v) => editConsumeField('protoType', v)} />
                  </div>
                </div>
                <div className="hint">Binary values are shown as that message in JSON; the Schema Registry framing is taken off first. Its imports are looked for next to it.</div>
              </div>
            )}
            <StreamStatus state={activeState} consuming={isConsuming} connectBlock={connectBlock} secrets={secrets} />

            <LiveFeed<Msg>
              system="kafka"
              noun="record"
              entries={rawFeed}
              dropped={fell}
              filter={feedFilter[active.id] ?? ''}
              onFilter={(v) => setFeedFilter((f) => ({ ...f, [active.id]: v }))}
              match={(m, q) => (m.payload ?? '').toLowerCase().includes(q) || (m.key ?? '').toLowerCase().includes(q) || JSON.stringify(m.headers ?? []).toLowerCase().includes(q)}
              record={(m) => (
                <FeedRow key={`${m.partition}-${m.offset}-${m.at}`} channel={recordChannel(m)} at={m.at} text={m.payload ?? ''} pretty={m.payloadEncoding !== 'base64'} meta={recordMeta(m)} copy clip />
              )}
              emptyHint={
                cs === 'live' ? (
                  <>
                    Connected. Records written to this topic appear here; press <kbd>Publish</kbd> on the Publish tab to check the path end to end.
                  </>
                ) : (
                  <>
                    Set a topic above (or click one on the left after List topics) and press <kbd>Connect</kbd>.
                  </>
                )
              }
              notes={
                hiddenNoise > 0 && (
                  <div className="hint" title="The client also tried the IPv6 address ::1 for localhost, which the broker does not listen on, then connected over IPv4.">
                    {plural(hiddenNoise, 'IPv6 localhost (::1) retry warning')} hidden.
                  </div>
                )
              }
              onClear={() => clearFeed(active.id)}
            />
          </div>
        </div>
      </Halves>
    </div>
  );
}
