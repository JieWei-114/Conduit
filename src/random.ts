/** Random values as `openssl rand` gives them: `n` cryptographically random bytes as hex,
 *  Base64 or Base64url, or a password of `n` characters from a set. */

export type RandomFormat = 'hex' | 'base64' | 'base64url' | 'password' | 'password-symbols';

const LETTERS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';
const SYMBOLS = '!#$%&()*+,-./:;<=>?@[]^_{|}~';

export const MAX_RANDOM = 4096;

/** `n` random bytes, from the browser's cryptographic generator (or `fill`, for tests). */
function bytes(n: number, fill: (b: Uint8Array) => void): Uint8Array {
  const out = new Uint8Array(n);
  // the generator gives at most 64 KB a call
  for (let i = 0; i < n; i += 65536) fill(out.subarray(i, Math.min(n, i + 65536)));
  return out;
}

/** Characters of `set` chosen uniformly: a byte past the last whole multiple of the set's size
 *  is drawn again, so no character comes up more often than another. */
function pick(set: string, n: number, fill: (b: Uint8Array) => void): string {
  const limit = 256 - (256 % set.length);
  let out = '';
  while (out.length < n) {
    for (const b of bytes(Math.max(16, (n - out.length) * 2), fill)) {
      if (b < limit) out += set[b % set.length];
      if (out.length === n) break;
    }
  }
  return out;
}

export function randomText(format: RandomFormat, n: number, fill: (b: Uint8Array) => void = (b) => crypto.getRandomValues(b)): string {
  if (!Number.isInteger(n) || n < 1 || n > MAX_RANDOM) throw new Error(`from 1 to ${MAX_RANDOM}`);
  if (format === 'password') return pick(LETTERS, n, fill);
  if (format === 'password-symbols') return pick(LETTERS + SYMBOLS, n, fill);
  const b = bytes(n, fill);
  if (format === 'hex') return Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
  let bin = '';
  for (const x of b) bin += String.fromCharCode(x);
  const b64 = btoa(bin);
  return format === 'base64' ? b64 : b64.replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** The `openssl` command that gives the same kind of value, where there is one. */
export function opensslFor(format: RandomFormat, n: number): string | null {
  if (format === 'hex') return `openssl rand -hex ${n}`;
  if (format === 'base64') return `openssl rand -base64 ${n}`;
  return null;
}
