/** A gRPC call as the panel's form holds it, and what is sent for it: used by Send, by Send many and
 *  by a flow's step, so all three send the same thing. */
import { AUTH_DEFAULTS, type AuthState } from '../../components/AuthBox';
import type { Answer, Check } from '../../lib/checks';
import type { CallRequest, CallResult, ProtoInfo } from '../../lib/types';
import { joinUrl } from '../../lib/url';
import { NO_REQUEST_VARS, resolve, usesVars, type Env, type RequestVars } from '../../lib/vars';
import { connectAnswer, connectRequest } from './connectCall';
import { headersOf } from './grpcForm';

export const LS_SAVED = 'conduit.grpc.saved.v1';

export interface GrpcForm {
  root: string;
  proto: string;
  rpc: string;
  base: string;
  prefix: string;
  urlOverride: string;
  auth: AuthState;
  extraHeaders: string;
  body: string;
  /** gateway = gRPC-Web through the gateway; direct = native gRPC to host:port */
  transport: 'gateway' | 'direct';
  methodSource: 'proto' | 'reflection';
  targetHost: string;
  targetPort: string;
  plaintext: boolean;
  /** Direct + reflection: send as native gRPC, or as Connect (JSON over HTTP). */
  rpcProtocol: 'grpc' | 'connect';
  /** Gateway: each gRPC-Web message as binary proto, or as proto3 JSON. */
  webEncoding: 'proto' | 'json';
  /** `{{name}}` variables, computed values and response extraction for this request. */
  vars: RequestVars;
  /** What the answer is to be: ticked or crossed after each call. */
  checks: Check[];
  /** How long to wait for the answer, in milliseconds, as typed. */
  timeoutMs: string;
  /** Direct over TLS: accept any certificate (a self-signed dev server). */
  skipVerify: boolean;
  /** Direct: the host name to ask the server for, when it is not the one dialled. */
  authority: string;
}

export const DEFAULTS: GrpcForm = {
  root: '',
  proto: '',
  rpc: '',
  base: '',
  prefix: '',
  urlOverride: '',
  auth: AUTH_DEFAULTS,
  extraHeaders: '',
  body: '',
  transport: 'gateway',
  // where a direct call's methods come from; a gateway always uses .proto files
  methodSource: 'reflection',
  targetHost: 'localhost',
  targetPort: '50051',
  plaintext: true,
  rpcProtocol: 'grpc',
  webEncoding: 'proto',
  vars: NO_REQUEST_VARS,
  checks: [],
  timeoutMs: '15000',
  skipVerify: false,
  authority: '',
};

/** A kept form (a tab, a saved request, a history entry) merged into DEFAULTS, nested parts whole. */
export function hydrate(saved: Partial<GrpcForm>): GrpcForm {
  return {
    ...DEFAULTS,
    ...saved,
    auth: { ...AUTH_DEFAULTS, ...(saved.auth ?? {}) },
    vars: { ...NO_REQUEST_VARS, ...(saved.vars ?? {}) },
    checks: saved.checks ?? [],
    timeoutMs: saved.timeoutMs ?? DEFAULTS.timeoutMs,
  };
}


/**
 * The text fields a call will actually use that may hold `{{name}}` references, keyed by how
 * an error should name them: the gateway URL or the direct host and port, whichever the
 * transport uses, and only the active auth type's fields.
 */
export function templatesOf(f: GrpcForm, url: string): Record<string, string> {
  const t: Record<string, string> = { body: f.body, 'extra headers': f.extraHeaders };
  if (f.transport === 'gateway') t.URL = url;
  else {
    t.host = f.targetHost;
    t.port = f.targetPort;
  }
  if (f.auth.type === 'bearer' || f.auth.type === 'oauth2') t['auth token'] = f.auth.bearer;
  if (f.auth.type === 'basic') {
    t['auth user'] = f.auth.basicUser;
    t['auth password'] = f.auth.basicPass;
  }
  if (f.auth.type === 'raw') t['auth value'] = f.auth.raw;
  return t;
}

