export interface RpcDef {
  method: string;
  /** the request message's full name (or its short name, when the file did not compile) */
  req: string;
  res: string;
  /** `rpc X(stream Req)`: client or bidirectional streaming, which Conduit cannot send */
  clientStream?: boolean;
  /** `returns (stream Res)`: every message is read until the stream ends */
  serverStream?: boolean;
}

export interface ServiceDef {
  service: string;
  rpcs: RpcDef[];
}

export interface FieldDef {
  name: string;
  type: string;
  repeated: boolean;
  comment: string;
  /** the oneof it belongs to: only one field of a oneof may be set */
  oneof?: string;
}

export interface MessageDef {
  name: string;
  fields: FieldDef[];
}

export interface EnumDef {
  name: string;
  values: string[];
}

export interface ProtoInfo {
  pkg: string;
  services: ServiceDef[];
  messages: MessageDef[];
  enums: EnumDef[];
  /** why the hints may be partial (the file did not compile, imports left out) */
  warning?: string;
}

export interface CallRequest {
  url: string;
  /** proto repo root directory (absolute path, protoc -I root) */
  root: string;
  /** proto file path relative to root */
  proto: string;
  /** fully-qualified request message type, e.g. mypackage.v1.XxxReq */
  reqType: string;
  resType: string;
  /** proto text-format body */
  textBody: string;
  headers: Record<string, string>;
  /** abort the call after this many ms (default 15000) */
  timeoutMs?: number;
  /** gateway = gRPC-Web POST to `url`; direct = native gRPC to `target` */
  transport?: 'gateway' | 'direct';
  /** direct mode: host:port of the gRPC server */
  target?: string;
  /** direct mode: no TLS (typical for internal ports) */
  plaintext?: boolean;
  /** direct mode: "/pkg.Service/Method" call path */
  grpcPath?: string;
  /** gateway mode: messages as binary proto (default) or proto3 JSON (application/grpc-web+json) */
  encoding?: 'proto' | 'json';
  /** direct mode: the method streams its answer, read to the end */
  serverStream?: boolean;
  /** direct mode over TLS: accept any certificate */
  skipVerify?: boolean;
  /** direct mode: the `:authority` (and TLS name) to ask for, when not the host dialled */
  authority?: string;
}

export interface StatusDetails {
  code: number;
  message: string;
  details: { type: string; value: unknown }[];
}

/** What the failure probe found about the URL's host and port. */
export interface AttemptProbe {
  scheme?: string;
  host?: string;
  port?: number;
  error?: string;
  dns?: { ok: boolean; ms: number; addresses?: string[]; error?: string };
  tcp?: { ok: boolean; ms: number; address: string; error?: string } | null;
}

/** Why a request failed, from the server's attempt record. */
export interface AttemptError {
  stage: string;
  kind: string;
  message: string;
  /** every cause, outermost first */
  chain: string[];
  hints: string[];
  probe?: AttemptProbe | null;
}

/** One request, success or failure, as the server recorded it. */
export interface AttemptLog {
  method: string;
  url: string;
  requestTime: string;
  respondTime: string;
  durationMs: number;
  request: { headers: Record<string, string>; body: unknown; bytes: number };
  response: {
    status: number;
    headers: Record<string, string>;
    trailers?: Record<string, string> | null;
    body: unknown;
    bytes: number;
  } | null;
  error: AttemptError | null;
  networkStats: {
    sentBytes: number;
    receivedBytes: number;
    sentKBps: number;
    receivedKBps: number;
    elapsedSec: number;
    source: string;
  };
}

