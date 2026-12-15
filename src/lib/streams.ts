/**
 * Every stream the window keeps open goes over one WebSocket, `/api/streams` (see
 * `server/streams.rs`). A browser keeps at most six HTTP/1.1 connections to one host and an
 * `EventSource` or a streamed `fetch` holds one for as long as it is open, so a few streams (a
 * Kafka consumer, Redis Pub/Sub, a followed pod, the assistant's events, a rollout watch) left a
 * DB query or a store save queued behind them. WebSockets are outside that pool.
 *
 * `new StreamSource(url)` stands in for `new EventSource(url)`, and `streamFetch(path, init)` for a
 * `fetch` whose body is read as it arrives. Each opens a channel on the shared socket; the request
 * goes through the server's router as any other, with the same session check.
 */

/** What a channel reports, in order: its head, pieces of its body, then its end or a failure. */
interface ChannelEvents {
  head: (status: number, headers: Record<string, string>) => void;
  data: (bytes: Uint8Array) => void;
  end: () => void;
  /** the channel broke off: the socket to Conduit closed, or the body failed on the server.
   *  `final` when Conduit refused the socket itself (401, 403): opening it again cannot help. */
  fail: (why: string, final: boolean) => void;
}

interface OpenRequest {
  method?: string;
  path: string;
  headers?: Record<string, string>;
  body?: string;
}

/** An open channel: `close` it, and say how many bytes of its body were `read`. */
export interface Channel {
  close(): void;
  read(n: number): void;
}

/** The largest open frame sent, in bytes: the HTTP request body limit. The server's socket reads
 *  frames up to 64 MiB (`MAX_MESSAGE` in `server/streams.rs`) and closes the whole socket, every
 *  stream on it, past that; a larger request fails on its own channel instead. */
export const MAX_OPEN = 48 * 1024 * 1024;

/** Bytes read on a channel before the page tells the server (`more`). The server sends at most
 *  `WINDOW` (1 MiB) not yet read, so this is well under it: a stream never waits on an ack. */
const ACK_EVERY = 256 * 1024;

/** The socket shared by every channel, opened on first use and again after it closes. */
class Mux {
  private ws: WebSocket | null = null;
  private ready = false;
  private next = 1;
  private chans = new Map<number, ChannelEvents>();
  /** bytes read on each channel and not yet told to the server */
  private unacked = new Map<number, number>();
  /** opens waiting for the socket to connect */
  private queued: string[] = [];

  open(req: OpenRequest, ev: ChannelEvents): Channel {
    const ch = this.next++;
    const frame = JSON.stringify({ op: 'open', ch, method: req.method ?? 'GET', path: req.path, headers: req.headers ?? {}, body: req.body ?? null });
    // a UTF-16 unit is at most 3 bytes of UTF-8: only a frame near the limit is measured
    if (frame.length > MAX_OPEN / 3 && new TextEncoder().encode(frame).length > MAX_OPEN) {
      const mib = MAX_OPEN / 1024 / 1024;
      queueMicrotask(() => ev.fail(`the request is larger than ${mib} MB, more than Conduit's server accepts`, true));
      return { close: () => {}, read: () => {} };
    }
    this.chans.set(ch, ev);
    this.send(frame);
    return {
      close: () => {
        this.unacked.delete(ch);
        if (!this.chans.delete(ch)) return;
        this.send(JSON.stringify({ op: 'close', ch }));
      },
      read: (n) => {
        if (!this.chans.has(ch)) return;
        const total = (this.unacked.get(ch) ?? 0) + n;
        if (total < ACK_EVERY) {
          this.unacked.set(ch, total);
          return;
        }
        this.unacked.delete(ch);
        // a socket still connecting has sent no body yet; a closed one has nothing to grant
        if (this.ws && this.ready) this.ws.send(JSON.stringify({ op: 'more', ch, n: total }));
      },
    };
  }

  private send(frame: string) {
    if (this.ws && this.ready) {
      this.ws.send(frame);
      return;
    }
    this.queued.push(frame);
    if (!this.ws) this.connect();
  }

  /** The channel is over: forget it. */
  private done(ch: number) {
    this.chans.delete(ch);
    this.unacked.delete(ch);
  }

