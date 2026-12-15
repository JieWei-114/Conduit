import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { MAX_OPEN, resetStreamsForTest, SseParser, StreamSource, streamFetch } from './streams';

/** A stand-in for the browser's WebSocket: records what the page sends, lets a test answer. */
class FakeSocket {
  static all: FakeSocket[] = [];
  binaryType = '';
  sent: any[] = [];
  onopen: (() => void) | null = null;
  onmessage: ((e: { data: unknown }) => void) | null = null;
  onclose: (() => void) | null = null;
  constructor(public url: string) {
    FakeSocket.all.push(this);
  }
  send(f: string) {
    this.sent.push(JSON.parse(f));
  }
  open() {
    this.onopen?.();
  }
  text(m: object) {
    this.onmessage?.({ data: JSON.stringify(m) });
  }
  bytes(ch: number, s: string | Uint8Array) {
    const body = typeof s === 'string' ? new TextEncoder().encode(s) : s;
    const buf = new ArrayBuffer(4 + body.length);
    new DataView(buf).setUint32(0, ch);
    new Uint8Array(buf, 4).set(body);
    this.onmessage?.({ data: buf });
  }
  drop() {
    this.onclose?.();
  }
}

const sse = { 'content-type': 'text/event-stream' };

beforeEach(() => {
  FakeSocket.all = [];
  resetStreamsForTest();
  vi.stubGlobal('WebSocket', FakeSocket);
  vi.stubGlobal('location', { protocol: 'http:', host: 'localhost:7788', origin: 'http://localhost:7788' });
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('the server-sent event format', () => {
  it('reads events split anywhere, with every line ending, comments, ids and retry', () => {
    const p = new SseParser();
    const got = [
      ...p.text('﻿: hello\r\nevent: rec'),
      ...p.text('ord\r\ndata: a\r'),
      // the CR above was the first half of a CRLF
      ...p.text('\ndata:b\n\nid: 7\nretry: 1500\ndata\n\n'),
      ...p.text('event: empty\n\n'),
    ];
    expect(got).toEqual([
      { type: 'record', data: 'a\nb', lastEventId: '' },
      { type: 'message', data: '', lastEventId: '7' },
    ]);
    expect(p.retry).toBe(1500);
  });

  it('keeps a character split across two pieces whole', () => {
    const p = new SseParser();
    const bytes = new TextEncoder().encode('data: 你好\n\n');
    expect([...p.push(bytes.slice(0, 8)), ...p.push(bytes.slice(8))]).toEqual([{ type: 'message', data: '你好', lastEventId: '' }]);
  });
});

describe('a StreamSource', () => {
  it('opens a channel on one shared socket for every stream', () => {
    const a = new StreamSource('/api/webhook/stream');
    const b = new StreamSource('/api/ai/events');
    expect(FakeSocket.all.length).toBe(1);
    const ws = FakeSocket.all[0];
    expect(ws.url).toBe('ws://localhost:7788/api/streams');
    ws.open();
    expect(ws.sent.map((m) => [m.op, m.ch, m.path])).toEqual([
      ['open', 1, '/api/webhook/stream'],
      ['open', 2, '/api/ai/events'],
    ]);
    a.close();
    b.close();
    expect(ws.sent.slice(2)).toEqual([
      { op: 'close', ch: 1 },
      { op: 'close', ch: 2 },
    ]);
  });

  it('dispatches named events and the server’s own error event with its data', () => {
    const s = new StreamSource('/api/x');
    const ws = FakeSocket.all[0];
    ws.open();
    const seen: string[] = [];
    s.onopen = () => seen.push('open');
    s.addEventListener('ready', (e) => seen.push(`ready:${(e as MessageEvent).data}`));
    s.addEventListener('error', (e) => seen.push(`error:${(e as MessageEvent).data}`));
    ws.text({ ch: 1, t: 'head', status: 200, headers: sse });
    ws.bytes(1, 'event: ready\ndata: ok\n\nevent: error\ndata: {"error":"denied"}\n\n');
    expect(seen).toEqual(['open', 'ready:ok', 'error:{"error":"denied"}']);
    expect(s.readyState).toBe(StreamSource.OPEN);
  });

  it('fails for good on a response that is not an event stream, as EventSource does', () => {
    const s = new StreamSource('/api/x');
    const ws = FakeSocket.all[0];
    ws.open();
    const errors: unknown[] = [];
    s.onerror = (e) => errors.push((e as MessageEvent).data);
    ws.text({ ch: 1, t: 'head', status: 401, headers: { 'content-type': 'application/json' } });
    expect(s.readyState).toBe(StreamSource.CLOSED);
    expect(errors).toEqual([undefined]);
    vi.advanceTimersByTime(60_000);
    expect(ws.sent.filter((m) => m.op === 'open').length).toBe(1);
  });

  it('opens a dropped stream again after the retry time, with the last event id', () => {
    const s = new StreamSource('/api/x');
    let ws = FakeSocket.all[0];
    ws.open();
    ws.text({ ch: 1, t: 'head', status: 200, headers: sse });
    ws.bytes(1, 'id: 42\nretry: 500\ndata: a\n\n');
    let errors = 0;
    s.onerror = () => errors++;
    ws.drop();
    expect(errors).toBe(1);
    expect(s.readyState).toBe(StreamSource.CONNECTING);
    vi.advanceTimersByTime(500);
    expect(FakeSocket.all.length).toBe(2);
    ws = FakeSocket.all[1];
    ws.open();
    expect(ws.sent[0].headers['last-event-id']).toBe('42');
    s.close();
  });

  it('is not opened again when its error handler closes it', () => {
    const s = new StreamSource('/api/x');
    const ws = FakeSocket.all[0];
    ws.open();
    ws.text({ ch: 1, t: 'head', status: 200, headers: sse });
    s.addEventListener('error', () => s.close());
    ws.text({ ch: 1, t: 'end' });
    vi.advanceTimersByTime(60_000);
    expect(ws.sent.filter((m) => m.op === 'open').length).toBe(1);
    expect(s.readyState).toBe(StreamSource.CLOSED);
  });

  it('fails for good when Conduit refuses the socket itself, as EventSource does on a 401', async () => {
    const fetch = vi.fn(async () => ({ status: 401 }));
    vi.stubGlobal('fetch', fetch);
    const s = new StreamSource('/api/ai/events');
    let errors = 0;
    s.onerror = () => errors++;
    // a refused upgrade: the browser reports only a close, before any open
    FakeSocket.all[0].drop();
    await vi.advanceTimersByTimeAsync(0);
    expect(fetch).toHaveBeenCalledWith('/api/streams', expect.anything());
    expect(s.readyState).toBe(StreamSource.CLOSED);
    expect(errors).toBe(1);
    await vi.advanceTimersByTimeAsync(60_000);
    expect(FakeSocket.all.length).toBe(1);
  });

  it('opens again when the socket could not connect for another reason (the server restarting)', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch'); }));
    const s = new StreamSource('/api/ai/events');
    FakeSocket.all[0].drop();
    await vi.advanceTimersByTimeAsync(0);
    expect(s.readyState).toBe(StreamSource.CONNECTING);
    await vi.advanceTimersByTimeAsync(3000);
    expect(FakeSocket.all.length).toBe(2);
    s.close();
  });

  it('tells the server what it read, so the server sends more', () => {
    const s = new StreamSource('/api/x');
    const ws = FakeSocket.all[0];
    ws.open();
    ws.text({ ch: 1, t: 'head', status: 200, headers: sse });
    const piece = new TextEncoder().encode(`: ${'x'.repeat(100 * 1024)}\n`);
    ws.bytes(1, piece);
    ws.bytes(1, piece);
    expect(ws.sent.filter((m) => m.op === 'more')).toEqual([]);
    ws.bytes(1, piece);
    expect(ws.sent.filter((m) => m.op === 'more')).toEqual([{ op: 'more', ch: 1, n: 3 * piece.length }]);
    s.close();
  });

  it('closed before the socket connects, never opens its channel', () => {
    const s = new StreamSource('/api/x');
    s.close();
    const ws = FakeSocket.all[0];
    ws.open();
    expect(ws.sent).toEqual([]);
  });
});

describe('streamFetch', () => {
  it('resolves with a Response whose body arrives piece by piece', async () => {
    const p = streamFetch('/api/sse/proxy', { method: 'POST', headers: { 'content-type': 'application/json' }, body: '{"a":1}' });
    const ws = FakeSocket.all[0];
    ws.open();
    expect(ws.sent[0]).toMatchObject({ op: 'open', method: 'POST', path: '/api/sse/proxy', body: '{"a":1}' });
    ws.text({ ch: 1, t: 'head', status: 200, headers: { 'content-type': 'application/x-ndjson' } });
    const r = await p;
    expect(r.ok).toBe(true);
    expect(r.headers.get('content-type')).toBe('application/x-ndjson');
    ws.bytes(1, '{"kind":"open"}\n');
    ws.bytes(1, '{"kind":"close"}\n');
    ws.text({ ch: 1, t: 'end' });
    expect(await r.text()).toBe('{"kind":"open"}\n{"kind":"close"}\n');
  });

  it('rejects as fetch does when the connection fails before an answer, and closes on abort', async () => {
    const p = streamFetch('/api/x');
    FakeSocket.all[0].open();
    FakeSocket.all[0].drop();
    await expect(p).rejects.toBeInstanceOf(TypeError);

    const ac = new AbortController();
    const q = streamFetch('/api/y', { signal: ac.signal });
    const ws = FakeSocket.all[1];
    ws.open();
    ac.abort();
    await expect(q).rejects.toMatchObject({ name: 'AbortError' });
    expect(ws.sent.at(-1)).toEqual({ op: 'close', ch: 2 });
  });

  it('grants the server more only as the reader takes the body', async () => {
    const p = streamFetch('/api/grpc/stream');
    const ws = FakeSocket.all[0];
    ws.open();
    ws.text({ ch: 1, t: 'head', status: 200, headers: {} });
    const r = await p;
    const piece = new Uint8Array(200 * 1024);
    ws.bytes(1, piece);
    ws.bytes(1, piece);
    await vi.advanceTimersByTimeAsync(0);
    // nobody read yet: the server is told nothing, and stops at its window
    expect(ws.sent.filter((m) => m.op === 'more')).toEqual([]);
    const reader = r.body!.getReader();
    expect((await reader.read()).value?.length).toBe(piece.length);
    expect(ws.sent.filter((m) => m.op === 'more')).toEqual([]);
    expect((await reader.read()).value?.length).toBe(piece.length);
    expect(ws.sent.filter((m) => m.op === 'more')).toEqual([{ op: 'more', ch: 1, n: 2 * piece.length }]);
    ws.text({ ch: 1, t: 'end' });
    expect((await reader.read()).done).toBe(true);
  });

  it('refuses a request larger than the socket takes on its own, never sending it', async () => {
    const p = streamFetch('/api/grpc/stream', { method: 'POST', body: 'x'.repeat(MAX_OPEN + 1) });
    await expect(p).rejects.toThrow(/larger than 48 MB/);
    // nothing was sent: not even a socket opened for it
    expect(FakeSocket.all).toEqual([]);
  });

  it('rejects, never hangs, on a head the Response constructor refuses', async () => {
    const p = streamFetch('/api/x');
    const ws = FakeSocket.all[0];
    ws.open();
    ws.text({ ch: 1, t: 'head', status: 99, headers: {} });
    await expect(p).rejects.toBeInstanceOf(TypeError);
    expect(ws.sent.at(-1)).toEqual({ op: 'close', ch: 1 });
  });
});