export type CallResult =
  | {
      ok: true;
      httpStatus: number;
      grpcStatus: string;
      grpcMessage: string;
      decoded: string;
      /** number of data frames (streaming responses return > 1) */
      frames: number;
      rawBytes: number;
      durationMs: number;
      /** request headers conduit actually sent (before gateway/CDN injection) */
      reqHeaders?: Record<string, string>;
      /** all response headers */
      headers?: Record<string, string>;
      /** parsed gRPC trailers (grpc-status/message + custom) */
      trailers?: Record<string, string>;
      statusDetails?: StatusDetails | null;
      log?: AttemptLog;
    }
  | {
      ok: false;
      /** where it stopped: before sending (`encode`, `request`), on the way (`network`, `timeout`, `body`, `call`), or at a gateway that did not answer gRPC */
      stage: 'encode' | 'request' | 'network' | 'timeout' | 'body' | 'call' | 'gateway';
      httpStatus?: number;
      error: string;
      durationMs?: number;
      /** why, when the request was sent and failed on the way */
      detail?: AttemptError;
      log?: AttemptLog;
    };

export interface HistoryEntry {
  at: string; // ISO time
  /** the whole form as sent, credentials and secret values left out; older entries lack it */
  form?: Record<string, unknown>;
  rpc: string;
  url: string;
  body: string;
  proto: string;
  root: string;
  grpcStatus: string;
  httpStatus?: number;
  ok: boolean;
  durationMs?: number;
  /** snapshot of what came back, so history can be reviewed without re-sending.
   *  `text` is the decoded response (or the error text) truncated to ~20 KB. */
  response?: {
    ok: boolean;
    text: string;
    truncated: boolean;
    grpcStatus: string;
    grpcMessage?: string;
    httpStatus?: number;
    durationMs?: number;
    frames?: number;
    /** why it failed and its record, masked, so a restored failure reads as it did */
    detail?: AttemptError | null;
    log?: AttemptLog | null;
  };
}

// ─────────────────────────────── Redis ──────────────────────────────────────

export type RedisType =
  | 'string'
  | 'hash'
  | 'zset'
  | 'list'
  | 'set'
  | 'stream'
  | 'none';

export interface RedisKeyView {
  key: string;
  /** a module's type (ReJSON-RL, TSDB-TYPE, vectorset…) comes through as the server names it,
   *  with no value read */
  type: RedisType | (string & {});
  ttl: number; // seconds, -1 = no expiry, -2 = missing
  /** shape depends on type: string→string, hash→[field,val][], zset→[member,score][], list/set→string[], stream→{ id, fields: [field, value][] }[] */
  value: unknown;
  /** true member count — `value` holds ~500 elements per page */
  total?: number;
  /** pass back to /get to fetch the next page; null/absent = no more */
  nextCursor?: string | null;
  /** some of `value` is not text and is shown escaped, as redis-cli writes it (`\xNN`) */
  binary?: boolean;
  /** the key's exact bytes when its name is not text (`key` is then its escaped form); sent
   *  back with every request about this key */
  keyHex?: string | null;
}

export interface RedisScanResult {
  cursor: string;
  keys: { key: string; type: RedisType }[];
}

export interface RedisConnConfig {
  name: string;
  /** full connection string (redis://[:pass@]host:port[/db]) OR host */
  url: string;
}

// ─────────────────────────────── Pulsar ─────────────────────────────────────

export interface PulsarConnConfig {
  name: string;
  serviceUrl: string; // pulsar:// or pulsar+ssl://
  authType: 'none' | 'token' | 'oauth2';
  token?: string;
  oauth?: {
    issuerUrl: string;
    clientId: string;
    clientSecret: string;
    audience: string;
  };
  /** the admin API of this cluster (topics, subscriptions, stats), saved with the connection */
  adminUrl?: string;
  /** TLS (pulsar+ssl://, an https Admin URL): a CA file to trust, and whether any certificate is
   *  accepted (a test cluster only) */
  tlsCaPath?: string;
  tlsAllowInsecure?: boolean;
  /** the AI assistant may wait for messages through it */
  aiRead?: boolean;
}

export interface PulsarMessageOut {
  topic: string;
  payload: string; // JSON or plain text
  properties?: Record<string, string>;
}

export interface PulsarMessageIn {
  at: string;
  messageId: string;
  publishTime: number;
  properties: Record<string, string>;
  payload: string;
}
