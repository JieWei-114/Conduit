export function joinUrl(base: string, ...parts: string[]): string {
  const head = base.trim().replace(/\/+$/, '');
  const tail = parts
    .map((p) => p.trim().replace(/^\/+|\/+$/g, ''))
    .filter(Boolean)
    .join('/');
  return tail ? `${head}/${tail}` : head;
}

export function appendQuery(url: string, query: string): string {
  if (!query) return url;
  const hash = url.indexOf('#');
  const head = hash >= 0 ? url.slice(0, hash) : url;
  const frag = hash >= 0 ? url.slice(hash) : '';
  const sep = !head.includes('?') ? '?' : /[?&]$/.test(head) ? '' : '&';
  return `${head}${sep}${query}${frag}`;
}

/**
 * A query string as people read it: each key and value %-decoded (`+` as a space), except the
 * escapes of what would then read as part of the query itself (`&`, `=`, `#`, `+`, `%`) or of a
 * control character, which stay as they came, so `a=x%26b%3Dc` does not read as two pairs. A part
 * that does not decode (bytes that are not UTF-8) is left as it came.
 */
export function readableQuery(raw: string): string {
  const part = (s: string) => {
    const kept: string[] = [];
    // the escapes to keep are set aside first, so decoding cannot turn them into separators
    const marked = s.replace(/%(2[356Bb]|3[Dd]|[01][0-9A-Fa-f]|7[Ff])/g, (m) => `\u0000${kept.push(m) - 1}\u0000`);
    let out: string;
    try {
      out = decodeURIComponent(marked.replace(/\+/g, ' '));
    } catch {
      return s;
    }
    return out.replace(/\u0000(\d+)\u0000/g, (_, i: string) => kept[Number(i)]);
  };
  return raw
    .split('&')
    .map((pair) => {
      const eq = pair.indexOf('=');
      return eq < 0 ? part(pair) : `${part(pair.slice(0, eq))}=${part(pair.slice(eq + 1))}`;
    })
    .join('&');
}

/** The host and port a URL goes to; the text itself when it is not one yet (`{{host}}/a`). */
export function hostOf(url: string): string {
  try {
    return new URL(url.trim()).host || url.trim();
  } catch {
    return url.trim().replace(/^[a-z][a-z0-9+.-]*:\/\//i, '').split(/[/?#]/)[0];
  }
}