  private connect() {
    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    const ws = new WebSocket(`${proto}://${location.host}/api/streams`);
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    this.ready = false;
    let opened = false;
    ws.onopen = () => {
      if (this.ws !== ws) return;
      opened = true;
      this.ready = true;
      const q = this.queued;
      this.queued = [];
      // a channel closed while the socket was connecting is not opened at all
      for (const f of q) {
        const m = JSON.parse(f);
        if (m.op === 'open' && !this.chans.has(m.ch)) continue;
        if (m.op === 'close') continue;
        ws.send(f);
      }
    };
    ws.onmessage = (e) => {
      if (typeof e.data === 'string') {
        let m: any;
        try {
          m = JSON.parse(e.data);
        } catch {
          return;
        }
        const ev = this.chans.get(m.ch);
        if (!ev) return;
        if (m.t === 'head') ev.head(m.status, m.headers ?? {});
        else if (m.t === 'end') {
          this.done(m.ch);
          ev.end();
        } else if (m.t === 'fail') {
          this.done(m.ch);
          ev.fail(String(m.error ?? 'the stream broke off'), false);
        }
        return;
      }
      const buf = e.data as ArrayBuffer;
      if (buf.byteLength < 4) return;
      const ch = new DataView(buf).getUint32(0);
      this.chans.get(ch)?.data(new Uint8Array(buf, 4));
    };
    // onclose follows onerror, and comes alone when the server closes the socket
    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.ready = false;
      this.queued = [];
      const all = [...this.chans.values()];
      this.chans.clear();
      this.unacked.clear();
      const closed = "the connection to Conduit's server closed";
      if (opened) {
        for (const ev of all) ev.fail(closed, false);
        return;
      }
      // Closed before it opened: Conduit may have refused the upgrade (an expired session key,
      // another site), which a browser reports with no status at all. Asked over HTTP, the same
      // checks answer with theirs; a refusal is final, as it is for an EventSource.
      refusal().then((status) => {
        const why = status ? `Conduit refused the stream (${status}); reload the window` : closed;
        for (const ev of all) ev.fail(why, status != null);
      });
    };
  }
}

/** 401 or 403 when Conduit refuses the streams socket to this window; `null` for anything else
 *  (the server is down, restarting, or would have taken it). Without upgrade headers the request
 *  never becomes a socket: past the checks, it is answered 400. */
async function refusal(): Promise<number | null> {
  try {
    const r = await fetch('/api/streams', { credentials: 'same-origin', cache: 'no-store' });
    return r.status === 401 || r.status === 403 ? r.status : null;
  } catch {
    return null;
  }
}

let mux: Mux | null = null;
const shared = () => (mux ??= new Mux());

/** Replace the shared socket (tests). */
export function resetStreamsForTest() {
  mux = null;
}

/** One server-sent event, as `EventSource` dispatches it. */
export interface SseEvent {
  type: string;
  data: string;
  lastEventId: string;
}

/**
 * The text/event-stream format, fed piece by piece: complete events come out of `push`, the
 * reconnection time a `retry:` field set is kept in `retry`, and the last event id in `lastId`.
 * Follows the HTML standard's parsing rules (a BOM, CR/LF/CRLF line ends, comments, a field
 * without a colon, one leading space dropped, `data` lines joined with a newline, an event with no
 * data not dispatched).
 */
export class SseParser {
  lastId = '';
  retry: number | null = null;
  private buf = '';
  private started = false;
  private data: string[] = [];
  private type = '';
  private decoder = new TextDecoder();

  push(bytes: Uint8Array): SseEvent[] {
    return this.text(this.decoder.decode(bytes, { stream: true }));
  }

