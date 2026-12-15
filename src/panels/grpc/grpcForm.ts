/** The gRPC panel's pure pieces: the metadata a form sends, the checks on what is typed, and the
 *  grpcurl command for a direct call. Kept apart from the panel so they are tested on their own. */
import { authHeader, type AuthState } from '../../components/AuthBox';
import { maskDeep, maskHeaderValue, maskJsonBody, maskProtoText, shellQuote } from '../../lib/share';

/**
 * Request metadata: the extra `name: value` lines, names lowercased as gRPC sends them, then the
 * Auth box's authorization, which wins over an `authorization` line so one credential is sent,
 * the same one every time.
 */
export function headersOf(f: { extraHeaders: string; auth: AuthState }): Record<string, string> {
  const headers: Record<string, string> = {};
  for (const line of f.extraHeaders.split('\n')) {
    const i = line.indexOf(':');
    if (i > 0) headers[line.slice(0, i).trim().toLowerCase()] = line.slice(i + 1).trim();
  }
  const a = authHeader(f.auth);
  if (a) headers.authorization = a;
  return headers;
}

/**
 * The metadata lines that are not sent, each with why: a line that is not `name: value`, or a
 * name gRPC cannot carry (letters, digits, `-`, `_`, `.`; lower case is sent either way).
 */
export function badMetadataLines(text: string): { line: number; why: string }[] {
  const out: { line: number; why: string }[] = [];
  text.split('\n').forEach((raw, i) => {
    const l = raw.trim();
    if (!l) return;
    const at = l.indexOf(':');
    if (at <= 0) out.push({ line: i + 1, why: 'not name: value' });
    else if (!/^[A-Za-z0-9_.-]+$/.test(l.slice(0, at).trim())) out.push({ line: i + 1, why: `"${l.slice(0, at).trim()}" is not a metadata name` });
  });
  return out;
}

/** Whether the metadata already has a line for `name` (any case). */
export function hasMetadata(text: string, name: string): boolean {
  return text.split('\n').some((l) => l.slice(0, l.indexOf(':')).trim().toLowerCase() === name.toLowerCase());
}

/** Whether the metadata has its own `authorization` line that the Auth box overrides. */
export function authLineOverridden(f: { extraHeaders: string; auth: AuthState }): boolean {
  return !!authHeader(f.auth) && f.extraHeaders.split('\n').some((l) => /^\s*authorization\s*:/i.test(l));
}

/** Why a typed timeout cannot be sent, or '' when it can: whole milliseconds above 0. */
export function timeoutProblem(v: string): string {
  return /^\d+$/.test(v.trim()) && Number(v) > 0 ? '' : 'Timeout must be a whole number of milliseconds above 0';
}

/** Why a typed port cannot be dialled, or '' when it can (a host:port in Host wins over it). */
export function portProblem(host: string, port: string): string {
  if (/^.+:\d+$/.test(host.trim()) || /\{\{/.test(port)) return '';
  const p = port.trim() || '50051';
  return /^\d+$/.test(p) && Number(p) >= 1 && Number(p) <= 65535 ? '' : 'Port must be a number from 1 to 65535';
}

/** A request body with credential-named fields blanked: JSON by its keys, protobuf text by its names. */
function maskedBody(body: string): string {
  return body.trim().startsWith('{') ? maskJsonBody(body) : maskProtoText(body);
}

/**
 * A direct call as a grpcurl command. `method` is `package.Service/Method`; `proto` names the
 * .proto file when the method comes from one (grpcurl then needs no reflection). The body goes
 * on stdin, so its quotes need no escaping; protobuf text is sent with `-format text`. Unless
 * `reveal`, credential metadata and credential-named body fields are masked.
 */
export function grpcurlOf(c: {
  target: string;
  plaintext: boolean;
  skipVerify?: boolean;
  authority?: string;
  method: string;
  headers: Record<string, string>;
  body: string;
  proto?: { root: string; file: string };
  timeoutMs?: string;
  reveal?: boolean;
}): string {
  const lines = ['grpcurl'];
  if (c.plaintext) lines.push('-plaintext');
  else if (c.skipVerify) lines.push('-insecure');
  if (c.authority?.trim()) lines.push(`-authority ${shellQuote(c.authority.trim())}`);
  if (c.proto) lines.push(`-import-path ${shellQuote(c.proto.root)}`, `-proto ${shellQuote(c.proto.file)}`);
  const secs = Number(c.timeoutMs) / 1000;
  if (secs > 0) lines.push(`-max-time ${secs}`);
  for (const [k, v] of Object.entries(c.headers)) if (v) lines.push(`-H ${shellQuote(`${k}: ${c.reveal ? v : maskHeaderValue(k, v)}`)}`);
  const body = c.body.trim();
  if (body && !body.startsWith('{')) lines.push('-format text');
  lines.push(body ? '-d @' : `-d '{}'`);
  lines.push(shellQuote(c.target), shellQuote(c.method.replace(/^\//, '')));
  const cmd = lines.join(' \\\n  ');
  if (!body) return cmd;
  // a quoted heredoc: nothing in the body is expanded by the shell
  let end = 'GRPC_BODY';
  while (body.split('\n').includes(end)) end += '_';
  return `${cmd} <<'${end}'\n${c.reveal ? body : maskedBody(body)}\n${end}`;
}
