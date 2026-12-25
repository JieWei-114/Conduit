/**
 * The WS/SSE panel's form, and what is kept of it: kept apart from the panel so the rules on
 * credentials can be tested without a window.
 */
import { AUTH_DEFAULTS, authHeader, type AuthState } from '../../components/AuthBox';
import { isSensitiveHeader } from '../../lib/share';
import { NO_REQUEST_VARS, type RequestVars } from '../../lib/vars';
import { withoutSecretValues } from '../../components/VarList';
import { parseJson, stringifyJson } from '../../lib/json';

/**
 * Socket.IO rides on a WebSocket, so it lives here as a third mode rather than
 * in a panel of its own: same proxy, same saved connections, same tabs, same
 * message feed. Only the framing differs, and only the `sio*` fields below.
 *
 * Wire format (one text frame each):
 *   engine.io  0{...}=open  1=close  2=ping  3=pong  4<sio>=message
 *   socket.io  0=CONNECT 1=DISCONNECT 2=EVENT 3=ACK 4=CONNECT_ERROR 5=BINARY_EVENT 6=BINARY_ACK
 *   connect    40[/ns,][authJSON]        event  42[/ns,][ackId]["name",arg]
 * Engine.IO v4 (Socket.IO 3+): the server pings, we pong. Engine.IO v3 (Socket.IO 2): we ping
 * every pingInterval, and the default namespace is joined without a CONNECT from us.
 */
export interface WsForm {
  mode: 'ws' | 'sio' | 'sse';
  url: string;
  headers: string; // k: v per line
  protocols: string; // comma-separated subprotocols
  sioPath: string; // socket.io mount path
  sioNamespace: string; // socket.io namespace
  sioQuery: string; // extra handshake query string
  sioAuth: string; // JSON carried in the CONNECT packet
  sioEvent: string; // event name to emit
  sioPayload: string; // JSON argument to emit with it
  /** Engine.IO protocol: 4 for Socket.IO 3 and later, 3 for Socket.IO 2 */
  sioVersion: '4' | '3';
  /** an emitted event asks the server for an acknowledgement */
  sioAck: boolean;
  /** how a WebSocket message is sent: as text, or as binary written in base64 or hex */
  msgEncoding: 'text' | 'base64' | 'hex';
  /** SSE: the method the stream is opened with, and its body (not with GET) */
  sseMethod: string;
  sseBody: string;
  /** SSE: open the stream again after it ends, sending Last-Event-ID */
  sseReconnect: boolean;
  /** accept any certificate (self-signed dev servers) */
  insecure: boolean;
  /** WebSocket / Socket.IO: seconds between keepalive pings to the server, blank for none */
  pingSec: string;
  /** how long the handshake (WS) or the first answer (SSE) may take, in ms */
  timeoutMs: string;
  auth: AuthState;
  /** `{{name}}` variables and computed values for this connection */
  vars: RequestVars;
}
export const DEFAULTS: WsForm = {
  mode: 'ws',
  url: 'wss://',
  headers: '',
  protocols: '',
  sioPath: '/socket.io',
  sioNamespace: '/',
  sioQuery: '',
  sioAuth: '',
  sioEvent: '',
  sioPayload: '{}',
  sioVersion: '4',
  sioAck: false,
  msgEncoding: 'text',
  sseMethod: 'GET',
  sseBody: '',
  sseReconnect: false,
  insecure: false,
  pingSec: '',
  timeoutMs: '20000',
  auth: AUTH_DEFAULTS,
  vars: NO_REQUEST_VARS,
};
/** The bytes a message written in base64 or hex stands for, or why it cannot be read. */
export function messageBytes(text: string, encoding: 'base64' | 'hex'): Uint8Array | string {
  const t = text.replace(/\s+/g, '');
  if (encoding === 'hex') {
    const hex = t.replace(/^0x/i, '');
    if (!/^[0-9a-f]*$/i.test(hex)) return 'The message is not hex: use 0-9 and a-f only.';
    if (hex.length % 2) return 'The hex has an odd number of digits: two digits make a byte.';
    return Uint8Array.from(hex.match(/../g) ?? [], (h) => parseInt(h, 16));
  }
  try {
    const bin = atob(t.replace(/-/g, '+').replace(/_/g, '/'));
    return Uint8Array.from(bin, (c) => c.charCodeAt(0));
  } catch {
    return 'The message is not base64.';
  }
}

/** Whether a value holds nothing secret of its own: only `{{name}}` references, maybe after an
 *  auth scheme word (`Bearer {{token}}`). Those are kept in a draft; a literal token is not. */