  text(s: string): SseEvent[] {
    let t = this.buf + s;
    if (!this.started && t.length) {
      this.started = true;
      if (t.charCodeAt(0) === 0xfeff) t = t.slice(1);
    }
    const out: SseEvent[] = [];
    let at = 0;
    for (;;) {
      const cr = t.indexOf('\r', at);
      const lf = t.indexOf('\n', at);
      if (cr < 0 && lf < 0) break;
      let end: number;
      let next: number;
      if (cr >= 0 && (lf < 0 || cr < lf)) {
        // a CR at the very end may be the first half of a CRLF still to come
        if (cr === t.length - 1) break;
        end = cr;
        next = t[cr + 1] === '\n' ? cr + 2 : cr + 1;
      } else {
        end = lf;
        next = lf + 1;
      }
      this.line(t.slice(at, end), out);
      at = next;
    }
    this.buf = t.slice(at);
    return out;
  }

  private line(l: string, out: SseEvent[]) {
    if (l === '') {
      if (this.data.length) out.push({ type: this.type || 'message', data: this.data.join('\n'), lastEventId: this.lastId });
      this.data = [];
      this.type = '';
      return;
    }
    if (l.startsWith(':')) return;
    const colon = l.indexOf(':');
    const field = colon < 0 ? l : l.slice(0, colon);
    let value = colon < 0 ? '' : l.slice(colon + 1);
    if (value.startsWith(' ')) value = value.slice(1);
    if (field === 'data') this.data.push(value);
    else if (field === 'event') this.type = value;
    else if (field === 'id') {
      if (!value.includes('\0')) this.lastId = value;
    } else if (field === 'retry' && /^\d+$/.test(value)) this.retry = Number(value);
  }
}

/** How long a dropped stream waits before it is opened again, unless the server said otherwise. */
const RECONNECT_MS = 3000;

/**
 * A drop-in for `EventSource` that rides the shared socket: the same events (`open`, `message`,
 * named events as `MessageEvent`s, `error` as a plain `Event`), `readyState`, `close()`, and the
 * same failure rules. A response that is not a 200 `text/event-stream` fails the source for good
 * (`CLOSED`), and so does Conduit refusing the socket itself (an expired session key); a stream
 * that ends or drops is opened again after the retry time, sending the last event id as
 * `Last-Event-ID`, unless `close()` is called from the `error` handler.
 */
export class StreamSource extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  readonly CONNECTING = 0;
  readonly OPEN = 1;
  readonly CLOSED = 2;
  readonly url: string;
  readonly withCredentials = false;
  readyState = 0;
  onopen: ((e: Event) => void) | null = null;
  onmessage: ((e: MessageEvent) => void) | null = null;
  onerror: ((e: Event) => void) | null = null;
  private chan: Channel | null = null;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private parser = new SseParser();
  private retryMs = RECONNECT_MS;

  constructor(url: string) {
    super();
    this.url = url;
    this.connect();
  }

  close() {
    this.readyState = StreamSource.CLOSED;
    clearTimeout(this.timer);
    this.chan?.close();
    this.chan = null;
  }

  /** Dispatch `e`, and call its `on…` handler as an event handler attribute is: for any event of
   *  that type, a server's own `error` event included. */
  private emit(e: Event) {
    this.dispatchEvent(e);
    if (e.type === 'open') this.onopen?.(e);
    else if (e.type === 'error') this.onerror?.(e);
    else if (e.type === 'message') this.onmessage?.(e as MessageEvent);
  }

  private connect() {
    const lastId = this.parser.lastId;
    this.parser = new SseParser();
    this.parser.lastId = lastId;
    const headers: Record<string, string> = { accept: 'text/event-stream' };
    if (lastId) headers['last-event-id'] = lastId;
    let streaming = false;
    const chan = shared().open(
      { path: this.url, headers },
      {
        head: (status, h) => {
          if (this.readyState === StreamSource.CLOSED) return;
          if (status !== 200 || !(h['content-type'] ?? '').toLowerCase().startsWith('text/event-stream')) {
            // as EventSource: a refusal is final
            this.close();
            this.emit(new Event('error'));
            return;
          }
          streaming = true;
          this.readyState = StreamSource.OPEN;
          this.emit(new Event('open'));
        },
        data: (bytes) => {
          // read at once: the server may send the next piece
          chan.read(bytes.byteLength);
          if (!streaming || this.readyState === StreamSource.CLOSED) return;
          for (const ev of this.parser.push(bytes)) {
            if (this.readyState === StreamSource.CLOSED) return;
            this.emit(new MessageEvent(ev.type, { data: ev.data, lastEventId: ev.lastEventId, origin: location.origin }));
          }
          if (this.parser.retry != null) this.retryMs = this.parser.retry;
        },
        end: () => this.dropped(),
        fail: (_why, final) => {
          if (!final) return this.dropped();
          // as EventSource on a refused connection: closed for good, one error
          if (this.readyState === StreamSource.CLOSED) return;
          this.close();
          this.emit(new Event('error'));
        },
      },
    );
    this.chan = chan;
  }

  /** The stream ended or broke off: say so, and open it again unless the handler closed it. */
  private dropped() {
    if (this.readyState === StreamSource.CLOSED) return;
    this.chan = null;
    this.readyState = StreamSource.CONNECTING;
    this.emit(new Event('error'));
    if (this.readyState !== StreamSource.CONNECTING) return;
    this.timer = setTimeout(() => {
      if (this.readyState === StreamSource.CONNECTING) this.connect();
    }, this.retryMs);
  }
}

