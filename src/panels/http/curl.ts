// Reading a pasted cURL command into the parts of an HTTP request: the HTTP panel's Import cURL.
// It covers what browsers' "Copy as cURL" and hand-written commands use; what curl would read
// from a local file cannot be, so it is named in `notes` instead of being dropped silently.

interface CurlKV {
  key: string;
  value: string;
}

export interface CurlRequest {
  method: string;
  url: string;
  query: CurlKV[];
  /** header lines other than Authorization, as `name: value` */
  headers: string[];
  auth?: { type: 'bearer'; bearer: string } | { type: 'basic'; user: string; pass: string } | { type: 'raw'; raw: string };
  bodyKind?: 'json' | 'raw' | 'form' | 'multipart';
  body?: string;
  /** form fields (form and multipart bodies) */
  form?: CurlKV[];
  /** files a multipart body uploads; curl reads them from disk, so they must be picked again */
  files?: { field: string; name: string }[];
  /** `-k`: the server's certificate is not checked */
  insecure?: boolean;
  /** `-L`: redirects are followed */
  followRedirects?: boolean;
  timeoutMs?: string;
  /** what was not carried over, and why, for the user */
  notes: string[];
}

/** Split a command line the way a POSIX shell would: quotes, `$'…'`, escapes and line continuations. */
export function shellWords(text: string): string[] {
  const out: string[] = [];
  let cur = '';
  let inWord = false;
  let i = 0;
  const n = text.length;
  while (i < n) {
    const c = text[i];
    if (c === '\\' && text[i + 1] === '\n') {
      i += 2; // a line continuation
      continue;
    }
    if (c === '\\' && text[i + 1] === '\r' && text[i + 2] === '\n') {
      i += 3;
      continue;
    }
    if (/\s/.test(c)) {
      if (inWord) out.push(cur);
      cur = '';
      inWord = false;
      i++;
      continue;
    }
    inWord = true;
    if (c === "'") {
      const end = text.indexOf("'", i + 1);
      const stop = end === -1 ? n : end;
      cur += text.slice(i + 1, stop);
      i = stop + 1;
    } else if (c === '$' && text[i + 1] === "'") {
      // ANSI-C quoting, as Chrome writes a body or header that holds a quote or a newline
      i += 2;
      while (i < n && text[i] !== "'") {
        if (text[i] === '\\' && i + 1 < n) {
          const [ch, used] = ansiEscape(text, i + 1);
          cur += ch;
          i = i + 1 + used;
        } else cur += text[i++];
      }
      i++;
    } else if (c === '"') {
      i++;
      while (i < n && text[i] !== '"') {
        // inside double quotes a backslash escapes only these
        if (text[i] === '\\' && i + 1 < n && '"\\$`\n'.includes(text[i + 1])) {
          if (text[i + 1] !== '\n') cur += text[i + 1];
          i += 2;
        } else cur += text[i++];
      }
      i++;
    } else if (c === '\\' && i + 1 < n) {
      cur += text[i + 1];
      i += 2;
    } else {
      cur += c;
      i++;
    }
  }
  if (inWord) out.push(cur);
  return out;
}

/** One escape of `$'…'` starting at `text[at]` (just after the backslash): the text and how many characters it used. */
function ansiEscape(text: string, at: number): [string, number] {
  const c = text[at];
  const simple: Record<string, string> = { n: '\n', t: '\t', r: '\r', a: '\x07', b: '\b', e: '\x1b', E: '\x1b', f: '\f', v: '\v', '\\': '\\', "'": "'", '"': '"', '?': '?' };
  if (c in simple) return [simple[c], 1];
  const hex = (len: number, from: number) => {
    const m = text.slice(from, from + len).match(/^[0-9a-fA-F]+/);
    return m ? m[0] : '';
  };
  if (c === 'x') {
    const h = hex(2, at + 1);
    return h ? [String.fromCharCode(parseInt(h, 16)), 1 + h.length] : ['\\x', 1];
  }
  if (c === 'u' || c === 'U') {
    const h = hex(c === 'u' ? 4 : 8, at + 1);
    return h ? [String.fromCodePoint(parseInt(h, 16)), 1 + h.length] : ['\\' + c, 1];
  }
  const oct = text.slice(at, at + 3).match(/^[0-7]{1,3}/);
  if (oct) return [String.fromCharCode(parseInt(oct[0], 8)), oct[0].length];
  return ['\\' + c, 1];
}

