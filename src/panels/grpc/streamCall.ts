import { streamFetch } from '../../lib/streams';

/** One server-stream message as it arrived: its number (from 1) and its decoded text. */
export interface LiveMessage {
  n: number;
  text: string;
}

/**
 * A call to `/api/grpc/call` or `/api/grpc/reflect/call` made with `stream: true`: the server
 * answers NDJSON, a `{"message": {n, text}}` line for each server-stream message as it arrives
 * and one `{"result": …}` line at the end, which is what the same call without `stream` returns.
 * `onMessage` gets each message then, so the panel shows it at once rather than all at the end.
 * Aborting `signal` drops the stream, and the server stops reading the call.
 *
 * This is the panel's one streamed fetch: every server-streaming call goes through it, over the
 * window's shared stream socket, so a long stream never takes one of the browser's few
 * connections to Conduit.
 */
export async function streamCall<R>(path: string, body: unknown, signal: AbortSignal, onMessage: (m: LiveMessage) => void): Promise<R> {
  const res = await streamFetch(path, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ ...(body as object), stream: true }),
    signal,
  });
  if (!res.ok || !res.body) {
    // a body left unread holds the server's channel open (it sends only as far as it is read)
    void res.body?.cancel().catch(() => undefined);
    throw new Error(`Conduit's server answered HTTP ${res.status}${res.statusText ? ` ${res.statusText}` : ''}`);
  }
  const reader = res.body.getReader();
  const utf8 = new TextDecoder();
  let pending = '';
  let result: R | undefined;
  let finished = false;
  const take = (line: string) => {
    if (!line.trim()) return;
    const v = JSON.parse(line);
    if (v.message) onMessage(v.message as LiveMessage);
    else if ('result' in v) result = v.result as R;
  };
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      pending += utf8.decode(value, { stream: true });
      let i;
      while ((i = pending.indexOf('\n')) >= 0) {
        take(pending.slice(0, i));
        pending = pending.slice(i + 1);
      }
    }
    finished = true;
  } finally {
    // stopped early (a line that is not JSON, a throwing onMessage): the stream is dropped, so
    // the server stops the call rather than wait for this reader
    if (!finished) void reader.cancel().catch(() => undefined);
  }
  take(pending + utf8.decode());
  if (result === undefined) throw new Error('the stream ended before the call finished');
  return result;
}
