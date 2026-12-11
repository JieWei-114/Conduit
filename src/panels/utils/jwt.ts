// The Utils panel's JWT tool: a token read apart in this window, never sent anywhere. The
// signature is not checked here (that needs the key: a recipe's JWT verify step does it).

export interface Jwt {
  header: Record<string, unknown>;
  payload: Record<string, unknown>;
  /** the signature part as written; empty for an unsigned (`alg: none`) token */
  signature: string;
}

/** One part of a token: base64url (padding optional) of UTF-8 JSON. */
function part(s: string, which: string): Record<string, unknown> {
  if (!/^[A-Za-z0-9_\-+/]*={0,2}$/.test(s)) throw new Error(`the ${which} is not base64url`);
  let b = s.replace(/-/g, '+').replace(/_/g, '/').replace(/=+$/, '');
  if (b.length % 4 === 1) throw new Error(`the ${which} is not base64url: its length is off by one`);
  b += '='.repeat((4 - (b.length % 4)) % 4);
  let text: string;
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(atob(b), (c) => c.charCodeAt(0)));
  } catch {
    throw new Error(`the ${which} is not base64url of UTF-8 text`);
  }
  let v: unknown;
  try {
    v = JSON.parse(text);
  } catch {
    throw new Error(`the ${which} is not JSON: ${text.slice(0, 60)}`);
  }
  if (!v || typeof v !== 'object' || Array.isArray(v)) throw new Error(`the ${which} is not a JSON object`);
  return v as Record<string, unknown>;
}

/** A JWT read apart. A leading `Bearer ` or `Authorization:` and surrounding quotes are dropped,
 *  as a token is often pasted from a header or a log. Throws with why it is not one. */
export function readJwt(input: string): Jwt {
  const t = input
    .trim()
    .replace(/^authorization\s*:\s*/i, '')
    .replace(/^bearer\s+/i, '')
    .replace(/^["']|["']$/g, '')
    .trim();
  const parts = t.split('.');
  if (parts.length === 5) throw new Error('this is an encrypted JWT (JWE, five parts): it cannot be read without its key');
  if (parts.length !== 3) throw new Error(`a JWT has three parts joined by dots (header.payload.signature); this has ${parts.length}`);
  return { header: part(parts[0], 'header'), payload: part(parts[1], 'payload'), signature: parts[2] };
}

/** The registered claims that are times, in seconds since the epoch. */
export const TIME_CLAIMS = ['exp', 'iat', 'nbf', 'auth_time'] as const;

export type JwtState =
  | { kind: 'valid'; until?: number }
  | { kind: 'expired'; at: number }
  | { kind: 'not-yet'; from: number };

/** Whether the token's times allow it at `now` (milliseconds): `nbf` not passed yet, `exp`
 *  passed, or valid (until `exp`, when it has one). The signature is not part of this. */
export function jwtState(p: Record<string, unknown>, now: number): JwtState {
  const sec = (k: string) => (typeof p[k] === 'number' && Number.isFinite(p[k]) ? (p[k] as number) * 1000 : undefined);
  const exp = sec('exp');
  const nbf = sec('nbf');
  if (nbf !== undefined && now < nbf) return { kind: 'not-yet', from: nbf };
  if (exp !== undefined && now >= exp) return { kind: 'expired', at: exp };
  return { kind: 'valid', until: exp };
}
