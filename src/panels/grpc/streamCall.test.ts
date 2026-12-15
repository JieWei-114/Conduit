import { afterEach, describe, expect, it, vi } from 'vitest';

const streamFetch = vi.hoisted(() => vi.fn());
vi.mock('../../lib/streams', () => ({ streamFetch }));

import { streamCall, type LiveMessage } from './streamCall';

/** The shared stream socket answering `chunks` as a streamed body, one chunk at a time. */
function serve(chunks: string[]) {
  const utf8 = new TextEncoder();
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      for (const ch of chunks) c.enqueue(utf8.encode(ch));
      c.close();
    },
  });
  streamFetch.mockImplementation(async () => new Response(body, { status: 200, headers: { 'content-type': 'application/x-ndjson' } }));
  return streamFetch;
}

afterEach(() => streamFetch.mockReset());

describe('streamCall', () => {
  it('hands on each message as its line completes, even split across chunks, then returns the result', async () => {
    const f = serve(['{"message":{"n":1,"text":"a"}}\n{"mess', 'age":{"n":2,"text":"é"}}\n', '{"result":{"ok":true,"frames":2}}\n']);
    const seen: LiveMessage[] = [];
    const r = await streamCall<{ ok: boolean; frames: number }>('/api/grpc/call', { url: 'x' }, new AbortController().signal, (m) => seen.push(m));
    expect(seen).toEqual([
      { n: 1, text: 'a' },
      { n: 2, text: 'é' },
    ]);
    expect(r).toEqual({ ok: true, frames: 2 });
    // the server is asked to stream, over the shared socket
    expect(JSON.parse((f.mock.calls[0] as unknown as [string, { body: string }])[1].body)).toEqual({ url: 'x', stream: true });
  });

  it('drops the stream when it stops reading early, so the server stops the call', async () => {
    // a body that never ends unless cancelled, after a line that is not JSON
    let cancelled = false;
    const open = (first: string) =>
      new ReadableStream<Uint8Array>({
        start(c) {
          c.enqueue(new TextEncoder().encode(first));
        },
        cancel() {
          cancelled = true;
        },
      });
    streamFetch.mockImplementation(async () => new Response(open('not json\n'), { status: 200 }));
    await expect(streamCall('/api/grpc/call', {}, new AbortController().signal, () => {})).rejects.toThrow();
    expect(cancelled).toBe(true);
    // a refused call's body is dropped too
    cancelled = false;
    streamFetch.mockImplementation(async () => new Response(open('{"error":"no"}'), { status: 500 }));
    await expect(streamCall('/api/grpc/call', {}, new AbortController().signal, () => {})).rejects.toThrow('HTTP 500');
    expect(cancelled).toBe(true);
  });

  it('says so when the stream ends without a result', async () => {
    serve(['{"message":{"n":1,"text":"a"}}\n']);
    await expect(streamCall('/api/grpc/call', {}, new AbortController().signal, () => {})).rejects.toThrow('before the call finished');
  });
});
