import { BigNumber, parseJson, stringifyJson } from './json';
import { maskSecrets } from './vars';
import CREDENTIAL_NAMES from './credential-names.json';

export const MASK = '•••';

/** One shell word for bash or zsh; control characters use `$'…'` so a newline cannot end a `\`-continued command. */
export function shellQuote(s: string): string {
  if (!/[\x00-\x1f\x7f]/.test(s)) return `'${s.replace(/'/g, `'\\''`)}'`;
  const escaped = s.replace(/[\\'\x00-\x1f\x7f]/g, (c) => {
    switch (c) {
      case '\\':
        return '\\\\';
      case "'":
        return "\\'";
      case '\n':
        return '\\n';
      case '\r':
        return '\\r';
      case '\t':
        return '\\t';
      default:
        return `\\x${c.charCodeAt(0).toString(16).padStart(2, '0')}`;
    }
  });
  return `$'${escaped}'`;
}

export function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1048576).toFixed(1)} MB`;
}

/** The bytes `s` takes in Conduit's data file when it is part of a value a panel saves: escaped
 *  once as the panel stores it as JSON, and again as the store keeps that JSON as a string (a `"`
 *  is 4 bytes there, a CJK character 3, a line break 3). What a size budget for saved data counts. */
export function storedBytes(s: string): number {
  let n = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c === 0x22 || c === 0x5c) n += 4;
    else if (c < 0x20) n += c === 0x08 || c === 0x09 || c === 0x0a || c === 0x0c || c === 0x0d ? 3 : 7;
    else if (c < 0x80) n += 1;
    else if (c < 0x800) n += 2;
    else if (c >= 0xd800 && c <= 0xdfff) n += 2; // half of a 4-byte character
    else n += 3;
  }
  return n;
}

function fileStamp(): string {
  return new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-');
}

/** Revoking the object URL at once can cancel the download in an embedded webview. */
export function downloadText(panel: string, what: string, ext: string, content: string, type: string) {
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([content], { type }));
  a.download = `conduit-${panel}-${what}-${fileStamp()}.${ext}`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}

export function downloadJson(panel: string, what: string, data: unknown) {
  downloadText(panel, what, 'json', JSON.stringify(data, null, 2), 'application/json');
}

/** Whether a header, query or field name holds a credential by its name alone, by the list the
 *  store shares (credential-names.json, which says the rule): whole words, so `author`, `keyword`
 *  or `sessionCount` are ordinary names. A header line or query key masked here is one the store
 *  keeps in the Keychain. */
export function isSensitiveHeader(name: string): boolean {
  const words = name
    .replace(/([a-z])([A-Z])/g, '$1 $2')
    .toLowerCase()
    .split(/[^a-z]+/)
    .filter(Boolean);
  const last = words[words.length - 1];
  if (last === undefined) return false;
  const joined = words.join('');
  return (
    CREDENTIAL_NAMES.endings.some((e) => joined.endsWith(e)) ||
    (!CREDENTIAL_NAMES.labels.includes(last) && words.some((w) => CREDENTIAL_NAMES.words.includes(w)))
  );
}

/** The values of the credential headers among `h` (`x-api-key`, `authorization`…), to mask
 *  wherever a server echoes them back; very short ones are left out, as maskSecrets does. */
export function credentialValues(h: Record<string, string>): string[] {
  const out: string[] = [];
  for (const [k, v] of Object.entries(h)) {
    if (!isSensitiveHeader(k) || !v.trim()) continue;
    out.push(v.trim());
    // `Bearer abc…`: the token alone too, as it may come back without its scheme
    const bare = v.trim().replace(/^\S+\s+/, '');
    if (bare !== v.trim()) out.push(bare);
  }
  return out.filter((v) => v.length >= 4);
}

/** A raw query string with the values of credential-looking keys blanked. */
export function maskQuery(raw: string): string {
  return raw
    .split('&')
    .map((pair) => {
      const i = pair.indexOf('=');
      if (i < 0) return pair;
      let key = pair.slice(0, i);
      try {
        key = decodeURIComponent(key.replace(/\+/g, ' '));
      } catch {
        /* judged as written */
      }
      return isSensitiveHeader(key) ? `${pair.slice(0, i)}=${MASK}` : pair;
    })
    .join('&');
}

/** A URL with its userinfo password and credential-looking query values blanked. */
export function maskUrl(url: string): string {
  let out = url.replace(/^([a-z][a-z0-9+.-]*:\/\/)([^/?#\s]*)@/i, (m, scheme: string, info: string) => {
    const i = info.indexOf(':');
    return i < 0 ? m : `${scheme}${info.slice(0, i)}:${MASK}@`;
  });
  const q = out.indexOf('?');
  if (q < 0) return out;
  const hash = out.indexOf('#', q);
  const query = hash < 0 ? out.slice(q + 1) : out.slice(q + 1, hash);
  out = `${out.slice(0, q + 1)}${maskQuery(query)}${hash < 0 ? '' : out.slice(hash)}`;
  return out;
}

/**
 * Protobuf text (`name: "value"`, as a gRPC answer decoded from a .proto reads) with the values of
 * credential-named fields blanked, at any depth.
 */
export function maskProtoText(text: string): string {
  return text.replace(/^(\s*)([A-Za-z_][\w.]*)(\s*:\s*)("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|[^\s{}\[\]#]+)/gm, (m, pad: string, name: string, sep: string) =>
    isSensitiveHeader(name) ? `${pad}${name}${sep}"${MASK}"` : m,
  );
}

/** A header value with its credential blanked, keeping an auth scheme word: `Bearer •••`. */
export function maskHeaderValue(name: string, value: string): string {
  if (!isSensitiveHeader(name)) return value;
  return `${/^(bearer|basic|token|digest)\s/i.exec(value)?.[0] ?? ''}${MASK}`;
}

export function maskHeaders(h: Record<string, string>): Record<string, string> {
  return Object.fromEntries(Object.entries(h).map(([k, v]) => [k, isSensitiveHeader(k) ? MASK : v]));
}

/** Masks inside the data, never its JSON text, so a secret like `true` cannot break the JSON. */
/** A JSON body (object or array) with its credential fields blanked, for a copy that should not
 *  carry them; unchanged when it is not JSON or has nothing to blank (its own layout kept). */
export function maskJsonBody(body: string): string {
  const t = body.trim();
  if (!(t.startsWith('{') || t.startsWith('['))) return body;
  try {
    const parsed = parseJson(t);
    const masked = maskDeep(parsed, [], true);
    return stringifyJson(masked) === stringifyJson(parsed) ? body : stringifyJson(masked, 2);
  } catch {
    return body;
  }
}

export function maskDeep(value: unknown, secrets: string[], blankKeys = false): unknown {
  if (typeof value === 'string') return maskSecrets(value, secrets);
  if (value instanceof BigNumber) return value;
  if (Array.isArray(value)) return value.map((v) => maskDeep(v, secrets, blankKeys));
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value as Record<string, unknown>).map(([k, v]) => [
        k,
        blankKeys && typeof v === 'string' && isSensitiveHeader(k) ? MASK : maskDeep(v, secrets, blankKeys),
      ]),
    );
  }
  return value;
}