/** `url` without its `#fragment`, split at its first `?` into the base and its query parameters. */
export function splitUrl(url: string): { base: string; query: CurlKV[] } {
  const hash = url.indexOf('#');
  const noFrag = hash >= 0 ? url.slice(0, hash) : url;
  const q = noFrag.indexOf('?');
  if (q < 0) return { base: noFrag, query: [] };
  const qs = noFrag.slice(q + 1);
  return { base: noFrag.slice(0, q), query: qs ? [...new URLSearchParams(qs)].map(([key, value]) => ({ key, value })) : [] };
}

// options that take a value, so the value is never mistaken for the URL
const SHORT_WITH_ARG = new Set('XHdFubAemowxUEKTrcDyYzCtQ'.split(''));
const LONG_WITH_ARG = new Set([
  'request', 'header', 'data', 'data-raw', 'data-binary', 'data-ascii', 'data-urlencode', 'json', 'form', 'form-string',
  'user', 'cookie', 'user-agent', 'referer', 'url', 'max-time', 'connect-timeout', 'output', 'write-out', 'proxy',
  'proxy-user', 'cacert', 'capath', 'cert', 'cert-type', 'key', 'key-type', 'pass', 'resolve', 'connect-to', 'retry',
  'retry-delay', 'retry-max-time', 'cookie-jar', 'upload-file', 'range', 'max-redirs', 'config', 'interface',
  'speed-limit', 'speed-time', 'limit-rate', 'oauth2-bearer', 'aws-sigv4', 'dump-header', 'trace', 'trace-ascii',
  'stderr', 'proto', 'proto-redir', 'unix-socket', 'abstract-unix-socket', 'noproxy', 'dns-servers', 'local-port',
  'time-cond', 'telnet-option', 'quote', 'variable', 'request-target', 'max-filesize', 'expect100-timeout', 'ciphers',
  'tls-max', 'pinnedpubkey', 'proxy-header', 'preproxy', 'socks5', 'socks5-hostname', 'happy-eyeballs-timeout-ms',
]);
const SHORT_LONG: Record<string, string> = {
  X: 'request', H: 'header', d: 'data', F: 'form', u: 'user', b: 'cookie', A: 'user-agent', e: 'referer', m: 'max-time',
  o: 'output', w: 'write-out', x: 'proxy', U: 'proxy-user', E: 'cert', K: 'config', T: 'upload-file', r: 'range',
  c: 'cookie-jar', D: 'dump-header', y: 'speed-time', Y: 'speed-limit', z: 'time-cond', C: 'continue-at', t: 'telnet-option',
  Q: 'quote', L: 'location', k: 'insecure', I: 'head', G: 'get',
};

const FORM_BODY = /^[^=&\s]+=[^&]*(&[^=&\s]+=[^&]*)*$/;

/**
 * The request a cURL command sends, or `null` when `text` holds no `curl` command, or `{error}`
 * when it is not an HTTP request this panel sends (a gRPC-Web call).
 */
