import { Halves } from '../../components/Fold';
import { memo, useEffect, useRef, useState } from 'react';
import { redisChange, targetOf } from '../../lib/queryChanges';
import { looksProd } from '../../components/KubeTarget';
import { ConfirmButton } from '../../components/ConfirmButton';
import { ConfirmChange } from '../../components/ConfirmChange';
import { useStaleGuard } from '../../hooks/useStaleGuard';
import { useFlash } from '../../hooks/useFlash';
import { SaveAs } from '../../components/SaveAs';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import type { RedisKeyView, RedisType } from '../../lib/types';
import { AiReadToggle, ConnPill, Empty, FeedRow, LongField, PanelHead, SavedStart, Section, tryJson, useStableCallback } from '../../components/ui';
import { EXAMPLES } from '../../lib/examples';
import { useExample } from '../../hooks/useExample';
import { CopyButton, OutcomeView, type Outcome } from '../../components/AttemptLog';
import { downloadJson, fmtBytes } from '../../lib/share';
import { plural } from '../../lib/text';
import { PUT_BACK, REPLACED, reportAiResult, useAiHeld, useAiPrepare, type AiTag } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';
import { rowKeyDown, rowTabIndex } from '../../lib/rowNav';
import { dangerHint, scopeOf, splitArgs, targetDeleted } from './redisArgs';
import { StreamSource } from '../../lib/streams';
import { LongValue } from '../../components/LongValue';
import { LuaTab } from './LuaTab';

const LS_CONNS = 'conduit.redis.conns.v3';
const LS_LAST = 'conduit.redis.last.v2';
const LS_HISTORY = 'conduit.redis.history.v1';
const HISTORY_MAX = 100;

/** What a failed call answered, as an outcome. */
const failed = (r: any): Outcome => ({
  ok: false,
  text: String(r?.error ?? 'failed'),
  ms: r?.durationMs,
  detail: r?.detail ?? undefined,
  log: r?.log ?? undefined,
});

/** A successful call's outcome, said as `text`. */
const succeeded = (r: any, text: string): Outcome => ({ ok: true, text, ms: r?.durationMs, log: r?.log ?? undefined });

/** An operation still running, said as `text` ("Scanning…"). */
const running = (text: string): Outcome => ({ ok: true, busy: true, text });

/** The modifier key's name for keyboard hints. */
const MOD_KEY = navigator.platform.includes('Mac') ? '⌘↵' : 'Ctrl↵';

/**
 * A TTL typed by a person, checked before it is sent: a whole number of seconds, positive, or -1
 * to remove the expiry. 0 is let through: the server refuses it and says to use Delete.
 */
function checkTtl(raw: string): { ttl: number } | { error: string } {
  const t = raw.trim();
  if (!/^-?\d+$/.test(t)) return { error: 'TTL must be a whole number of seconds, or -1 to remove the expiry' };
  const n = Number(t);
  if (n < -1) return { error: 'TTL must be a positive number of seconds, or -1 to remove the expiry' };
  return { ttl: n };
}

/** A stream entry as the server sends it. */
interface StreamEntry {
  id: string;
  fields: [string, string | null][];
}

/** One line of the batch runner's history. */
interface HistoryItem {
  at: string;
  command: string;
  ok: boolean;
  error?: string;
  ms?: number;
}

function loadHistory(): HistoryItem[] {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_HISTORY) ?? '[]');
    return Array.isArray(raw) ? raw : [];
  } catch {
    return [];
  }
}

/** `items` (newest last, as run) in front of `prev`, newest first, at most `max`. */
function addHistory(prev: HistoryItem[], items: HistoryItem[], max = HISTORY_MAX): HistoryItem[] {
  return [...[...items].reverse(), ...prev].slice(0, max);
}

interface Conn {
  name: string;
  host: string;
  port: string;
  username?: string;
  password: string;
  db: string;
  tls?: boolean;
  /** TLS without checking the certificate: a test server with a self-signed one. */
  insecure?: boolean;
  /** the AI assistant may run read-only commands through it */
  aiRead?: boolean;
  /** the URL these fields make, kept with them so the server can reach the connection by name */
  url?: string;
}

type ConnParts = Omit<Conn, 'name' | 'aiRead' | 'url'>;

function parseUrl(url: string): ConnParts {
  try {
    const u = new URL(url.includes('://') ? url : `redis://${url}`);
    return {
      host: u.hostname.replace(/^\[|\]$/g, ''),
      // none in the URL: the Port field's (or 6379)
      port: u.port,
      username: decodeURIComponent(u.username || ''),
      password: decodeURIComponent(u.password || ''),
      db: u.pathname.replace(/^\//, ''),
      tls: u.protocol === 'rediss:',
      insecure: u.hash.toLowerCase() === '#insecure',
    };
  } catch {
    return { host: url, port: '', password: '', db: '' };
  }
}

/** The parts a Host typed as a URL sets itself, so the fields for them are not used. */
function urlSets(host: string): { port: boolean; username: boolean; password: boolean; db: boolean } {
  if (!/:\/\//.test(host)) return { port: false, username: false, password: false, db: false };
  const p = parseUrl(host.trim());
  return { port: !!p.port, username: !!p.username, password: !!p.password, db: !!p.db };
}

/** Whether the Host field holds a URL ending in `#insecure`, which skips the certificate check
 *  whatever the checkbox says. */
function hostWantsInsecure(host: string): boolean {
  return /:\/\/.*#insecure\s*$/i.test(host);
}

/** Whether the Host field holds a rediss:// URL, which turns TLS on whatever the checkbox says. */
function hostWantsTls(host: string): boolean {
  return /^\s*rediss:\/\//i.test(host);
}

function buildUrl(c: ConnParts): string {
  let host = c.host.trim();
  let port = (c.port || '6379').trim();
  let username = c.username?.trim() ?? '';
  let password = c.password;
  let db = c.db;
  let tls = !!c.tls;
  let insecure = !!c.insecure;

  if (/:\/\//.test(host)) {
    const p = parseUrl(host);
    host = p.host;
    if (p.port) port = p.port;
    if (p.username) username = p.username;
    if (p.password) password = p.password;
    if (p.db) db = p.db;
    if (p.tls) tls = true;
    if (p.insecure) insecure = true;
  } else {
    const m = host.match(/^(.+):(\d+)$/);
    if (m && !m[1].includes(':')) {
      host = m[1];
      port = m[2];
    }
  }

  const auth = username || password
    ? `${encodeURIComponent(username)}${password ? `:${encodeURIComponent(password)}` : ''}@`
    : '';
  const h = host.includes(':') ? `[${host}]` : host;
  const d = db && db !== '0' ? `/${db}` : '';
  // `#insecure` is how the Redis client is told to skip certificate verification.
  return `${tls ? 'rediss' : 'redis'}://${auth}${h}:${port}${d}${tls && insecure ? '#insecure' : ''}`;
}

function shownUrl(url: string): string {
  // masked as the DB panel masks a connection URL
  return url.replace(/^(rediss?:\/\/[^:@/]*):[^@]*@/, '$1:••••@');
}

function loadConns(): Conn[] {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_CONNS) ?? '[]');
    if (!Array.isArray(raw)) return [];
    return raw.map((c) => {
      if (typeof c === 'string') return { name: c, ...parseUrl(c) };
      // migrate v2 {name,url}, keeping whether the assistant may read through it
      if (c.url) return { name: c.name, ...parseUrl(c.url), ...(c.aiRead ? { aiRead: true } : {}) };
      return c as Conn;
    });
  } catch {
    return [];
  }
}


