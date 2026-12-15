import { useEffect, useRef, useState } from 'react';
import { useAiHeld, type AiTag } from '../../ai/assistant';
import { persistLater } from '../../components/ui';
import { pushFeed, type StreamState } from '../../lib/feed';
import { StreamSource } from '../../lib/streams';

/** A broker panel's tab: what is saved of it, plus what the assistant prepared there. */
interface StreamTab {
  id: number;
  /** something the AI assistant prepared on the saved connection `conn`; kept until it is used once */
  ai?: AiTag & { conn: string };
}

/** `m` without the entry of tab `id`: what a closed tab leaves behind is dropped. */
export const dropKey = <V>(m: Record<number, V>, id: number) => {
  const c = { ...m };
  delete c[id];
  return c;
};

interface Options<T extends StreamTab> {
  /** the panel: the AI target, and the server's `/api/<system>/consume` stream */
  system: 'kafka' | 'pulsar';
  /** where the tabs are saved (the live feeds are memory only) */
  storeKey: string;
  load: () => { tabs: T[]; activeId: number };
  newTab: (id: number, over?: Partial<T>) => T;
  /** whether tab `t` has what a stream needs; Connect does nothing otherwise */
  canOpen?: (t: T) => boolean;
  /** POST tab `t`'s settings for a ticket: the secrets travel in the body, the stream's URL names
   *  only the ticket. Never rejects. */
  open: (t: T, id: number) => Promise<{ ok?: boolean; id?: string; error?: string }>;
  /** the server's events whose data is a feed entry (a record, a warning, a notice) */
  frames: string[];
  /** the state an `error` event leaves: the server's failure, or a native one with no data */
  failed: (data: string | undefined) => StreamState;
  /** the broker ended the stream (a `close` event): the idle state's message; unset: not listened to */
  closed?: (data: string | undefined) => string;
  /** a tab closed: drop the panel's own per-tab state too */
  onClose?: (id: number) => void;
}

/**
 * The tabs of a broker panel (Kafka, Pulsar), each its own consumer: the saved tabs and the active
 * one, and per tab a live stream (a StreamSource on the shared socket) feeding a capped list. Every tab's stream keeps
 * running in the background while another tab is shown.
 */