/**
 * The JSON Conduit's own server answered. Anything else (a crash page, a proxy) is named as an
 * error instead of failing to parse.
 */
export async function readJson(r: Response): Promise<any> {
  const raw = await r.text();
  try {
    return JSON.parse(raw);
  } catch {
    const head = raw.trim().slice(0, 300);
    return {
      ok: false,
      error: `Conduit's server answered HTTP ${r.status}${r.statusText ? ` ${r.statusText}` : ''} with a body that is not JSON${head ? `:\n${head}` : ' (empty)'}`,
    };
  }
}

/** "package.Service/Method" as its service and method (the last `/` divides them). */
export function splitRpc(rpc: string): [string, string] {
  const r = rpc.replace(/^\//, '');
  const i = r.lastIndexOf('/');
  return i < 0 ? [r, ''] : [r.slice(0, i), r.slice(i + 1)];
}

/** direct target as host:port — tolerates a pasted host:port in the Host field */
export function buildTarget(host: string, port: string): string {
  let h = host.trim();
  let p = (port || '50051').trim();
  const m = h.match(/^(.+):(\d+)$/);
  if (m) {
    h = m[1];
    p = m[2];
  }
  return `${h}:${p}`;
}


/** `f` and its gateway URL with their `{{variables}}` filled in, and the secret values used. Throws
 *  naming what could not be filled; nothing is to be sent then. */
export async function fillGrpc(f: GrpcForm, fullUrl: string, env: Env | undefined, signal?: AbortSignal) {
  const templates = templatesOf(f, fullUrl);
  if (!usesVars(Object.values(templates), f.vars)) return { form: f, url: fullUrl, secrets: [] as string[] };
  const { rendered: r, secrets } = await resolve(templates, f.vars, env, signal);
  const v = (key: string, fallback: string) => r[key] ?? fallback;
  const form: GrpcForm = {
    ...f,
    targetHost: v('host', f.targetHost),
    targetPort: v('port', f.targetPort),
    body: v('body', f.body),
    extraHeaders: v('extra headers', f.extraHeaders),
    auth: {
      ...f.auth,
      bearer: v('auth token', f.auth.bearer),
      basicUser: v('auth user', f.auth.basicUser),
      basicPass: v('auth password', f.auth.basicPass),
      raw: v('auth value', f.auth.raw),
    },
  };
  return { form, url: v('URL', fullUrl), secrets };
}

/** What a call goes out with besides its method: TLS choices for a direct call. */
export const tlsOf = (f: GrpcForm) => (f.transport === 'direct' && !f.plaintext ? { skipVerify: f.skipVerify, authority: f.authority.trim() || undefined } : { authority: f.transport === 'direct' ? f.authority.trim() || undefined : undefined });

/** The method called: its service in full (`package.Service`), and its message types when they
 *  come from a .proto file (none: the server's own list, by reflection). */
export interface GrpcMethod {
  service: string;
  method: string;
  types?: { req: string; res: string };
  stream?: boolean;
}

/** Where a call is posted on Conduit's server, what is posted, and how its answer is read. `kind`
 *  names the same route for a burst. */
export interface GrpcCall {
  kind: 'grpc' | 'reflect' | 'http';
  path: string;
  request: object;
  read: (raw: unknown) => CallResult;
}

/** The call for a form whose variables are filled in. Throws when its body cannot be turned into
 *  what the protocol sends. */
export async function grpcCall(f: GrpcForm, url: string, m: GrpcMethod, signal?: AbortSignal): Promise<GrpcCall> {
  const direct = f.transport === 'direct';
  const target = buildTarget(f.targetHost, f.targetPort);
  const timeoutMs = Number(f.timeoutMs) || 15000;
  const asIs = (raw: unknown) => raw as CallResult;
  if (direct && f.rpcProtocol === 'connect') {
    // Connect is a JSON POST to /<service>/<method>: a protobuf-text body is turned into JSON first
    let body = f.body;
    if (m.types && body.trim() && !body.trim().startsWith('{')) {
      const j = await fetch('/api/grpc/json', {
        method: 'POST',
        signal,
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ root: f.root, proto: f.proto, type: m.types.req, body }),
      }).then(readJson);
      if (!j.ok) throw new Error(j.error ?? 'the body could not be turned into JSON');
      body = j.json;
    }
    const request = connectRequest({ base: `${f.plaintext ? 'http' : 'https'}://${target}`, service: m.service, method: m.method, body, headers: headersOf(f), timeoutMs, insecure: !f.plaintext && f.skipVerify });
    return { kind: 'http', path: '/api/http/send', request, read: (raw) => connectAnswer(raw, request.headers) };
  }
  if (!m.types)
    return {
      kind: 'reflect',
      path: '/api/grpc/reflect/call',
      request: { target, plaintext: f.plaintext, service: m.service, method: m.method, requestJson: f.body, headers: headersOf(f), timeoutMs, ...tlsOf(f) },
      read: asIs,
    };
  const request: CallRequest = {
    url,
    root: f.root,
    proto: f.proto,
    reqType: m.types.req,
    resType: m.types.res,
    textBody: f.body,
    headers: headersOf(f),
    timeoutMs,
    transport: f.transport,
    target,
    plaintext: f.plaintext,
    grpcPath: `/${m.service}/${m.method}`,
    encoding: direct ? undefined : f.webEncoding,
    serverStream: direct && !!m.stream,
    ...tlsOf(f),
  };
  return { kind: 'grpc', path: '/api/grpc/call', request, read: asIs };
}