// never rejects — a network drop / non-JSON 500 comes back as { ok:false, error }
// so every caller's `if (!r.ok)` path handles it uniformly.
const post = (path: string, body: unknown) =>
  fetch(`/api/redis/${path}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  })
    .then((r) => r.json())
    .catch((e) => ({ ok: false, error: String(e?.message ?? e) }));

/** The types this panel reads and edits; a module's (RedisJSON, TimeSeries…) opens in Commands. */
/** The views on the right. */
const RTABS = [
  ['value', 'Value'],
  ['commands', 'Commands'],
  ['lua', 'Lua'],
  ['pubsub', 'Pub / Sub'],
  ['info', 'Info'],
] as const;

const KNOWN_TYPES = new Set(['string', 'hash', 'zset', 'list', 'set', 'stream']);

/** A command that reads a module type's value, to suggest in its place. */
const MODULE_READ: Record<string, string> = {
  'ReJSON-RL': 'JSON.GET {k}',
  'TSDB-TYPE': 'TS.RANGE {k} - +',
  vectorset: 'VCARD {k}',
  'MBbloom--': 'BF.INFO {k}',
  'MBbloomCF': 'CF.INFO {k}',
  'TopK-TYPE': 'TOPK.LIST {k}',
  'CMSk-TYPE': 'CMS.INFO {k}',
};

// theme tokens (defined per light/dark in style.css) so type colors track the theme
const TYPE_COLORS: Record<string, string> = {
  string: 'var(--accent-strong)',
  hash: 'var(--ok)',
  zset: 'var(--purple)',
  list: 'var(--orange)',
  set: 'var(--cyan)',
  // not pink: next to the error red it read as a failure
  stream: 'color-mix(in srgb, var(--cyan) 45%, var(--purple))',
};

// command templates for the "insert" chips — <…> are placeholders to fill,
// {k} is replaced with the target key. `desc` = what the command does (hover).
interface Tpl { tpl: string; desc: string }
const TEMPLATES: Record<string, Tpl[]> = {
  zset: [
    { tpl: "ZADD {k} <score> '<json>'", desc: 'add a member with a score (creates the sorted set if new)' },
    { tpl: 'ZRANGE {k} 0 -1 WITHSCORES', desc: 'list members by rank low→high, with scores' },
    { tpl: 'ZREVRANGE {k} 0 -1 WITHSCORES', desc: 'list members by rank high→low, with scores' },
    { tpl: 'ZSCORE {k} <member>', desc: "get one member's score" },
    { tpl: 'ZCARD {k}', desc: 'count members' },
    { tpl: 'ZREM {k} <member>', desc: 'remove a member' },
  ],
  set: [
    { tpl: 'SISMEMBER {k} <member>', desc: 'is this member in the set? → 1 yes / 0 no' },
    { tpl: 'SMEMBERS {k}', desc: 'list all members' },
    { tpl: 'SCARD {k}', desc: 'count members' },
    { tpl: 'SADD {k} <member>', desc: 'add a member' },
    { tpl: 'SREM {k} <member>', desc: 'remove a member' },
  ],
  hash: [
    { tpl: 'HGETALL {k}', desc: 'get all field → value pairs' },
    { tpl: 'HGET {k} <field>', desc: "get one field's value" },
    { tpl: 'HSET {k} <field> <value>', desc: 'set a field to a value' },
    { tpl: 'HDEL {k} <field>', desc: 'delete a field' },
  ],
  list: [
    { tpl: 'LRANGE {k} 0 -1', desc: 'list elements by index range' },
    { tpl: 'RPUSH {k} <value>', desc: 'append to the tail (right)' },
    { tpl: 'LPUSH {k} <value>', desc: 'prepend to the head (left)' },
    { tpl: 'LLEN {k}', desc: 'count elements' },
  ],
  string: [
    { tpl: "SET {k} '<value>'", desc: 'set the string value' },
    { tpl: 'GET {k}', desc: 'get the string value' },
    { tpl: 'INCRBY {k} 1', desc: 'increment a numeric value' },
  ],
  generic: [
    { tpl: 'TYPE {k}', desc: "show the key's data type" },
    { tpl: 'TTL {k}', desc: 'seconds until expiry (-1 no expiry, -2 gone)' },
    { tpl: 'EXPIRE {k} <seconds>', desc: 'set expiry in seconds' },
    { tpl: 'PERSIST {k}', desc: 'remove expiry (keep forever)' },
    { tpl: 'DEL {k}', desc: 'delete the whole key' },
  ],
};

export default function RedisPanel() {
  const last = (() => {
    try {
      return JSON.parse(localStorage.getItem(LS_LAST) ?? '{}');
    } catch {
      return {};
    }
  })();
  const [host, setHost] = useState<string>(last.host ?? '127.0.0.1');
  const [port, setPort] = useState<string>(last.port ?? '6379');
  const [username, setUsername] = useState<string>(last.username ?? '');
  const [password, setPassword] = useState<string>(last.password ?? '');
  const [db, setDb] = useState<string>(last.db ?? '');
  const [tls, setTls] = useState<boolean>(!!last.tls);
  const [insecure, setInsecure] = useState<boolean>(!!last.insecure);
  const tlsOn = tls || hostWantsTls(host);
  // a Host typed as a URL sets these itself; their fields are not used then
  const fromUrl = urlSets(host);
  const byUrl = 'Set by the Host URL: edit it there';
  // a database is a number (0–15 on most servers); anything else would make a URL Redis refuses
  const dbBad = !fromUrl.db && db.trim() !== '' && !/^\d+$/.test(db.trim());
  const portBad = !fromUrl.port && port.trim() !== '' && !(/^\d+$/.test(port.trim()) && Number(port) > 0 && Number(port) < 65536);
  const url = buildUrl({ host, port, username, password, db, tls: tlsOn, insecure });
  // The connection as it is now; a read that comes back after it changed is dropped.
  const urlNow = useRef(url);
  urlNow.current = url;
  // A key's view and the key list belong to the server they were read from: once the connection
  // changes (another saved connection, or the host, port, user or db edited), both go, so Delete,
  // TTL, Set or a row clicked can never act on a key of the same name on another server. The
  // open key's own calls (`view`) go stale as well when another key is opened.
  const [delAsk, setDelAsk] = useState<{ title: string; confirm: string; what: string; run: () => void } | null>(null);
  const guard = useStaleGuard({ view: url }, () => {
    setView(null);
    setChildren([]);
    setKeysStatus(null);
    setDelAsk(null);
  });
  const [conns, setConns] = useState(loadConns);
  // the saved connection in use, as the DB panel has it: the one picked (kept across a reload)
  // while the fields still make its URL, else one saved with this URL; editing the fields away
  // from every saved one leaves none picked, so AI can read never shows for a connection it is not
  const [pickedName, setPickedConn] = useState<string>(typeof last.picked === 'string' ? last.picked : '');
  const pickedConn =
    (pickedName && conns.some((c) => c.name === pickedName && buildUrl(c) === url) && pickedName) ||
    conns.find((c) => buildUrl(c) === url)?.name ||
    '';
  const [view, setView] = useState<RedisKeyView | null>(null);
  // reading the open key (open, Refresh, Load more): busy, time taken, the record, or why it failed
  const [viewRead, setViewRead] = useState<Outcome | null>(null);
  // changing the open key (TTL, add, remove, delete), shown next to the value
  const [editStatus, setEditStatus] = useState<Outcome | null>(null);
  const [keyOutLatest, setKeyOutLatest] = useState<'read' | 'edit'>('read');
  const setRead = (o: Outcome | null) => {
    setViewRead(o);
    if (o) setKeyOutLatest('read');
  };
  const setEdit = (o: Outcome | null) => {
    setEditStatus(o);
    if (o) setKeyOutLatest('edit');
  };
  const [pingStatus, setPingStatus] = useState<Outcome | null>(null);
  // scanning and opening from the key list, shown under the Scan box
  const [keysStatus, setKeysStatus] = useState<Outcome | null>(null);
  const secrets = password ? [password] : [];
  const [fmtJsonOn, setFmtJsonOn] = useState(true);
  const [rtab, setRtab] = useState<'value' | 'commands' | 'lua' | 'pubsub' | 'info'>('value');
  // commands the assistant prepares open in Commands, on their saved connection
  const [prepared, setPrepared] = useState<{ tag: AiTag & { conn: string }; commands: string; n: number } | null>(null);

  // a list row is the open key when both name and bytes match: a name that is not text is shown
  // escaped, and a text key could be spelled the same way
  const isRow = (ch: Child, v: RedisKeyView) => ch.full === v.key && (ch.fullHex ?? null) === (v.keyHex ?? null);

  // prefix drill-down browser
  interface Child {
    seg: string;
    full: string;
    /** the key's exact bytes when its name is not text (`full` is then escaped) */
    fullHex?: string;
    type?: RedisType | null;
    /** why TYPE could not be read for this key (no permission, another cluster node…) */
    error?: string;
    isKey: boolean;
    hasChildren: boolean;
    count: number;
  }
  const [path, setPath] = useState(''); // the single key/prefix box
  const [children, setChildren] = useState<Child[]>([]);
  const [levelFilter, setLevelFilter] = useState('');
  // target key for the Commands tab; `n` counts picks, so opening the same key again (after
  // Target key let go of it) fills it in again
  const [commandsKey, setCommandsKey] = useState<{ key: string; n: number }>({ key: '', n: 0 });
  const pickTarget = (key: string) => setCommandsKey((c) => ({ key, n: c.n + 1 }));
  // the key Delete key just removed, numbered so deleting the same name twice is seen twice
  const [goneKey, setGoneKey] = useState<{ key: string; n: number } | null>(null);

  // pub/sub
  const [channel, setChannel] = useState('');
  const [pubMsg, setPubMsg] = useState('');
  const [subChannels, setSubChannels] = useState('');
  const [feed, setFeed] = useState<{ id: number; channel: string; message: string; at: string; note?: string }[]>([]);
  const [feedFilter, setFeedFilter] = useState('');
  const feedIdRef = useRef(0);
  const esRef = useRef<StreamSource | null>(null);
  const [subState, setSubState] = useState<'idle' | 'connecting' | 'live' | 'error'>('idle');
  const [pubStatus, setPubStatus] = useState<Outcome | null>(null);
  const [subStatus, setSubStatus] = useState<Outcome | null>(null);

  useEffect(() => {
    localStorage.setItem(LS_LAST, JSON.stringify({ host, port, username, password, db, tls, insecure, picked: pickedName }));
  }, [host, port, username, password, db, tls, insecure, pickedName]);

  const keysBusy = !!keysStatus?.busy;

  const loadChildren = async (prefix: string) => {
    setKeysStatus(running('Scanning…'));
    const r = await post('children', { url, prefix });
    // a reply from a connection the user has since left is not shown
    if (url !== urlNow.current) return;
    if (!r.ok) return setKeysStatus(failed(r));
    setPath(prefix);
    setChildren(r.children);
    setLevelFilter('');
    const where = prefix ? `under ${prefix}` : 'at the top level';
    setKeysStatus(
      succeeded(
        r,
        `${plural(r.children.length, 'entry', 'entries')} ${where}${r.truncated ? ' (scan capped: narrow the prefix for the rest)' : ''}`,
      ),
    );
  };
  const drill = (full: string) => {
    if (keysBusy) return;
    pickTarget(full);
    loadChildren(full + ':');
  };
  const crumbTo = (prefix: string) => !keysBusy && loadChildren(prefix);

  // `url` here is the connection the read was sent to (this function belongs to the render that
  // sent it), so a reply from a connection the user has since left is not shown.
  const showView = (r: any, quiet = false, opened = false) => {
    if (url !== urlNow.current) return;
    if (opened) {
      // another key: a page or a change of the last one, still on its way, is not this one's
      guard.drop('view');
      setEdit(null);
    }
    setView(r.view);
    if (!quiet) setRead(succeeded(r, 'Read'));
    // read again over a page still loading, which is then dropped
    else setViewRead((o) => (o?.busy ? succeeded(r, 'Read') : o));
    // a key opened is the Commands tab's target; reading it again leaves a target the user typed
    if (opened) pickTarget(r.view.key);
  };

  // one box: Enter → open if it's an exact key, else browse it as a prefix. Only a key that
  // does not exist is browsed; any other failure (a refused connection, say) is shown.
  const go = async () => {
    if (keysBusy) return;
    const v = path.trim();
    if (!v) return loadChildren('');
    setKeysStatus(running('Scanning…'));
    const r = await post('get', { url, key: v });
    if (url !== urlNow.current) return;
    if (r.ok) {
      setKeysStatus(null);
      showView(r, false, true);
      setChildren((cs) =>
        cs.some((c) => c.full === v)
          ? cs
          : [{ seg: v, full: v, type: r.view.type, isKey: true, hasChildren: false, count: 1 }],
      );
    } else if (r.missing) loadChildren(v);
    else setKeysStatus(failed(r));
  };

  const persistConns = (next: Conn[]) => {
    setConns(next);
    localStorage.setItem(LS_CONNS, JSON.stringify(next));
  };
  // the connection fields as they were before the assistant's commands switched them to its saved
  // connection: Put back restores them with the commands
  const [connBefore, setConnBefore] = useState<(ConnParts & { picked: string }) | null>(null);
  useAiPrepare('redis', (tag, d: { connection: string; commands: string }) => {
    if (!conns.some((c) => c.name === d.connection))
      return reportAiResult(tag, { opened: false, error: `no saved connection named ${d.connection} in this window` });
    if (!connBefore) setConnBefore({ picked: pickedConn, host, port, username, password, db, tls, insecure });
    applyConn(d.connection);
    setRtab('commands');
    setPrepared((p) => ({ tag: { ...tag, conn: d.connection }, commands: d.commands, n: (p?.n ?? 0) + 1 }));
  });
  // whether the assistant sees the replies: its saved connection is AI can read, and is the one in use now
  const aiReads = (conn: string) => conns.some((c) => c.name === conn && c.aiRead && buildUrl(c) === url);
  const applyConn = (name: string) => {
    setPickedConn(name);
    const c = conns.find((x) => x.name === name);
    if (c) {
      setHost(c.host);
      setPort(c.port);
      setUsername(c.username ?? '');
      setPassword(c.password);
      setDb(c.db);
      setTls(!!c.tls);
      setInsecure(!!c.insecure);
    }
  };
  const [flashMsg, flash] = useFlash();

  const putConnBack = () => {
    if (!connBefore) return;
    setPickedConn(connBefore.picked);
    setHost(connBefore.host);
    setPort(connBefore.port);
    setUsername(connBefore.username ?? '');
    setPassword(connBefore.password);
    setDb(connBefore.db);
    setTls(!!connBefore.tls);
    setInsecure(!!connBefore.insecure);
    setConnBefore(null);
  };

  const connDelete = useArmedConfirm();
  const deleteConn = () => {
    if (!connDelete.isArmed(pickedConn)) return connDelete.arm(pickedConn);
    connDelete.disarm();
    persistConns(conns.filter((c) => c.name !== pickedConn));
    flash(`Deleted "${pickedConn}"`);
    setPickedConn('');
  };

  const ping = async () => {
    setPingStatus(running('Pinging…'));
    const r = await post('ping', { url });
    setPingStatus(
      r.ok
        ? succeeded(
            r,
            `${r.pong ?? 'PONG'}${r.cluster ? ` · cluster, ${plural(r.masters, 'master')}` : ''}${r.note ? ` · ${r.note}` : ''}`,
          )
        : failed(r),
    );
  };

  // open a key from the list: a failure is shown under the list, the value on the right
  const openKey = async (key: string, keyHex?: string) => {
    if (keysBusy) return;
    setKeysStatus(running(`Opening ${key}…`));
    const r = await post('get', { url, key, keyHex });
    if (url !== urlNow.current) return;
    if (!r.ok) return setKeysStatus(failed(r));
    setKeysStatus(null);
    showView(r, false, true);
  };

  // read the open key again, after a change or on Refresh: the outcome shows next to the value
  const rereadKey = async (quiet = false) => {
    if (!view) return;
    if (!quiet) setRead(running('Reading…'));
    const current = guard.begin('view', 'read');
    const r = await post('get', { url, key: view.key, keyHex: view.keyHex });
    if (!current()) return;
    if (!r.ok) return setRead(failed(r));
    showView(r, quiet);
  };

  // fetch the next ~500 elements and APPEND to the current view
  const loadMoreValue = async () => {
    if (!view?.nextCursor) return;
    setRead(running('Loading more…'));
    const current = guard.begin('view', 'read');
    const r = await post('get', { url, key: view.key, keyHex: view.keyHex, cursor: view.nextCursor });
    if (!current()) return;
    if (!r.ok) return setRead(failed(r));
    setRead(succeeded(r, 'Read'));
    setView((v) =>
      v
        ? {
            ...r.view,
            // binary on any page keeps the whole view read-only
            binary: v.binary || r.view.binary,
            value: Array.isArray(v.value)
              ? [...(v.value as unknown[]), ...(r.view.value as unknown[])]
              : r.view.value,
          }
        : r.view,
    );
  };

  const delKey = async (member?: string) => {
    if (!view) return;
    const key = view.key;
    setEdit(running(member != null ? 'Removing…' : 'Deleting…'));
    const current = guard.begin('view', 'edit');
    const r = await post('del', { url, key, keyHex: view.keyHex, type: view.type, member });
    if (url !== urlNow.current) return;
    // another key was opened meanwhile: only a whole key's deletion still shows, in the list
    if (!current() && member != null) return;
    if (!current() && !r.ok) return setKeysStatus(failed(r));
    if (!r.ok) return setEdit(failed(r));
    if (member != null) {
      const what =
        view.type === 'stream' ? 'entry' : view.type === 'hash' ? 'field' : view.type === 'list' ? 'element' : 'member';
      setEdit(succeeded(r, r.removed === 0 ? `Nothing removed: that ${what} is no longer in ${key}` : `Removed 1 ${what}`));
      rereadKey(true);
    } else {
      // unless another key was opened meanwhile
      if (current()) {
        setView(null);
        setRead(null);
        setEdit(null);
      }
      // the key leaves the list; a key that is also a prefix stays as one
      setChildren((cs) =>
        cs.flatMap((ch) => (!isRow(ch, view) ? [ch] : ch.hasChildren ? [{ ...ch, isKey: false, type: undefined, error: undefined }] : [])),
      );
      setKeysStatus(succeeded(r, r.removed === 0 ? `${key} was already gone` : `Deleted ${key}`));
      setGoneKey((g) => ({ key, n: (g?.n ?? 0) + 1 }));
    }
  };

  // in production a delete is confirmed in a dialog, in red, in place of the second click
  const prod = [pickedConn, targetOf(url)].some(looksProd);
  const askDelete = (member?: string) => {
    if (!view) return;
    setDelAsk({
      title: member != null ? `Remove from ${view.key}?` : `Delete the key ${view.key}?`,
      confirm: member != null ? 'Remove it' : 'Delete it',
      what: member != null ? `${member.length > 300 ? `${member.slice(0, 300)}…` : member}` : `The whole key goes, a ${view.type}${view.total ? ` of ${plural(view.total, 'item')}` : ''}.`,
      run: () => void delKey(member),
    });
  };

  const expireKey = async (raw: string) => {
    if (!view) return;
    const checked = checkTtl(raw);
    if ('error' in checked) return setEdit({ ok: false, text: checked.error });
    setEdit(running('Setting TTL…'));
    // 0 goes to the server as typed: it refuses it, saying to use Delete
    const current = guard.begin('view', 'edit');
    const r = await post('expire', { url, key: view.key, keyHex: view.keyHex, ttl: checked.ttl });
    if (!current()) return;
    if (!r.ok) return setEdit(failed(r));
    const text =
      checked.ttl === -1
        ? r.applied
          ? 'Expiry removed'
          : 'The key had no expiry'
        : r.applied
          ? `TTL set to ${checked.ttl} s`
          : 'Key not found: no TTL set';
    setEdit(succeeded(r, text));
    rereadKey(true);
  };

  const addToKey = async (payload: Record<string, unknown>): Promise<boolean> => {
    if (!view) return false;
    setEdit(running('Saving…'));
    const current = guard.begin('view', 'edit');
    const r = await post('set', { url, key: view.key, keyHex: view.keyHex, type: view.type, ...payload });
    if (!current()) return !!r.ok;
    if (!r.ok) {
      setEdit(failed(r));
      return false;
    }
    setEdit(succeeded(r, r.id ? `Added entry ${r.id}` : r.ttlKept ? 'Saved; the key keeps its TTL' : 'Saved'));
    rereadKey(true);
    return true;
  };

  const publish = async () => {
    if (pubStatus?.busy || !channel.trim()) return;
    setPubStatus(running('Publishing…'));
    const r = await post('publish', { url, channel, message: pubMsg });
    setPubStatus(r.ok ? succeeded(r, `Published · ${plural(r.receivers, 'receiver')}`) : failed(r));
  };

  const subscribing = subState === 'connecting' || subState === 'live';
  // each Connect's number: a Disconnect while its subscription is being set up wins
  const subSeq = useRef(0);
  const disconnect = () => {
    subSeq.current++;
    esRef.current?.close();
    esRef.current = null;
    setSubState('idle');
  };
  const connect = async () => {
    const chans = subChannels.trim();
    if (!chans || subscribing) return;
    const pattern = /[*?[]/.test(chans) ? '1' : '0';
    setSubStatus(null);
    setSubState('connecting');
    // the connection (password and all) goes in a POST body; the stream's URL carries a one-time token
    const mine = ++subSeq.current;
    const started = await post('subscribe', { url, channels: chans, pattern });
    if (mine !== subSeq.current) return;
    if (!started.ok || !started.token) {
      setSubStatus(failed(started));
      setSubState('error');
      return;
    }
    const es = new StreamSource(`/api/redis/subscribe?token=${encodeURIComponent(started.token)}`);
    es.addEventListener('ready', () => setSubState('live'));
    es.addEventListener('message', (e) => {
      let d: any;
      try { d = JSON.parse((e as MessageEvent).data); } catch { return; } // drop malformed frame, keep stream
      const row = { id: feedIdRef.current++, channel: String(d.channel ?? ''), message: String(d.message ?? ''), at: String(d.at ?? ''), note: d.note };
      setFeed((f) => [row, ...f].slice(0, 200));
    });
    // The server's error event carries { error, detail, log }; a native failure carries no
    // data, and the stream would retry forever: stop and flag either way, so a broken
    // subscription is not shown as still listening.
    es.addEventListener('error', (e) => {
      const data = (e as MessageEvent).data;
      let r: any = null;
      try { r = data ? JSON.parse(data) : null; } catch { r = { error: data }; }
      setSubStatus(failed(r ?? { error: 'Connection to conduit lost' }));
      es.close();
      esRef.current = null;
      setSubState('error');
    });
    esRef.current = es;
  };

  useEffect(() => () => esRef.current?.close(), []);

  const fq = feedFilter.trim().toLowerCase();
  const shownFeed = fq ? feed.filter((f) => f.channel.toLowerCase().includes(fq) || f.message.toLowerCase().includes(fq)) : feed;
  const subText =
    subState === 'live'
      ? `Listening on ${subChannels.trim()}`
      : subState === 'connecting'
        ? 'Connecting…'
        : subState === 'error'
          ? 'Error'
          : 'Not connected';

  const [scanSoon, setScanSoon] = useState(false);
  useEffect(() => {
    if (!scanSoon) return;
    setScanSoon(false);
    loadChildren('');
  }, [scanSoon]);
  const exampleArm = useArmedConfirm();
  const isExampleConn = (ex: typeof EXAMPLES.redis) =>
    (!host.trim() || host.trim() === ex.host) && (!port.trim() || port.trim() === ex.port) && !password && !db && !username && !tlsOn;
  const applyExample = (ex: typeof EXAMPLES.redis) => {
    exampleArm.disarm();
    setHost(ex.host);
    setPort(ex.port);
    setUsername('');
    setPassword('');
    setDb('');
    setTls(false);
    setInsecure(false);
    setPath('');
    setRtab('value');
    setScanSoon(true);
  };
  const clickExample = (ex: typeof EXAMPLES.redis) => {
    if (isExampleConn(ex) || exampleArm.isArmed('example')) applyExample(ex);
    else exampleArm.arm('example');
  };
  useExample<typeof EXAMPLES.redis>('redis', (ex) => {
    if (isExampleConn(ex)) return applyExample(ex);
    setRtab('value');
    flash(`Kept your connection to ${host}:${port}; the ${ex.host}:${ex.port} example was not applied.`);
  });

  const shownChildren = children.filter((ch) =>
    levelFilter ? ch.seg.toLowerCase().includes(levelFilter.toLowerCase()) : true,
  );

  return (
    <Halves>
      {delAsk && (
        <ConfirmChange
          title={delAsk.title}
          where={[pickedConn, targetOf(url)].filter(Boolean).join(' · ')}
          prod
          confirm={delAsk.confirm}
          onConfirm={() => {
            setDelAsk(null);
            delAsk.run();
          }}
          onCancel={() => setDelAsk(null)}
        >
          <p className="confirm-what break">{delAsk.what}</p>
        </ConfirmChange>
      )}
      <div className="left">
        <PanelHead
          title="Redis"
          badge="standalone · cluster · TLS"
          tagline="Browse keys by prefix, view and edit values, run commands, and watch Pub/Sub."
        />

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
            canSave={() => (host.trim() ? null : 'Enter a host first')}
            onSave={(name) => {
              const parts = { host, port, username, password, db, tls: tlsOn, insecure };
              // saving again under the same name keeps whether the assistant may read through it,
              // as long as it still points at the same place; another target starts unticked
              const old = conns.find((c) => c.name === name);
              const aiRead = old && buildUrl(old) === buildUrl(parts) ? old.aiRead : undefined;
              persistConns([...conns.filter((c) => c.name !== name), { name, ...parts, aiRead, url: buildUrl(parts) }]);
              setPickedConn(name);
              return `Saved "${name}"`;
            }}
            onMessage={flash}
          />
          <button
            className={`btn-secondary btn-danger ${connDelete.showsArmed(pickedConn) ? 'btn-on' : ''}`}
            disabled={!pickedConn}
            onClick={deleteConn}
            onMouseLeave={connDelete.disarm}
            onBlur={connDelete.disarm}
            title={pickedConn ? `Delete the saved connection ${pickedConn} (and whether the assistant may read through it)` : 'Open a saved connection to delete it'}
          >
            {connDelete.showsArmed(pickedConn) ? confirmLabel('delete') : 'Delete'}
          </button>
        </div>
        {pickedConn && conns.some((c) => c.name === pickedConn) && (
          <AiReadToggle
            name={pickedConn}
            checked={!!conns.find((c) => c.name === pickedConn)?.aiRead}
            onChange={(on) =>
              persistConns(conns.map((c) => (c.name === pickedConn ? { ...c, aiRead: on, url: buildUrl(c) } : c)))
            }
            offHint="The assistant cannot read here on its own. What it prepares here you run, and it learns only how that went."
          />
        )}
        {flashMsg && <div className="toast">{flashMsg}</div>}

        <Section title="Connection">
          <div className="conn-row mt-0">
            <div className="grow">
              <label htmlFor="redis-host">Host</label>
              <LongField
                id="redis-host"
                url
                value={host}
                spellCheck={false}
                placeholder="127.0.0.1 or rediss://host:port"
                onChange={setHost}
              />
            </div>
          </div>
          <div className="conn-row">
            <div className="grow">
              <label htmlFor="redis-port">Port</label>
              <input
                id="redis-port"
                value={fromUrl.port ? parseUrl(host.trim()).port : port}
                placeholder="6379"
                inputMode="numeric"
                disabled={fromUrl.port}
                title={fromUrl.port ? byUrl : undefined}
                aria-invalid={portBad || undefined}
                onChange={(e) => setPort(e.target.value)}
              />
            </div>
            <div className="grow">
              <label htmlFor="redis-db">DB</label>
              <input
                id="redis-db"
                value={fromUrl.db ? parseUrl(host.trim()).db : db}
                placeholder="0"
                inputMode="numeric"
                disabled={fromUrl.db}
                title={fromUrl.db ? byUrl : 'The database number, 0 by default'}
                aria-invalid={dbBad || undefined}
                onChange={(e) => setDb(e.target.value)}
              />
            </div>
            <button
              className="btn-secondary"
              disabled={!!pingStatus?.busy || !host.trim()}
              onClick={ping}
              title={host.trim() ? 'Send PING to check the connection' : 'Enter a host first'}
            >
              {pingStatus?.busy ? 'Pinging…' : 'Ping'}
            </button>
          </div>
          <div className="conn-row">
            <div className="grow">
              <label htmlFor="redis-username">Username</label>
              <input
                id="redis-username"
                value={fromUrl.username ? parseUrl(host.trim()).username : username}
                spellCheck={false}
                autoComplete="off"
                placeholder="optional"
                disabled={fromUrl.username}
                title={fromUrl.username ? byUrl : undefined}
                onChange={(e) => setUsername(e.target.value)}
              />
            </div>
            <div className="grow">
              <label htmlFor="redis-password">Password</label>
              <input
                id="redis-password"
                type="password"
                value={fromUrl.password ? '' : password}
                spellCheck={false}
                placeholder={fromUrl.password ? 'in the Host URL' : 'optional'}
                disabled={fromUrl.password}
                title={fromUrl.password ? byUrl : undefined}
                onChange={(e) => setPassword(e.target.value)}
              />
            </div>
          </div>
          <div className="inline mt-2">
            <label className="check" title={hostWantsTls(host) ? 'The Host is a rediss:// URL, so TLS is always on' : 'Connect over TLS (rediss://)'}>
              <input
                type="checkbox"
                checked={tlsOn}
                disabled={hostWantsTls(host)}
                onChange={(e) => setTls(e.target.checked)}
              />
              TLS
            </label>
            {tlsOn && (
              <label
                className="check"
                title={
                  hostWantsInsecure(host)
                    ? 'The Host URL ends in #insecure, so the check is always skipped'
                    : "For a test server with a self-signed certificate: the connection is still encrypted, but the server's certificate is not checked and its name is not sent (SNI)"
                }
              >
                <input
                  type="checkbox"
                  checked={insecure || hostWantsInsecure(host)}
                  disabled={hostWantsInsecure(host)}
                  onChange={(e) => setInsecure(e.target.checked)}
                />
                Skip certificate check
              </label>
            )}
            <span className="hint m-0 mono break grow">{shownUrl(url)}</span>
          </div>
          {dbBad && <div className="error">DB must be a whole number, e.g. 0 or 3.</div>}
          {portBad && <div className="error">Port must be a number from 1 to 65535.</div>}
          <OutcomeView o={pingStatus} secrets={secrets} />
        </Section>

        <Section title="Keys" hint="An exact key opens its value; anything else is browsed as a prefix. Leave it empty to list the top level.">
          <div className="row row-tight">
            <LongField
              className="grow"
              value={path}
              spellCheck={false}
              aria-label="Key or prefix"
              placeholder="user:  or  session:42"
              onChange={setPath}
              onEnter={() => go()}
            />
            <button
              className="btn-primary"
              disabled={keysBusy || !host.trim()}
              onClick={go}
              title={host.trim() ? 'Open this exact key, or browse it as a prefix' : 'Enter a host first'}
            >
              {keysBusy ? 'Scanning…' : 'Scan'}
            </button>
          </div>
          <OutcomeView o={keysStatus} secrets={secrets} />

          {children.length > 0 && (
            <>
              <div className="crumbs">
                <button type="button" className="crumb" title="Browse from the top level" onClick={() => crumbTo('')}>
                  root
                </button>
                {path
                  .replace(/:$/, '')
                  .split(':')
                  .filter(Boolean)
                  .flatMap((seg, i, arr) => {
                    const prefix = arr.slice(0, i + 1).join(':') + ':';
                    return [
                      <span key={`sep-${i}`} className="crumb-sep">
                        /
                      </span>,
                      <button type="button" key={`seg-${i}`} className="crumb" title={`Browse ${prefix}`} onClick={() => crumbTo(prefix)}>
                        {seg}
                      </button>,
                    ];
                  })}
              </div>
              <input
                placeholder="Filter this level"
                aria-label="Filter this level"
                value={levelFilter}
                onChange={(e) => setLevelFilter(e.target.value)}
              />
            </>
          )}

          {children.length === 0 ? (
            <Empty
              compact
              className="mt-3"
              title="No keys yet"
              hint={
                <>
                  Press <kbd>Scan</kbd> with the box empty to list the top level, or type a prefix like <code>user:</code>.
                </>
              }
            />
          ) : (
            // a key that is also a prefix has its own Open button beside its row, not inside it
            <div className="keylist">
              <div className="keylist-head" aria-hidden>
                <span>type · name</span>
                <span title="How many keys share this name or prefix">keys</span>
              </div>
              {shownChildren.map((ch, i) => {
                const color = ch.error ? 'var(--bad)' : ch.isKey ? TYPE_COLORS[ch.type ?? ''] ?? 'var(--text-dim)' : 'var(--text-dim)';
                const badge = ch.isKey ? (ch.error ? 'error' : ch.type) : 'dir';
                const activate = () => (ch.hasChildren ? drill(ch.full) : openKey(ch.full, ch.fullHex));
                const title = ch.error
                  ? `${ch.full}: ${ch.error}`
                  : ch.hasChildren
                    ? `Browse inside ${ch.full}`
                    : `Open ${ch.full}${ch.fullHex ? ' (its name is not text, shown escaped)' : ''}`;
                return (
                  <div key={ch.fullHex ?? ch.full} className="keyrow-item" data-row-item>
                    <div
                      role="button"
                      tabIndex={rowTabIndex(i)}
                      className={`keyrow ${view && isRow(ch, view) ? 'keyrow-active' : ''}`}
                      title={title}
                      onClick={activate}
                      onKeyDown={rowKeyDown(activate)}
                    >
                      <span className="tbadge" style={{ background: `color-mix(in srgb, ${color} 18%, transparent)`, color }}>
                        {badge}
                      </span>
                      <span className="kname">
                        {ch.seg}
                        {ch.fullHex && <span className="hint m-0"> (not text)</span>}
                      </span>
                      <span className="kcount" title={`${plural(ch.count, 'key')} under this name`}>
                        {ch.count}
                        {ch.hasChildren ? ' ›' : ''}
                      </span>
                    </div>
                    {ch.isKey && ch.hasChildren && (
                      <button
                        type="button"
                        className="open-mini"
                        title={`Open the value of ${ch.full} instead of browsing into it`}
                        onClick={() => openKey(ch.full, ch.fullHex)}
                      >
                        Open
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </Section>
        <ExportKeys url={url} secrets={secrets} disabled={!host.trim()} />
      </div>

      {/* ── right: three clear tabs ── */}
      <div className="right">
        <div
          className="tabs"
          role="tablist"
          aria-label="Redis view"
          onKeyDown={(e) => {
            // arrow keys move between the views, as a tab list does
            if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft' && e.key !== 'Home' && e.key !== 'End') return;
            e.preventDefault();
            const ids = RTABS.map(([id]) => id);
            const at = ids.indexOf(rtab);
            const next = e.key === 'Home' ? 0 : e.key === 'End' ? ids.length - 1 : (at + (e.key === 'ArrowRight' ? 1 : -1) + ids.length) % ids.length;
            setRtab(ids[next]);
            document.getElementById(`redis-tab-${ids[next]}`)?.focus();
          }}
        >
          {RTABS.map(([id, label]) => (
            <button
              type="button"
              key={id}
              id={`redis-tab-${id}`}
              className={rtab === id ? 'tab active' : 'tab'}
              role="tab"
              aria-selected={rtab === id}
              aria-controls={`redis-view-${id}`}
              tabIndex={rtab === id ? 0 : -1}
              onClick={() => setRtab(id)}
            >
              {label}
            </button>
          ))}
        </div>

        {/* every tab body stays mounted so a tab switch keeps its scroll and inputs */}
        <div hidden={rtab !== 'value'} role="tabpanel" id="redis-view-value" aria-label="Value view">
          {view ? (
            <KeyDetail
              view={view}
              read={viewRead}
              edit={editStatus}
              latest={keyOutLatest}
              secrets={secrets}
              fmtJsonOn={fmtJsonOn}
              onToggleFmt={() => setFmtJsonOn((v) => !v)}
              prod={prod}
              onDelKey={() => (prod ? askDelete() : delKey())}
              onDelMember={(m) => (prod ? askDelete(m) : delKey(m))}
              onExpire={expireKey}
              onAdd={addToKey}
              onRefresh={() => rereadKey()}
              onLoadMore={loadMoreValue}
            />
          ) : !pickedConn && conns.length > 0 ? (
            <SavedStart title="No key open yet" what="connections" action="Use" items={conns.map((c) => ({ name: c.name, hint: `${c.host}:${c.port || '6379'}` }))} onOpen={applyConn} />
          ) : (
            <Empty
              title="No key open yet"
              hint={
                <>
                  Connect on the left (now <code>{url.replace(/^rediss?:\/\/([^@]*@)?/, '').replace(/\/\d+$/, '')}</code>), press <kbd>Scan</kbd>, then
                  click a key to view, edit and expire its value.
                </>
              }
            >
              <button
                className="btn-secondary btn-sm"
                onClick={() => clickExample(EXAMPLES.redis)}
                onMouseLeave={exampleArm.disarm}
                onBlur={exampleArm.disarm}
              >
                {exampleArm.showsArmed('example') ? confirmLabel('replace your connection') : 'Try 127.0.0.1:6379'}
              </button>
            </Empty>
          )}
        </div>

        <div hidden={rtab !== 'commands'} role="tabpanel" id="redis-view-commands" aria-label="Commands view">
          <CommandsTab
            url={url}
            conn={pickedConn}
            prod={prod}
            secrets={secrets}
            targetKey={commandsKey}
            goneKey={goneKey}
            hintType={view?.type}
            prepared={prepared}
            aiReads={aiReads}
            connChanged={!!connBefore && buildUrl(connBefore) !== url}
            onPutBack={putConnBack}
            onAiSettled={() => setConnBefore(null)}
          />
        </div>

        <div hidden={rtab !== 'lua'} role="tabpanel" id="redis-view-lua" aria-label="Lua view">
          <LuaTab url={url} conn={pickedConn} prod={prod} secrets={secrets} post={post} />
        </div>

        <div hidden={rtab !== 'pubsub'} role="tabpanel" id="redis-view-pubsub" aria-label="Pub / Sub view">
          <Section flush title="Publish" hint="Pub/Sub is independent of keys. Send a message to a channel, or listen below.">
            <label htmlFor="redis-pub-channel" className="field-first">Channel</label>
            <input
              id="redis-pub-channel"
              className="w-md"
              placeholder="events"
              value={channel}
              spellCheck={false}
              onChange={(e) => setChannel(e.target.value)}
            />
            <label htmlFor="redis-pub-message">Message</label>
            <LongField
              id="redis-pub-message"
              placeholder='{"event":"ping"}'
              value={pubMsg}
              spellCheck={false}
              onChange={setPubMsg}
              onEnter={() => publish()}
            />
            <div className="inline mt-2">
              <button
                className="btn-primary"
                disabled={!!pubStatus?.busy || !channel.trim()}
                onClick={publish}
                title="Publish this message to the channel"
              >
                {pubStatus?.busy ? 'Publishing…' : 'Publish'}
              </button>
              {channel.trim() ? (
                <span className="hint m-0">
                  <kbd>Enter</kbd> in the message also publishes
                </span>
              ) : (
                <span className="hint m-0">Enter a channel first.</span>
              )}
            </div>
            <OutcomeView o={pubStatus} secrets={secrets} />
          </Section>

          <Section
            title="Subscribe"
            hint={
              <>
                Comma-separated channels. <code>*</code> is a wildcard, e.g. <code>events:*</code>, or <code>*</code> for all.
              </>
            }
          >
            <div className="row">
              <LongField
                className="grow"
                placeholder="channel1, channel2"
                aria-label="Channels to subscribe to"
                value={subChannels}
                disabled={subscribing}
                onChange={setSubChannels}
                onEnter={() => connect()}
              />
              <button
                className={subscribing ? 'btn-secondary btn-on' : 'btn-primary'}
                disabled={!subscribing && !subChannels.trim()}
                onClick={subscribing ? disconnect : connect}
                title={subscribing ? 'Stop listening on these channels' : subChannels.trim() ? 'Start listening on these channels' : 'Enter a channel first'}
              >
                {subscribing ? 'Disconnect' : 'Connect'}
              </button>
            </div>
            <div className="inline mt-2">
              <ConnPill state={subState} text={subText} />
            </div>
            <OutcomeView o={subStatus} secrets={secrets} />
            {feed.length > 0 ? (
              <>
                <div className="feed-head">
                  <span className="count">{fq ? `${shownFeed.length} / ${plural(feed.length, 'message')}` : plural(feed.length, 'message')}</span>
                  <input
                    className="grow"
                    placeholder="Filter messages"
                    aria-label="Filter messages"
                    value={feedFilter}
                    spellCheck={false}
                    onChange={(e) => setFeedFilter(e.target.value)}
                  />
                  <span className="spacer" />
                  <button
                    className="btn-ghost btn-sm"
                    onClick={() =>
                      downloadJson(
                        'redis',
                        'feed',
                        [...shownFeed].reverse().map(({ channel, message, at, note }) => ({ channel, message, at, ...(note ? { note } : {}) })),
                      )
                    }
                    title="Save the messages shown (with the filter applied) as a JSON file, oldest first"
                  >
                    Export JSON
                  </button>
                  <button className="btn-ghost btn-sm" onClick={() => setFeed([])} title="Discard the messages received so far">
                    Clear
                  </button>
                </div>
                <div className="feed">
                  {shownFeed.map((f) => (
                    <FeedRow key={f.id} channel={f.channel} at={f.at} text={f.message} meta={f.note} pretty={!f.note} copy clip />
                  ))}
                </div>
              </>
            ) : (
              <Empty
                compact
                className="mt-3"
                title={subState === 'live' ? 'No messages yet' : 'Not listening yet'}
                hint={
                  subState === 'live' ? (
                    'Messages published to these channels appear here, newest first.'
                  ) : (
                    <>
                      Enter channels and press <kbd>Connect</kbd>; messages appear here, newest first.
                    </>
                  )
                }
              />
            )}
          </Section>
        </div>

        <div hidden={rtab !== 'info'} role="tabpanel" id="redis-view-info" aria-label="Info view">
          <InfoTab url={url} secrets={secrets} />
        </div>
      </div>
    </Halves>
  );
}

// ── INFO dashboard ───────────────────────────────────────────────────────────
function InfoTab({ url, secrets }: { url: string; secrets: string[] }) {
  const [sections, setSections] = useState<Record<string, Record<string, string>> | null>(null);
  const [infoStatus, setInfoStatus] = useState<Outcome | null>(null);
  const loading = !!infoStatus?.busy;

  const refresh = async () => {
    if (loading) return;
    setInfoStatus(running('Loading…'));
    const r = await post('info', { url });
    if (!r.ok) return setInfoStatus(failed(r));
    setSections(r.sections);
    setInfoStatus(succeeded(r, 'Server stats loaded'));
  };

  // the handful of stats that actually matter at a glance
  const pick = (section: string, key: string) => sections?.[section]?.[key] ?? '-';
  const hits = Number(sections?.stats?.keyspace_hits);
  const misses = Number(sections?.stats?.keyspace_misses);
  const hitRate = Number.isFinite(hits) && Number.isFinite(misses) && hits + misses > 0 ? `${((hits / (hits + misses)) * 100).toFixed(1)}%` : '-';
  const maxmem = sections?.memory?.maxmemory;
  const CARDS: [string, string, string?][] = [
    ['version', pick('server', 'redis_version')],
    ['role', pick('replication', 'role')],
    ['uptime (days)', pick('server', 'uptime_in_days')],
    ['clients', pick('clients', 'connected_clients')],
    ['memory', pick('memory', 'used_memory_human')],
    ['peak memory', pick('memory', 'used_memory_peak_human')],
    [
      'max memory',
      maxmem === '0' ? 'no limit' : pick('memory', 'maxmemory_human'),
      'maxmemory: past it, the eviction policy decides what goes',
    ],
    ['eviction policy', pick('memory', 'maxmemory_policy')],
    ['ops/sec', pick('stats', 'instantaneous_ops_per_sec')],
    ['hit rate', hitRate, 'keyspace hits ÷ (hits + misses) since the server started'],
    ['keyspace hits', pick('stats', 'keyspace_hits'), 'Reads that found their key, since the server started'],
    ['evicted keys', pick('stats', 'evicted_keys')],
  ];
  const keyspace = sections?.keyspace ?? {};

  return (
    <div>
      <div className="inline mb-3">
        <button className="btn-secondary" disabled={loading} onClick={refresh} title="Read INFO from the connected instance">
          {loading ? 'Loading…' : 'Load server stats'}
        </button>
        <span className="hint m-0">Version, role, memory and its limit, clients, hit rate and ops/sec from INFO.</span>
      </div>
      <OutcomeView o={infoStatus} secrets={secrets} />
      {!sections && (
        <Empty
          compact
          title="No server stats yet"
          hint={
            <>
              Press <kbd>Load server stats</kbd> to read them from the connected instance.
            </>
          }
        />
      )}

      {sections && (
        <>
          <div className="info-cards">
            {CARDS.map(([label, v, title]) => (
              <div key={label} className="info-card" title={title}>
                <div className="info-card-v">{v}</div>
                <div className="info-card-k">{label}</div>
              </div>
            ))}
          </div>
          {Object.keys(keyspace).length > 0 && (
            <>
              <div className="subhead">Keyspace</div>
              <table className="rtable">
                <tbody>
                  {Object.entries(keyspace).map(([db, v]) => (
                    <tr key={db}>
                      <td>{db}</td>
                      <td>{v}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </>
          )}
        </>
      )}
    </div>
  );
}

// ── key export, beside the key browser ──────────────────────────────────────
function ExportKeys({ url, secrets, disabled }: { url: string; secrets: string[]; disabled: boolean }) {
  const [exportStatus, setExportStatus] = useState<Outcome | null>(null);
  // keys that could not be read in full, from the last export
  const [exportFailed, setExportFailed] = useState<{ key: string; error: string }[]>([]);
  const [exportMatch, setExportMatch] = useState('*');
  const exporting = !!exportStatus?.busy;

  const doExport = async () => {
    if (exporting) return;
    setExportStatus(running('Exporting…'));
    setExportFailed([]);
    const r = await post('export', { url, match: exportMatch, limit: 2000 });
    if (!r.ok) return setExportStatus(failed(r));
    downloadJson('redis', 'keys', r.data);
    const bad: { key: string; error: string }[] = r.failed ?? [];
    setExportFailed(bad);
    setExportStatus(
      succeeded(
        r,
        `Exported ${plural(r.count, 'key')}${bad.length ? `, ${bad.length} with errors (listed below and under "error" in the file)` : ''}${r.truncated ? ' (capped: narrow the pattern for more)' : ''}`,
      ),
    );
  };

  return (
    <Section title="Export keys" hint="A JSON file of the keys matching a pattern (* is a wildcard): type, TTL and value, up to 2000 keys.">
      <div className="row row-tight">
        <LongField className="grow" value={exportMatch} spellCheck={false} aria-label="Export pattern" placeholder="myprefix:*" onChange={setExportMatch} />
        <button className="btn-secondary" disabled={exporting || disabled} onClick={doExport} title="Download matching keys and values as JSON">
          {exporting ? 'Exporting…' : 'Export JSON'}
        </button>
      </div>
      <OutcomeView o={exportStatus} secrets={secrets} />
      {exportFailed.length > 0 && (
        <table className="rtable">
          <thead>
            <tr>
              <th>key</th>
              <th>error</th>
            </tr>
          </thead>
          <tbody>
            {exportFailed.map((f) => (
              <tr key={f.key}>
                <td className="mono break">{f.key}</td>
                <td className="break">{f.error}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Section>
  );
}

/** Ids for command batches, so Cancel names the one to stop. */
let batchSeq = 0;

/** Characters of a reply drawn at first; the rest is a click away (and in Copy / Export). */
const REPLY_SHOWN = 64 * 1024;

/** One command's reply: long ones drawn in part until asked for. */
function ReplyBody({ r }: { r: { ok: boolean; reply?: unknown; error?: string; cut?: number } }) {
  const [all, setAll] = useState(false);
  const text = r.ok ? JSON.stringify(r.reply) : `Error: ${r.error}`;
  const long = text.length > REPLY_SHOWN;
  return (
    <>
      <pre className="cell-json mt-1">{long && !all ? `${text.slice(0, REPLY_SHOWN)}…` : text}</pre>
      {(long || r.cut) && (
        <div className="hint">
          {r.cut ? `The reply was ${fmtBytes(r.cut)}: only its first 1 MB was sent here. Read less of it (SCAN, GETRANGE, HSCAN, LRANGE). ` : ''}
          {long && (
            <button className="btn-ghost btn-sm" onClick={() => setAll((a) => !a)}>
              {all ? 'Show less' : `Show all ${fmtBytes(text.length)}`}
            </button>
          )}
        </div>
      )}
    </>
  );
}

// ── commands chosen by the selected key's type ──────────────────────────────
// Free-form target key (root → drill down, may not exist yet) + multi-line
// batch runner + type-aware template chips. Run many at once.
function CommandsTab({
  url,
  conn,
  prod,
  secrets,
  targetKey,
  goneKey,
  hintType,
  prepared,
  aiReads,
  connChanged,
  onPutBack,
  onAiSettled,
}: {
  url: string;
  /** the saved connection's name, if it is one, and whether it or the server says production */
  conn: string;
  prod: boolean;
  secrets: string[];
  /** the key opened or drilled into; `n` changes with each pick, the same key again included */
  targetKey: { key: string; n: number };
  /** a key just deleted: Target key lets go of it */
  goneKey: { key: string; n: number } | null;
  hintType?: string;
  /** commands the AI assistant prepared, for the user to run */
  prepared?: { tag: AiTag & { conn: string }; commands: string; n: number } | null;
  aiReads: (conn: string) => boolean;
  /** the assistant's commands switched the connection: Put back restores it too */
  connChanged: boolean;
  onPutBack: () => void;
  /** the assistant's commands ran or were replaced: what they switched stays */
  onAiSettled: () => void;
}) {
  const [key, setKey] = useState(targetKey.key);
  const [script, setScript] = useState('');
  const [aiTag, setAiTag] = useState<(AiTag & { conn: string }) | null>(null);
  // the user's commands from before the assistant's, for them to put back
  const [before, setBefore] = useState<string | null>(null);
  useAiHeld('redis', [aiTag], () => {
    setAiTag(null);
    onAiSettled();
  });
  useEffect(() => {
    if (!prepared) return;
    if (aiTag) reportAiResult(aiTag, REPLACED);
    else setBefore(script);
    setScript(prepared.commands);
    setAiTag(prepared.tag);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [prepared?.n]);
  const runConfirm = useArmedConfirm();
  // follow the drilled/opened key without wiping an in-progress script
  useEffect(() => {
    if (targetKey.key) setKey(targetKey.key);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [targetKey.n]);
  // a deleted key is no target any more: templates would fill in a name that is gone
  useEffect(() => {
    if (goneKey) setKey((k) => (k === goneKey.key ? '' : k));
  }, [goneKey?.n]);
  const [results, setResults] = useState<
    { argv: string[]; ok: boolean; reply?: unknown; error?: string; ms?: number; cut?: number }[] | null
  >(null);
  // the whole batch: its time and record, or why it could not run
  const [batch, setBatch] = useState<Outcome | null>(null);
  const busy = !!batch?.busy;
  const batchId = useRef('');
  const [cancelling, setCancelling] = useState(false);
  const [history, setHistory] = useState<HistoryItem[]>(loadHistory);
  const [showHistory, setShowHistory] = useState(false);
  // every template, or only the open key's type and the general ones
  const [allTemplates, setAllTemplates] = useState(false);
  const saveHistory = (next: HistoryItem[]) => {
    setHistory(next);
    try {
      localStorage.setItem(LS_HISTORY, JSON.stringify(next));
    } catch {
      // full or blocked storage: history stays for this session only
    }
  };

  // the open key's type first (if known), and the general ones; the rest behind More
  const typed = hintType && TEMPLATES[hintType] ? hintType : null;
  const order = allTemplates
    ? [...(typed ? [typed] : []), ...Object.keys(TEMPLATES).filter((t) => t !== typed)]
    : typed
      ? [typed, 'generic']
      : ['string', 'generic'];

  const append = (tpl: string) => {
    const line = tpl.replaceAll('{k}', key || '<key>');
    setScript((s) => (s ? `${s.replace(/\n$/, '')}\n${line}` : line));
  };

  // every command line's arguments, and the lines redis-cli would refuse (a quote left open):
  // none of the batch runs while one is there, so nothing goes out cut short
  const parsed = script.split('\n').flatMap((raw, i) => {
    const l = raw.trim();
    return l && !l.startsWith('#') ? [{ line: i + 1, ...splitArgs(l) }] : [];
  });
  const badLine = parsed.find((p): p is { line: number; error: string } => 'error' in p);
  const argvs = parsed.flatMap((p) => ('args' in p && p.args.length ? [p.args] : []));
  // Commands that empty, delete or reconfigure run on a second click naming the server.
  const danger = redisChange(argvs);
  // The confirmation is for this script on this server: editing either asks again.
  const runKey = `${url}\n${script}`;
  const where = scopeOf(targetOf(url), argvs);
  const cancel = async () => {
    if (!batchId.current) return;
    setCancelling(true);
    // the batch's own request answers once the server side has stopped
    await fetch('/api/redis/cmd-cancel', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ id: batchId.current }) }).catch(() => {});
  };
  // in production, asked in a dialog in red: for this script on this server only, as the click is
  const [asking, setAsking] = useState('');
  const runClick = () => {
    if (!argvs.length || busy || badLine) return;
    if (danger && prod) return setAsking(runKey);
    if (danger && !runConfirm.isArmed(runKey)) return runConfirm.arm(runKey);
    void runAll();
  };
  const runAll = async () => {
    runConfirm.disarm();
    setBatch(running('Running…'));
    const id = `${Date.now().toString(36)}-${++batchSeq}`;
    batchId.current = id;
    const r = await post('cmd-batch', { url, argvs, id });
    batchId.current = '';
    setCancelling(false);
    const at = new Date().toISOString();
    // the assistant's commands, reported once: the replies and errors only while they run on its
    // connection and that one is AI can read, since an error can carry data out as well
    if (aiTag) {
      const res = (r.ok ? r.results : []) as { argv: string[]; ok: boolean; reply?: unknown; error?: string }[];
      const failed = res.filter((x) => !x.ok).length;
      reportAiResult(
        aiTag,
        !aiReads(aiTag.conn)
          ? { ok: !!r.ok && failed === 0, commands: argvs.length, failed, read: false }
          : !r.ok
            ? { ok: false, error: String(r.error ?? 'failed') }
            : { ok: failed === 0, commands: res.length, failed, cancelled: r.cancelled || undefined, replies: res.map((x) => ({ command: x.argv[0], ok: x.ok, reply: x.ok ? x.reply ?? null : undefined, error: x.error })) },
      );
      setAiTag(null);
      onAiSettled();
    }
    if (r.ok) {
      const res = r.results as NonNullable<typeof results>;
      const bad = res.filter((x) => !x.ok).length;
      // the target key these commands deleted is let go of, as Delete key does
      if (targetDeleted(res, key)) setKey('');
      setResults(res);
      setBatch({
        ...succeeded(
          r,
          r.cancelled
            ? `Cancelled: ${res.length - bad} of ${plural(res.length, 'command')} ran`
            : bad
              ? `${res.length - bad} of ${plural(res.length, 'command')} ok, ${bad} failed`
              : `${plural(res.length, 'command')} ok`,
        ),
        warn: bad > 0,
      });
      saveHistory(
        addHistory(
          history,
          res.map((x) => ({
            at,
            command: x.argv.join(' '),
            ok: x.ok,
            error: x.error,
            ms: x.ms,
          })),
        ),
      );
    } else {
      setResults(null);
      setBatch(failed(r));
      // the server's copy of the commands has passwords masked (AUTH, CONFIG SET requirepass…)
      const shown: string[][] = Array.isArray(r.argvs) ? r.argvs : argvs.map((a) => [a[0], ...(a.length > 1 ? ['…'] : [])]);
      saveHistory(
        addHistory(
          history,
          shown.map((a) => ({ at, command: a.join(' '), ok: false, error: String(r.error ?? 'failed'), ms: r.durationMs })),
        ),
      );
    }
  };

  const okCount = results?.filter((r) => r.ok).length ?? 0;
  const replyText = (r: { ok: boolean; reply?: unknown; error?: string }) =>
    r.ok ? (typeof r.reply === 'string' ? r.reply : JSON.stringify(r.reply, null, 2)) : `Error: ${r.error}`;

  return (
    <div>
      {danger && asking === runKey && (
        <ConfirmChange
          title={`Run ${danger}?`}
          where={[conn, where].filter(Boolean).join(' · ')}
          prod
          confirm={`Run ${plural(argvs.length, 'command')}`}
          onConfirm={() => {
            setAsking('');
            void runAll();
          }}
          onCancel={() => setAsking('')}
        >
          <p className="confirm-what">{dangerHint(danger)}.</p>
          <pre className="confirm-text">{script.trim()}</pre>
        </ConfirmChange>
      )}
      {aiTag && (
        <AiNote
          tag={aiTag}
          putBack={
            before?.trim() || connChanged
              ? {
                  label: connChanged ? 'Put back my commands and connection' : 'Put back my commands',
                  onClick: () => {
                    setScript(before ?? '');
                    reportAiResult(aiTag, PUT_BACK);
                    setAiTag(null);
                    setBefore(null);
                    onPutBack();
                  },
                }
              : null
          }
        >
          Check the commands, then Run; the assistant reads{' '}
          {aiReads(aiTag.conn) ? `the replies (${aiTag.conn} is AI can read)` : `only whether they worked (${aiTag.conn} is not AI can read, or not the connection in use)`}.
        </AiNote>
      )}
      <div className="hint m-0 mb-2">
        Run any Redis commands, one per line. Insert a template below, edit it, then press <kbd>Run</kbd>.
      </div>

      <label className="field-first" htmlFor="redis-target-key">Target key</label>
      <LongField
        id="redis-target-key"
        value={key}
        spellCheck={false}
        placeholder="myprefix:sub:key"
        onChange={setKey}
      />
      <div className="hint">
        Fills <code>{'{k}'}</code> in the templates. Opening a key on the left sets it.
      </div>

      <label>Insert a template</label>
      {order.map((t) => (
        <div key={t} className="tpl-group">
          <span className="tpl-type">{t}</span>
          {TEMPLATES[t].map(({ tpl, desc }) => (
            <button
              type="button"
              key={tpl}
              className="chip chip-mono"
              title={`${tpl.split(' ')[0]}: ${desc}\n\n${tpl.replaceAll('{k}', key || '<key>')}`}
              onClick={() => append(tpl)}
            >
              {tpl.split(' ')[0]}
            </button>
          ))}
        </div>
      ))}
      <button className="btn-ghost btn-sm" aria-expanded={allTemplates} onClick={() => setAllTemplates((a) => !a)}>
        {allTemplates ? 'Fewer templates' : 'More templates (every type)'}
      </button>

      <label htmlFor="redis-commands">Commands</label>
      <textarea
        id="redis-commands"
        rows={10}
        value={script}
        spellCheck={false}
        placeholder={`TTL user:1\nHGETALL user:1\nSADD tags a b`}
        onChange={(e) => setScript(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) runClick();
        }}
      />
      {badLine && (
        <div className="error" role="alert">
          Invalid argument(s) on line {badLine.line}: {badLine.error}. Nothing is run until it is fixed, as redis-cli refuses it.
        </div>
      )}
      <div className="hint">
        Quotes group words, and <code>\"</code> or <code>\'</code> puts a quote inside them, as in redis-cli. <code>#</code> starts a
        comment. Each command waits up to 30 s for its reply; SUBSCRIBE and MONITOR belong in Pub / Sub.
      </div>
      <div className="inline mt-2">
        {busy ? (
          <button className="btn-secondary" disabled={cancelling} onClick={cancel} title="Stop the command waiting now; the rest are not run">
            {cancelling ? 'Cancelling…' : 'Cancel'}
          </button>
        ) : (
          <button
            className={`btn-primary ${runConfirm.showsArmed(runKey) ? 'btn-danger btn-on btn-wrap' : ''}`}
            disabled={!script.trim() || !!badLine}
            onClick={runClick}
            onBlur={runConfirm.disarm}
            onMouseLeave={runConfirm.disarm}
            title={badLine ? `Line ${badLine.line} cannot be read: fix it first` : 'Run every command line in order'}
          >
            {runConfirm.showsArmed(runKey) ? confirmLabel(`run ${danger}`, where) : 'Run'}
          </button>
        )}
        {busy ? (
          <span className="hint m-0">Running…</span>
        ) : badLine ? null : script.trim() && danger ? (
          <span className="hint m-0 text-warn">
            {dangerHint(danger)}: Run asks once more.
          </span>
        ) : script.trim() ? (
          <span className="hint m-0">
            <kbd>{MOD_KEY}</kbd> runs
          </span>
        ) : (
          <span className="hint m-0">Enter a command first.</span>
        )}
        <button
          className="btn-ghost"
          disabled={busy}
          onClick={() => {
            setScript('');
            setResults(null);
            setBatch(null);
          }}
          title="Empty the command box and drop the results"
        >
          Clear
        </button>
        <span className="spacer" />
        <button
          className={`btn-ghost btn-sm ${showHistory ? 'btn-on' : ''}`}
          aria-pressed={showHistory}
          onClick={() => setShowHistory((v) => !v)}
          title="Commands run before, newest first"
        >
          History ({history.length})
        </button>
      </div>

      {showHistory && (
        <Section
          title={
            <>
              History <span className="count">(last {HISTORY_MAX}, kept in this browser)</span>
            </>
          }
          actions={
            <ConfirmButton action="clear history" className="btn-ghost btn-sm btn-danger" disabled={!history.length} onConfirm={() => saveHistory([])} title="Forget every command in the history">
              Clear history
            </ConfirmButton>
          }
        >
          {history.length ? (
            <div className="history">
              {history.map((h, i) => (
                <button
                  type="button"
                  key={`${h.at}-${i}`}
                  className={`hist-item ${h.ok ? 'hist-ok' : 'hist-bad'}`}
                  title="Add this command to the command box"
                  onClick={() => setScript((s) => (s ? `${s.replace(/\n$/, '')}\n${h.command}` : h.command))}
                >
                  <div className="hist-head">
                    <code className="break">{h.command}</code>
                    <span>
                      {h.ms != null && `${h.ms} ms · `}
                      {new Date(h.at).toLocaleString()}
                    </span>
                  </div>
                  {!h.ok && h.error && <div className="hist-body">Error: {h.error}</div>}
                </button>
              ))}
            </div>
          ) : (
            <Empty compact title="No history yet" hint="Commands you run appear here." />
          )}
        </Section>
      )}

      <OutcomeView o={batch} secrets={secrets} />

      {results ? (
        <Section
          title={
            <>
              Replies <span className="count">({okCount}/{results.length} ok)</span>
            </>
          }
          actions={
            <>
              <CopyButton
                label="Copy replies"
                title="Copy every command and its reply as JSON"
                text={() => JSON.stringify(results, null, 2)}
              />
              <button
                className="btn-ghost btn-sm"
                onClick={() => downloadJson('redis', 'replies', results)}
                title="Save every command and its reply as a JSON file"
              >
                Export JSON
              </button>
              <button
                className="btn-ghost btn-sm"
                onClick={() => {
                  setResults(null);
                  setBatch(null);
                }}
                title="Discard these replies"
              >
                Clear
              </button>
            </>
          }
        >
          <div className="history">
            {results.map((r, i) => (
              <div key={i} className={`hist-item ${r.ok ? 'hist-ok' : 'hist-bad'}`}>
                <div className="hist-head">
                  <code className="cmd-preview break">{r.argv.join(' ')}</code>
                  <span>
                    {r.ms != null && `${r.ms} ms`}
                    <CopyButton label="Copy reply" title="Copy this reply" text={() => replyText(r)} />
                  </span>
                </div>
                <ReplyBody r={r} />
              </div>
            ))}
          </div>
        </Section>
      ) : (
        <Empty
          compact
          className="mt-4"
          title="No replies yet"
          hint={
            <>
              Insert a template above or type a line like <code>TTL user:1</code>, then press <kbd>Run</kbd>.
            </>
          }
        />
      )}
    </div>
  );
}

/** How much of a field, member or element a row shows before it opens the full value: more than
 *  a DB cell, since a row here is one value rather than one column of many. */
const REDIS_CELL_CHARS = 300;

function Cell({ value, fmtJsonOn }: { value: string; fmtJsonOn: boolean }) {
  return <LongValue cell text={value} pretty={fmtJsonOn} limit={REDIS_CELL_CHARS} />;
}

const ValueRows = memo(function ValueRows({
view,
fmtJsonOn,
prod,
onDelMember,
}: {
view: RedisKeyView;
fmtJsonOn: boolean;
/** production: `onDelMember` asks by itself, so one click calls it */
prod: boolean;
onDelMember: (m: string) => void;
}) {
  const arm = useArmedConfirm();
  // A value that is not text is shown escaped: removing a member by its escaped form would miss
  // it (or hit another), so the per-row remove is not offered.
  const delX = (key: string, label: string, member: string) =>
    view.binary ? null : (
      <button
        type="button"
        className={`del-x ${arm.showsArmed(key) ? 'del-x-armed' : ''}`}
        aria-label={label}
        title={arm.showsArmed(key) ? confirmLabel('remove') : label}
        onClick={() => (prod || arm.isArmed(key) ? (arm.disarm(), onDelMember(member)) : arm.arm(key))}
        onMouseLeave={arm.disarm}
        onBlur={arm.disarm}
      >
        {arm.showsArmed(key) ? confirmLabel('remove') : '✕'}
      </button>
    );
  // a module's type (RedisJSON, TimeSeries…) has no value read here: say which command reads it
  if (!KNOWN_TYPES.has(view.type) || (view.type !== 'string' && !Array.isArray(view.value))) {
    const cmd = (MODULE_READ[view.type] ?? 'TYPE {k}').replaceAll('{k}', view.key);
    return (
      <Empty
        compact
        title={`This panel does not show ${view.type} values`}
        hint={
          <>
            Read it in Commands, e.g. <code>{cmd}</code>. Set TTL and Delete key still work.
          </>
        }
      />
    );
  }
  if (view.type === 'string') {
    return <LongValue text={String(view.value ?? '')} pretty={fmtJsonOn} title={view.key} />;
  }
  if (view.type === 'hash' || view.type === 'zset') {
    // rows are [field, value] for a hash and [member, score] for a zset: the first is the name
    const pairs = view.value as [string, string][];
    const isZ = view.type === 'zset';
    const what = isZ ? 'this member' : 'this field';
    return (
      <table className="rtable">
        <thead>
          <tr>
            <th>{isZ ? 'member' : 'field'}</th>
            <th>{isZ ? 'score' : 'value'}</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {pairs.map(([name, v], i) => (
            <tr key={i}>
              <td><Cell value={name} fmtJsonOn={fmtJsonOn} /></td>
              <td><Cell value={v} fmtJsonOn={fmtJsonOn} /></td>
              <td>
                {delX(`p${i}`, `Remove ${what} from ${view.key}`, name)}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    );
  }
  if (view.type === 'stream') {
    const entries = (view.value ?? []) as StreamEntry[];
    return (
      <table className="rtable">
        <thead>
          <tr>
            <th>id</th>
            <th>fields</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {entries.map((e) => (
            <tr key={e.id}>
              <td className="mono">{e.id}</td>
              <td>
                <table className="rtable kv-table">
                  <tbody>
                    {e.fields.map(([f, v], j) => (
                      <tr key={j}>
                        <td className="mono">{f}</td>
                        <td><Cell value={v ?? ''} fmtJsonOn={fmtJsonOn} /></td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </td>
              <td>
                {delX(`e${e.id}`, `Delete entry ${e.id} from ${view.key} (XDEL)`, e.id)}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    );
  }
  const arr = view.value as string[];
  return (
    <table className="rtable">
      <tbody>
        {arr.map((v, i) => (
          <tr key={i}>
            <td><Cell value={v} fmtJsonOn={fmtJsonOn} /></td>
            <td>
              {delX(`a${i}`, `Remove this ${view.type === 'set' ? 'member' : 'element'} from ${view.key}`, v)}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
});

function KeyDetail({
  view,
  read,
  edit,
  secrets,
  fmtJsonOn,
  onToggleFmt,
  onDelKey,
  onDelMember,
  onExpire,
  onAdd,
  onRefresh,
  onLoadMore,
  latest,
  prod,
}: {
  view: RedisKeyView;
  /** production: `onDelKey` and `onDelMember` ask by themselves, in a dialog */
  prod: boolean;
  read: Outcome | null;
  edit: Outcome | null;
  latest: 'read' | 'edit';
  secrets: string[];
  fmtJsonOn: boolean;
  onToggleFmt: () => void;
  onDelKey: () => void;
  onDelMember: (m: string) => void;
  /** the TTL as typed: checked before it is sent */
  onExpire: (ttl: string) => void;
  /** whether it was saved, so the form can empty its inputs */
  onAdd: (payload: Record<string, unknown>) => Promise<boolean>;
  onRefresh: () => void;
  onLoadMore: () => void;
}) {
  const [ttlInput, setTtlInput] = useState('');
  // Deleting the whole key is the destructive one here; removing a single
  // member is cheap and undone by adding it back, so only the key arms.
  const delArmed = useArmedConfirm();
  const color = TYPE_COLORS[view.type] ?? 'var(--text-dim)';
  const delMember = useStableCallback(onDelMember);
  const editBusy = !!edit?.busy;
  const known = KNOWN_TYPES.has(view.type);

  const copyValue = () => (typeof view.value === 'string' ? view.value : JSON.stringify(view.value, null, 2));

  const shown = Array.isArray(view.value) ? (view.value as unknown[]).length : 0;
  const count = Array.isArray(view.value)
    ? view.total != null && view.total > shown
      ? ` · ${plural(view.total, 'item')} (showing first ${shown})`
      : ` · ${plural(shown, 'item')}`
    : '';

  return (
    <div>
      <div className="status break" style={{ background: `color-mix(in srgb, ${color} 12%, transparent)`, color, borderColor: `color-mix(in srgb, ${color} 45%, transparent)` }}>
        <span>{view.type}</span>
        <span className="sep">·</span>
        <span>{view.key}</span>
        <span className="sep">·</span>
        <span>{view.ttl === -1 ? 'No expiry' : view.ttl === -2 ? 'Gone' : `TTL ${view.ttl} s`}</span>
        {count && (
          <>
            <span className="sep">·</span>
            <span>{count.replace(/^ · /, '')}</span>
          </>
        )}
      </div>
      <OutcomeView o={latest === 'edit' && edit ? edit : read} secrets={secrets} />
      <div className="result-bar">
        <input
          className="w-md"
          placeholder="TTL seconds"
          title="Whole seconds, or -1 for no expiry"
          aria-label="New TTL in seconds"
          inputMode="numeric"
          value={ttlInput}
          onChange={(e) => setTtlInput(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && ttlInput.trim() && !editBusy && onExpire(ttlInput)}
        />
        <button
          className="btn-secondary btn-sm"
          disabled={!ttlInput.trim() || editBusy}
          onClick={() => onExpire(ttlInput)}
          title="Set this key's TTL in whole seconds; -1 removes the expiry"
        >
          Set TTL
        </button>
        <span className="spacer" />
        {known && (
          <button
            className={`btn-ghost btn-sm ${fmtJsonOn ? 'btn-on' : ''}`}
            aria-pressed={fmtJsonOn}
            onClick={onToggleFmt}
            title="Pretty-print values that parse as JSON"
          >
            Format JSON
          </button>
        )}
        <button className="btn-ghost btn-sm" disabled={!!read?.busy} onClick={onRefresh} title="Read this key again">
          {read?.busy ? 'Reading…' : 'Refresh'}
        </button>
        {known && (
          <CopyButton
            label="Copy value"
            text={copyValue}
            title={view.binary ? 'Copy the whole value as shown (escaped text, not the original bytes)' : 'Copy the whole value'}
          />
        )}
        <button
          disabled={editBusy}
          className={`btn-secondary btn-sm btn-danger ${delArmed.showsArmed('key') ? 'btn-on' : ''}`}
          onClick={() => (prod || delArmed.isArmed('key') ? onDelKey() : delArmed.arm('key'))}
          onMouseLeave={delArmed.disarm}
          onBlur={delArmed.disarm}
          title={`Delete the whole key ${view.key}`}
        >
          {delArmed.showsArmed('key') ? confirmLabel('delete') : 'Delete key'}
        </button>
      </div>
      {view.type === 'string' && !view.binary ? (
        <StringEditor key={view.key} value={String(view.value ?? '')} busy={editBusy} fmtJsonOn={fmtJsonOn} hasTtl={view.ttl > 0} onSave={(value) => onAdd({ value })} />
      ) : (
        <ValueRows view={view} fmtJsonOn={fmtJsonOn} prod={prod} onDelMember={delMember} />
      )}
      {view.nextCursor && (
        <div className="more-row">
          <button className="btn-secondary btn-sm" disabled={!!read?.busy} onClick={onLoadMore} title="Append the next page of elements">
            {read?.busy ? 'Loading…' : `Load more (next ~500 of ${view.total})`}
          </button>
        </div>
      )}
      {view.binary ? (
        <div className="hint">
          Part of this value is not text, so it is shown as redis-cli writes it (<code>\xNN</code> for each byte) and
          cannot be edited here. Set TTL and Delete key still work. Copy value copies this escaped text, not the
          bytes.
        </div>
      ) : (
        known && view.type !== 'string' && <AddRow type={view.type as RedisType} busy={editBusy} onAdd={onAdd} />
      )}
    </div>
  );
}

/** A string value, and Edit to change it in place: the editor starts from the value as it is. */
function StringEditor({
  value,
  busy,
  fmtJsonOn,
  hasTtl,
  onSave,
}: {
  value: string;
  busy: boolean;
  fmtJsonOn: boolean;
  hasTtl: boolean;
  onSave: (value: string) => Promise<boolean>;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  if (draft === null)
    return (
      <>
        <LongValue text={value} pretty={fmtJsonOn} />
        <div className="inline addrow">
          <button className="btn-secondary" disabled={busy} onClick={() => setDraft(value)} title="Change this value in place">
            Edit value
          </button>
        </div>
      </>
    );
  const json = tryJson(draft) !== null;
  return (
    <div className="addrow">
      <textarea
        rows={Math.min(20, Math.max(6, draft.split('\n').length + 1))}
        value={draft}
        spellCheck={false}
        aria-label="Value"
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !busy) onSave(draft).then((ok) => ok && setDraft(null));
          if (e.key === 'Escape') setDraft(null);
        }}
      />
      <div className="inline mt-2">
        <button className="btn-primary" disabled={busy || draft === value} onClick={() => onSave(draft).then((ok) => ok && setDraft(null))}>
          {busy ? 'Saving…' : 'Save (SET)'}
        </button>
        <button className="btn-ghost" disabled={busy} onClick={() => setDraft(null)}>
          Cancel
        </button>
        {json && (
          <button className="btn-ghost btn-sm" disabled={busy} onClick={() => setDraft(tryJson(draft) ?? draft)} title="Indent the JSON being edited">
            Indent JSON
          </button>
        )}
        <span className="hint m-0">{hasTtl ? 'The key keeps its TTL.' : 'The key has no expiry; Set TTL gives it one.'}</span>
      </div>
    </div>
  );
}

/** A new stream entry (XADD): its id, `*` for the server to pick one, and its field/value pairs. */
function StreamAdd({ busy, onAdd }: { busy: boolean; onAdd: (p: Record<string, unknown>) => Promise<boolean> }) {
  const [id, setId] = useState('');
  const [pairs, setPairs] = useState<[string, string][]>([['', '']]);
  const filled = pairs.filter(([f, v]) => f.trim() || v);
  const unnamed = filled.some(([f]) => !f.trim());
  // an explicit id is two numbers, ms-seq, or ms-* for the server to pick the sequence
  const idBad = id.trim() !== '' && id.trim() !== '*' && !/^\d+(-(\d+|\*))?$/.test(id.trim());
  const set = (i: number, j: 0 | 1, v: string) => setPairs((ps) => ps.map((p, k) => (k === i ? ((j ? [p[0], v] : [v, p[1]]) as [string, string]) : p)));
  const add = () =>
    onAdd({ id: id.trim() || '*', fields: filled }).then((ok) => {
      if (ok) {
        setId('');
        setPairs([['', '']]);
      }
    });
  return (
    <div className="addrow">
      <label htmlFor="redis-xadd-id" className="field-first">New entry</label>
      <input
        id="redis-xadd-id"
        className="w-md mono"
        placeholder="* (auto)"
        aria-invalid={idBad || undefined}
        title="The entry id: * lets the server pick one; or milliseconds-sequence, e.g. 1700000000000-0"
        value={id}
        onChange={(e) => setId(e.target.value)}
      />
      {pairs.map(([f, v], i) => (
        <div key={i} className="row mt-2">
          <input className="w-md" placeholder="Field" aria-label={`Field ${i + 1}`} value={f} onChange={(e) => set(i, 0, e.target.value)} />
          <LongField className="grow" placeholder="Value" aria-label={`Value ${i + 1}`} value={v} onChange={(x) => set(i, 1, x)} />
          {pairs.length > 1 && (
            <button type="button" className="btn-ghost btn-sm" title="Remove this field" aria-label={`Remove field ${i + 1}`} onClick={() => setPairs((ps) => ps.filter((_, k) => k !== i))}>
              ✕
            </button>
          )}
        </div>
      ))}
      <div className="inline mt-2">
        <button type="button" className="btn-ghost btn-sm" onClick={() => setPairs((ps) => [...ps, ['', '']])}>
          + Field
        </button>
        <button
          className="btn-secondary"
          disabled={busy || !filled.length || unnamed || idBad}
          onClick={add}
          title={!filled.length ? 'Fill in at least one field' : unnamed ? 'Every value needs a field name' : 'Append this entry to the stream (XADD)'}
        >
          XADD
        </button>
      </div>
      {idBad && <div className="error">The id must be *, or milliseconds-sequence like 1700000000000-0.</div>}
      {unnamed && !idBad && <div className="error">Every value needs a field name.</div>}
    </div>
  );
}

function AddRow({ type, busy, onAdd }: { type: RedisType; busy: boolean; onAdd: (p: Record<string, unknown>) => Promise<boolean> }) {
  const [a, setA] = useState('');
  const [b, setB] = useState('');
  // a score is a number (or ±inf), checked before ZADD would refuse it
  const scoreBad = type === 'zset' && a.trim() !== '' && !/^[+-]?(inf|(\d+\.?\d*|\.\d+)(e[+-]?\d+)?)$/i.test(a.trim());
  const add = (payload: Record<string, unknown>) =>
    onAdd(payload).then((ok) => {
      // saved: the row is ready for the next one
      if (ok) {
        setA('');
        setB('');
      }
    });
  const btn = (label: string, title: string, payload: Record<string, unknown>, disabled = false) => (
    <button className="btn-secondary" disabled={busy || disabled} onClick={() => add(payload)} title={title}>
      {label}
    </button>
  );
  if (type === 'hash')
    return (
      <div className="row addrow">
        <input className="w-md" placeholder="Field" aria-label="Field" value={a} onChange={(e) => setA(e.target.value)} />
        <LongField className="grow" placeholder="Value" aria-label="Value" value={b} onChange={setB} />
        {btn('HSET', 'Set this field on the hash', { field: a, value: b })}
      </div>
    );
  if (type === 'zset')
    return (
      <>
        <div className="row addrow">
          <input className="w-sm" placeholder="Score" aria-label="Score" inputMode="decimal" aria-invalid={scoreBad || undefined} value={a} onChange={(e) => setA(e.target.value)} />
          <LongField className="grow" placeholder="Member" aria-label="Member" value={b} onChange={setB} />
          {btn('ZADD', 'Add this member with the given score', { score: a, member: b }, !a.trim() || scoreBad)}
        </div>
        {scoreBad && <div className="error">The score must be a number, e.g. 1, -2.5, 1e3 or +inf.</div>}
      </>
    );
  if (type === 'set')
    return (
      <div className="row addrow">
        <LongField className="grow" placeholder="Member" aria-label="Member" value={a} onChange={setA} />
        {btn('SADD', 'Add this member to the set', { member: a })}
      </div>
    );
  if (type === 'list')
    return (
      <div className="row addrow">
        <LongField className="grow" placeholder="Value" aria-label="Value" value={a} onChange={setA} />
        {btn('RPUSH', 'Append to the tail of the list', { value: a, left: false })}
        {btn('LPUSH', 'Prepend to the head of the list', { value: a, left: true })}
      </div>
    );
  if (type === 'stream') return <StreamAdd busy={busy} onAdd={onAdd} />;
  return null;
}