/** Statuses whose response has no body (the `Response` constructor refuses one). */
const NULL_BODY = new Set([101, 103, 204, 205, 304]);

/**
 * A `fetch` to Conduit's own API whose body is read as it arrives, over the shared socket. Only
 * what the streaming callers use: method, headers, a string body and an abort signal. Resolves
 * with a real `Response` once the head arrives; rejects (a `TypeError`, as fetch) when the
 * connection fails first, the request is too large to send, or the head is one a `Response`
 * cannot hold, or with an `AbortError` when aborted. The body is read with backpressure, as an
 * HTTP body is: the server sends no further than its window ahead of what the reader took.
 */
export function streamFetch(path: string, init: { method?: string; headers?: Record<string, string>; body?: string; signal?: AbortSignal } = {}): Promise<Response> {
  return new Promise<Response>((resolve, reject) => {
    const aborted = () => new DOMException('The operation was aborted.', 'AbortError');
    if (init.signal?.aborted) return reject(aborted());
    let settled = false;
    // Pieces arrived and not yet taken by the reader. The server sends at most its window ahead
    // of what was read (see `Channel.read`), so this stays small however slow the reader is.
    const pending: Uint8Array[] = [];
    let ended = false;
    let failure: unknown = null;
    let wake: (() => void) | null = null;
    const poke = () => {
      wake?.();
      wake = null;
    };
    // pulled only when the reader asks (no high-water mark): a reader that stops stops the stream
    const body = new ReadableStream<Uint8Array>(
      {
        pull: async (c) => {
          while (!pending.length && !ended && failure == null) await new Promise<void>((r) => (wake = r));
          if (failure != null) return c.error(failure);
          const piece = pending.shift();
          if (piece) {
            c.enqueue(piece);
            chan.read(piece.byteLength);
          } else c.close();
        },
        cancel: () => {
          pending.length = 0;
          chan.close();
        },
      },
      { highWaterMark: 0 },
    );
    const fail = (e: unknown) => {
      pending.length = 0;
      failure = e;
      poke();
    };
    const chan = shared().open(
      { method: init.method ?? 'GET', path, headers: init.headers, body: init.body },
      {
        head: (status, headers) => {
          if (settled) return;
          settled = true;
          let r: Response;
          try {
            r = new Response(NULL_BODY.has(status) ? null : body, { status, headers });
          } catch (e) {
            // a status or header the Response constructor refuses: fail as fetch would
            chan.close();
            return reject(new TypeError(`Failed to fetch: ${e instanceof Error ? e.message : String(e)}`));
          }
          resolve(r);
        },
        data: (bytes) => {
          pending.push(bytes.slice());
          poke();
        },
        end: () => {
          ended = true;
          poke();
        },
        fail: (why) => {
          const e = new TypeError(`Failed to fetch: ${why}`);
          if (!settled) {
            settled = true;
            reject(e);
          } else fail(e);
        },
      },
    );
    init.signal?.addEventListener(
      'abort',
      () => {
        chan.close();
        if (!settled) {
          settled = true;
          reject(aborted());
        } else fail(aborted());
      },
      { once: true },
    );
  });
}