/** Whether a call's answer comes back as JSON: protobuf text otherwise. */
export const answersJson = (f: GrpcForm) => (f.transport === 'direct' ? f.methodSource === 'reflection' || f.rpcProtocol === 'connect' : f.webEncoding === 'json');

/** The method and gateway URL a saved call names, read from its .proto file when it uses one. */
export async function methodOf(f: GrpcForm, signal?: AbortSignal): Promise<{ method: GrpcMethod; url: string }> {
  const [service, method] = splitRpc(f.rpc);
  if (!service || !method) throw new Error('this saved call has no method picked');
  if (f.transport === 'direct' && f.methodSource === 'reflection') return { method: { service, method }, url: '' };
  const info: ProtoInfo & { error?: string } = await fetch(`/api/grpc/inspect?root=${encodeURIComponent(f.root)}&proto=${encodeURIComponent(f.proto)}`, { signal }).then(readJson);
  if (info.error) throw new Error(info.error);
  const short = info.pkg && service.startsWith(`${info.pkg}.`) ? service.slice(info.pkg.length + 1) : service;
  const rpc = info.services.find((s) => s.service === short)?.rpcs.find((r) => r.method === method);
  if (!rpc) throw new Error(`${f.rpc} is not in ${f.proto}`);
  const full = `${info.pkg}.${short}`;
  const fq = (t: string) => (t.includes('.') ? t : `${info.pkg}.${t}`);
  return { method: { service: full, method, types: { req: fq(rpc.req), res: fq(rpc.res) }, stream: rpc.serverStream }, url: f.urlOverride || joinUrl(f.base, f.prefix, full, method) };
}

/** The answer to a call as checks read it. */
export function grpcAnswer(r: CallResult & { ms?: number; truncated?: boolean }, label: (code: string) => string = (c) => c): Answer {
  return {
    ok: r.ok,
    good: r.ok && r.grpcStatus === '0',
    code: r.ok ? r.grpcStatus : '',
    label: r.ok ? `${label(r.grpcStatus)}${r.grpcMessage ? `: ${r.grpcMessage}` : ''}` : r.error,
    headers: { ...(r.ok ? r.headers : {}), ...(r.ok ? r.trailers : {}) },
    body: r.ok ? r.decoded : '',
    cut: !!r.truncated,
    // cancelled, deadline exceeded, unavailable
    lost: r.ok && ['1', '4', '14'].includes(r.grpcStatus),
    ms: r.ms ?? r.durationMs ?? 0,
  };
}