export function useStreamTabs<T extends StreamTab, F extends object>(o: Options<T>) {
  const init = useRef<{ tabs: T[]; activeId: number } | null>(null);
  if (!init.current) init.current = o.load();
  const [tabs, setTabs] = useState<T[]>(init.current.tabs);
  const [activeId, setActiveId] = useState<number>(init.current.activeId);
  // what the assistant prepared here, for the list of what waits for the user and its Not now
  useAiHeld(
    o.system,
    tabs.map((t) => t.ai),
    (id) => setTabs((ts) => ts.map((t) => (t.ai?.id === id ? { ...t, ai: undefined } : t))),
    (id) => {
      const t = tabs.find((x) => x.ai?.id === id);
      if (t) setActiveId(t.id);
    },
  );
  const active = tabs.find((t) => t.id === activeId) ?? tabs[0];
  // the latest tabs, for a call that finishes after its tab moved to another topic
  const tabsRef = useRef(tabs);
  tabsRef.current = tabs;

  // per-tab runtime (memory only): the live feed, how many older entries fell off it, and the stream
  const [feeds, setFeeds] = useState<Record<number, F[]>>({});
  const [dropped, setDropped] = useState<Record<number, number>>({});
  const [consuming, setConsuming] = useState<Record<number, boolean>>({});
  const [states, setStates] = useState<Record<number, StreamState>>({});
  const esRefs = useRef<Map<number, StreamSource>>(new Map());
  // a stream whose settings are on their way to the server: Cancel before it opens drops it
  const opening = useRef<Map<number, number>>(new Map());
  const openSeq = useRef(0);

  useEffect(() => persistLater(o.storeKey, () => JSON.stringify({ tabs, activeId })), [tabs, activeId]);
  // close every stream on unmount
  useEffect(() => () => esRefs.current.forEach((es) => es.close()), []);

  const setActive = (fn: (t: T) => T) => setTabs((ts) => ts.map((t) => (t.id === active.id ? fn(t) : t)));
  const setA = <K extends keyof T>(k: K, v: T[K]) => setActive((t) => ({ ...t, [k]: v }));

  /** A new tab after the others, shown at once; `over`: what it starts with. */
  const addTab = (over?: Partial<T>) => {
    const id = Math.max(0, ...tabs.map((t) => t.id)) + 1;
    setTabs((ts) => [...ts, o.newTab(id, over)]);
    setActiveId(id);
    return id;
  };
  const closeTab = (id: number) => {
    if (tabs.length === 1) return;
    esRefs.current.get(id)?.close();
    esRefs.current.delete(id);
    opening.current.delete(id);
    const idx = tabs.findIndex((t) => t.id === id);
    const next = tabs.filter((t) => t.id !== id);
    setTabs(next);
    setFeeds((m) => dropKey(m, id));
    setDropped((m) => dropKey(m, id));
    setConsuming((m) => dropKey(m, id));
    setStates((m) => dropKey(m, id));
    o.onClose?.(id);
    if (id === activeId) setActiveId(next[Math.max(0, idx - 1)].id);
  };

  /** Whether tab `id` has a stream open (not one still on its way). */
  const streaming = (id: number) => !!esRefs.current.get(id);
  /** Whether tab `id` has a stream open or on its way. */
  const isOpen = (id: number) => !!(esRefs.current.get(id) || opening.current.get(id));

  /** Stop tab `id`'s stream and leave its state at `state`. */
  const stopStream = (id: number, state: StreamState) => {
    esRefs.current.get(id)?.close();
    esRefs.current.delete(id);
    opening.current.delete(id);
    setConsuming((m) => ({ ...m, [id]: false }));
    setStates((m) => ({ ...m, [id]: state }));
  };

  /** Connect tab `id`, or stop its stream (open or on its way). */
  const toggleConsume = async (id: number) => {
    if (isOpen(id)) return stopStream(id, { s: 'idle' });
    const t = tabs.find((x) => x.id === id);
    if (!t || (o.canOpen && !o.canOpen(t))) return;
    const ticket = ++openSeq.current;
    opening.current.set(id, ticket);
    // each connection is a session of its own: what an earlier one read (perhaps from another
    // offset or position) is not mixed into this one's list, as a Logs restart clears its lines
    clearFeed(id);
    setStates((m) => ({ ...m, [id]: { s: 'connecting' } }));
    setConsuming((m) => ({ ...m, [id]: true }));
    const r = await o.open(t, id);
    // cancelled, or started again, while the settings were on their way
    if (opening.current.get(id) !== ticket) return;
    opening.current.delete(id);
    if (!r.ok) return stopStream(id, { s: 'error', msg: r.error || "Conduit's server did not answer." });
    const es = new StreamSource(`/api/${o.system}/consume?id=${encodeURIComponent(r.id!)}`);
    // native open = HTTP stream established (not yet subscribed on the broker)
    es.onopen = () => setStates((m) => ({ ...m, [id]: m[id]?.s === 'live' ? m[id] : { s: 'connecting' } }));
    // server 'ready' = the broker subscription actually succeeded → truly listening
    es.addEventListener('ready', (e) => {
      setStates((m) => ({ ...m, [id]: { s: 'live', msg: (e as MessageEvent).data } }));
    });
    const push = (d: F) => {
      let fell = 0;
      setFeeds((f) => {
        const r = pushFeed(f[id] ?? [], d);
        fell = r.dropped;
        return { ...f, [id]: r.list };
      });
      if (fell) setDropped((m) => ({ ...m, [id]: (m[id] ?? 0) + fell }));
    };
    const frame = (e: Event) => {
      try {
        push(JSON.parse((e as MessageEvent).data));
      } catch {
        /* a malformed frame is dropped; the stream goes on */
      }
    };
    // a warning: the consumer hit an error it recovers from by itself (a failed ack, a message
    // that could not be read): the stream goes on, the feed says so
    for (const name of o.frames) es.addEventListener(name, frame);
    const closed = o.closed;
    // the broker ended the consumer (topic or subscription removed, unloaded): not an error of ours
    if (closed) es.addEventListener('close', (e) => stopStream(id, { s: 'idle', msg: closed((e as MessageEvent).data) }));
    // both server-sent 'error' events AND native connection failures land here. Native failures
    // (blocked by an IP whitelist, auth, broker down) carry no data → the stream would silently
    // retry forever, so we stop & flag it.
    es.addEventListener('error', (e) => stopStream(id, o.failed((e as MessageEvent).data)));
    esRefs.current.set(id, es);
  };

  /** Discard what tab `id` received so far. */
  const clearFeed = (id: number) => {
    setFeeds((f) => ({ ...f, [id]: [] }));
    setDropped((m) => ({ ...m, [id]: 0 }));
  };

  return {
    tabs,
    setTabs,
    activeId,
    setActiveId,
    active,
    tabsRef,
    setActive,
    setA,
    addTab,
    closeTab,
    feed: feeds[active.id] ?? [],
    dropped: dropped[active.id] ?? 0,
    consuming: !!consuming[active.id],
    /** tab `id`'s stream state; undefined: never connected */
    stateOf: (id: number): StreamState | undefined => states[id],
    streaming,
    isOpen,
    toggleConsume,
    clearFeed,
  };
}