function onlyRefs(v: string): boolean {
  return !v.replace(/\{\{[^{}]*\}\}/g, '').replace(/^\s*(bearer|basic|token)\b/i, '').trim();
}
/** A handshake query with the values of credential-named keys taken out (references kept). */
function queryWithout(q: string, keep: (key: string, value: string) => string): string {
  return q
    .split('&')
    .map((pair) => {
      const i = pair.indexOf('=');
      if (i < 0) return pair;
      let key = pair.slice(0, i);
      let value = pair.slice(i + 1);
      try {
        key = decodeURIComponent(key.replace(/\+/g, ' '));
        value = decodeURIComponent(value.replace(/\+/g, ' '));
      } catch {
        /* judged as written */
      }
      return `${pair.slice(0, i)}=${keep(key, value) === value ? pair.slice(i + 1) : ''}`;
    })
    .join('&');
}
/** The string values of credential-named fields anywhere in `v`. */
function credentialFields(v: unknown, out: string[] = []): string[] {
  if (Array.isArray(v)) v.forEach((x) => credentialFields(x, out));
  else if (v && typeof v === 'object')
    for (const [k, x] of Object.entries(v as Record<string, unknown>)) {
      if (typeof x === 'string' && isSensitiveHeader(k)) out.push(x);
      else credentialFields(x, out);
    }
  return out;
}
/** `v` with the string values of credential-named fields blanked, unless they are only references. */
function blankCredentialFields(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(blankCredentialFields);
  if (v && typeof v === 'object')
    return Object.fromEntries(
      Object.entries(v as Record<string, unknown>).map(([k, x]) => [k, typeof x === 'string' && isSensitiveHeader(k) && !onlyRefs(x) ? '' : blankCredentialFields(x)]),
    );
  return v;
}

/**
 * `f` as kept without the user saving it: no Auth box, no secret variable values, and no
 * literal credential in a header, the handshake query or the Socket.IO auth JSON (a `{{name}}`
 * reference stays). Saved connections keep all of it, opt-in.
 */
export function unsaved(f: WsForm): WsForm {
  const headers = f.headers
    .split('\n')
    .map((line) => {
      const i = line.indexOf(':');
      return i > 0 && isSensitiveHeader(line.slice(0, i).trim()) && !onlyRefs(line.slice(i + 1)) ? `${line.slice(0, i)}: ` : line;
    })
    .join('\n');
  const sioQuery = queryWithout(f.sioQuery, (k, v) => (isSensitiveHeader(k) && !onlyRefs(v) ? '' : v));
  let sioAuth = f.sioAuth;
  if (f.sioAuth.trim()) {
    try {
      const parsed = parseJson(f.sioAuth);
      const blanked = blankCredentialFields(parsed);
      if (stringifyJson(blanked) !== stringifyJson(parsed)) sioAuth = stringifyJson(blanked);
    } catch {
      // not JSON: it cannot be told apart from a token, so it is not kept
      if (!onlyRefs(f.sioAuth)) sioAuth = '';
    }
  }
  return { ...f, auth: AUTH_DEFAULTS, vars: { ...f.vars, vars: withoutSecretValues(f.vars.vars) }, headers, sioQuery, sioAuth };
}

/** The credentials written into `f`: the Auth box's, and the values of credential-named
 *  headers, handshake query keys and Socket.IO auth fields. Masked wherever the feed, a log or
 *  a copy leaves the app, and in what the assistant reads. */
export function credentialValues(f: WsForm): string[] {
  const header = authHeader(f.auth);
  const a = f.auth;
  const out = [header, header.replace(/^\S+\s+/, ''), a.bearer, a.basicPass, a.raw, a.oauthClientSecret];
  for (const line of f.headers.split('\n')) {
    const i = line.indexOf(':');
    if (i > 0 && isSensitiveHeader(line.slice(0, i).trim())) {
      const v = line.slice(i + 1).trim();
      out.push(v, v.replace(/^\S+\s+/, ''));
    }
  }
  queryWithout(f.sioQuery, (k, v) => {
    if (isSensitiveHeader(k)) out.push(v);
    return v;
  });
  try {
    if (f.sioAuth.trim()) out.push(...credentialFields(parseJson(f.sioAuth)));
  } catch {
    out.push(f.sioAuth.trim());
  }
  return [...new Set(out.map((v) => v.trim()).filter((v) => v.length >= 4 && !onlyRefs(v)))];
}

/** A Socket.IO event packet's body, `["event",payload]`; no payload sends `{}`. The payload goes in
 *  as it was written, only checked: read into numbers and written again, a 64-bit id would be
 *  rounded. Null when it is not JSON. */
export function emitBody(event: string, payload: string): string | null {
  const raw = payload.trim() || '{}';
  try {
    JSON.parse(raw);
  } catch {
    return null;
  }
  return `[${JSON.stringify(event)},${raw}]`;
}