export function parseCurl(text: string): CurlRequest | { error: string } | null {
  // comments and `cd … &&` wrappers are tolerated: parsing starts at the curl word
  const idx = text.search(/(^|\s)curl\s/);
  if (idx === -1) return null;
  const words = shellWords(text.slice(idx).trimStart());
  const notes: string[] = [];
  const headers: string[] = [];
  const data: { text: string; mode: 'data' | 'raw' | 'urlencode' }[] = [];
  const formParts: CurlKV[] = [];
  const files: { field: string; name: string }[] = [];
  let method = '';
  let url = '';
  // an Authorization header wins over -u and --oauth2-bearer, whatever the order, as in curl
  let headerAuth: CurlRequest['auth'];
  let optionAuth: { auth: NonNullable<CurlRequest['auth']>; flag: string } | undefined;
  let getMode = false;
  let json = false;
  const out: CurlRequest = { method: 'GET', url: '', query: [], headers: [], notes };

  const take = (name: string, value: string) => {
    switch (name) {
      case 'request':
        method = value.toUpperCase();
        break;
      case 'header': {
        const i = value.indexOf(':');
        const key = i > 0 ? value.slice(0, i).trim() : '';
        const v = i > 0 ? value.slice(i + 1).trim() : '';
        if (key.toLowerCase() === 'authorization') {
          const bearer = v.match(/^Bearer\s+(.+)$/i);
          headerAuth = bearer ? { type: 'bearer', bearer: bearer[1] } : { type: 'raw', raw: v };
        } else if (key) headers.push(`${key}: ${v}`);
        break;
      }
      case 'data':
      case 'data-ascii':
      case 'data-binary':
      case 'json':
        if (value.startsWith('@')) notes.push(`the body is read from the file ${value.slice(1)}: paste its contents into Body`);
        // -d drops newlines, as curl does; --data-binary and --json keep them
        else data.push({ text: name === 'data' || name === 'data-ascii' ? value.replace(/[\r\n]/g, '') : value, mode: 'raw' });
        if (name === 'json') json = true;
        break;
      case 'data-raw':
        data.push({ text: value, mode: 'raw' });
        break;
      case 'data-urlencode':
        if (/^[^=]*@/.test(value) && !value.includes('=')) notes.push(`--data-urlencode ${value} reads a file: paste its contents into Body`);
        else data.push({ text: value, mode: 'urlencode' });
        break;
      case 'form':
      case 'form-string': {
        const i = value.indexOf('=');
        if (i <= 0) break;
        const key = value.slice(0, i);
        const v = value.slice(i + 1);
        if (name === 'form' && v.startsWith('@')) {
          files.push({ field: key, name: v.slice(1).split(';')[0].split('/').pop() || v.slice(1) });
          notes.push(`pick the file ${v.slice(1).split(';')[0]} again under Files`);
        } else if (name === 'form' && v.startsWith('<')) notes.push(`field ${key} is read from the file ${v.slice(1)}: type its value`);
        else formParts.push({ key, value: name === 'form' ? v.split(';')[0] : v });
        break;
      }
      case 'user': {
        const [u, ...p] = value.split(':');
        optionAuth = { auth: { type: 'basic', user: u, pass: p.join(':') }, flag: '-u' };
        break;
      }
      case 'oauth2-bearer':
        optionAuth = { auth: { type: 'bearer', bearer: value }, flag: '--oauth2-bearer' };
        break;
      case 'cookie':
        if (value.includes('=')) headers.push(`Cookie: ${value}`);
        else notes.push(`cookies are read from the file ${value}: add a Cookie header instead`);
        break;
      case 'user-agent':
        headers.push(`User-Agent: ${value}`);
        break;
      case 'referer':
        headers.push(`Referer: ${value}`);
        break;
      case 'url':
        url = value;
        break;
      case 'max-time': {
        const s = Number(value);
        if (s > 0) out.timeoutMs = String(Math.round(s * 1000));
        break;
      }
      case 'upload-file':
        notes.push(`the body is the file ${value}: paste its contents into Body`);
        if (!method) method = 'PUT';
        break;
      case 'proxy':
      case 'cert':
      case 'cacert':
      case 'unix-socket':
        notes.push(`--${name} is not used here`);
        break;
    }
  };
  const flag = (name: string) => {
    if (name === 'location' || name === 'location-trusted') out.followRedirects = true;
    else if (name === 'insecure') out.insecure = true;
    else if (name === 'head') method = 'HEAD';
    else if (name === 'get') getMode = true;
  };

  for (let i = 1; i < words.length; i++) {
    const w = words[i];
    if (w.startsWith('--') && w.length > 2) {
      const name = w.slice(2);
      if (LONG_WITH_ARG.has(name)) take(name, words[++i] ?? '');
      else flag(name);
    } else if (w.startsWith('-') && w.length > 1) {
      // short options: `-XPOST` carries its value, `-sSL` is three flags
      for (let j = 1; j < w.length; j++) {
        const c = w[j];
        if (SHORT_WITH_ARG.has(c)) {
          const value = j + 1 < w.length ? w.slice(j + 1) : (words[++i] ?? '');
          take(SHORT_LONG[c] ?? c, value);
          break;
        }
        if (SHORT_LONG[c]) flag(SHORT_LONG[c]);
      }
    } else if (!url) url = w;
  }

  const lower = headers.map((h) => h.toLowerCase());
  // only a gRPC-Web content type makes it a gRPC call; a file body (`--data-binary @x`) is not one
  if (lower.some((h) => /^content-type:\s*application\/grpc-web/.test(h) || h.startsWith('x-grpc-web:')))
    return { error: 'This is a gRPC-Web request — use the gRPC panel, not HTTP.' };
  if (json) {
    if (!lower.some((h) => h.startsWith('content-type:'))) headers.push('Content-Type: application/json');
    if (!lower.some((h) => h.startsWith('accept:'))) headers.push('Accept: application/json');
  }

  // curl sends a URL without a scheme over http
  if (url && !/^[a-z][a-z0-9+.-]*:\/\//i.test(url) && !url.startsWith('{{')) url = `http://${url}`;
  const { base, query } = splitUrl(url);
  out.url = base;
  out.query = query;

  // several data options are joined with &, as curl does; --data-urlencode encodes its value
  const body = data
    .map((d) => {
      if (d.mode !== 'urlencode') return d.text;
      const eq = d.text.indexOf('=');
      if (eq < 0) return encodeURIComponent(d.text);
      return `${d.text.slice(0, eq) ? `${d.text.slice(0, eq)}=` : ''}${encodeURIComponent(d.text.slice(eq + 1))}`;
    })
    .join('&');

  if (getMode) {
    // -G: the data goes into the query string of a GET
    if (body) out.query = [...out.query, ...[...new URLSearchParams(body)].map(([key, value]) => ({ key, value }))];
    out.method = method || 'GET';
  } else if (formParts.length || files.length) {
    out.method = method || 'POST';
    out.bodyKind = 'multipart';
    out.form = formParts;
    out.files = files;
  } else {
    out.method = method || (body ? 'POST' : 'GET');
    if (body) {
      const ctIdx = lower.findIndex((h) => h.startsWith('content-type:'));
      const ct = ctIdx >= 0 ? lower[ctIdx].slice('content-type:'.length).trim() : '';
      const t = body.trim();
      let isJson = false;
      if (t.startsWith('{') || t.startsWith('[')) {
        try {
          JSON.parse(t);
          isJson = true;
        } catch {
          /* text that only looks like JSON */
        }
      }
      if (isJson) {
        out.bodyKind = 'json';
        out.body = body;
      } else if (!json && (!ct || ct.startsWith('application/x-www-form-urlencoded')) && FORM_BODY.test(body)) {
        // curl's -d is a form post unless told otherwise: shown as fields, which the panel encodes
        out.bodyKind = 'form';
        out.form = [...new URLSearchParams(body)].map(([key, value]) => ({ key, value }));
        if (ctIdx >= 0) headers.splice(ctIdx, 1);
      } else {
        out.bodyKind = 'raw';
        out.body = body;
        // curl's -d says application/x-www-form-urlencoded when nothing names a type: kept, so the
        // request sends what curl did rather than the panel's text/plain
        if (!ct && !json) headers.push('Content-Type: application/x-www-form-urlencoded');
      }
    }
  }
  out.headers = headers;
  if (headerAuth && optionAuth) notes.push(`${optionAuth.flag} is not used: the Authorization header wins, as in curl`);
  const auth = headerAuth ?? optionAuth?.auth;
  if (auth) out.auth = auth;
  return out;
}
