/** JSON helpers that keep every digit of an integer a JavaScript number cannot hold exactly
 *  (beyond ±2^53, e.g. a 64-bit id such as 1234567890123456789). `JSON.parse` would round such
 *  an id to 1234567890123456800 without a word, which in a debugging tool shows a wrong value. */

/** An integer kept as its exact text; shown and copied like a number. */
export class BigNumber {
  constructor(readonly text: string) {}
  toString() {
    return this.text;
  }
  toJSON() {
    return this.text;
  }
}

/** Each JSON token of `text` in turn: strings and numbers verbatim, structural characters, and
 *  whitespace dropped. Assumes valid JSON (the callers check with `JSON.parse` first). */
function tokens(text: string): string[] {
  const out: string[] = [];
  let i = 0;
  const n = text.length;
  while (i < n) {
    const c = text[i];
    if (c === ' ' || c === '\t' || c === '\n' || c === '\r') {
      i++;
    } else if (c === '"') {
      let j = i + 1;
      while (j < n && text[j] !== '"') j += text[j] === '\\' ? 2 : 1;
      out.push(text.slice(i, j + 1));
      i = j + 1;
    } else if ('{}[]:,'.includes(c)) {
      out.push(c);
      i++;
    } else {
      let j = i;
      while (j < n && !' \t\n\r{}[]:,"'.includes(text[j])) j++;
      out.push(text.slice(i, j));
      i = j;
    }
  }
  return out;
}

/** Whether a number token is an integer a JavaScript number cannot hold exactly.
 *  Known gap: only plain digit runs are kept; `1.0E19` or `12345678901234567.0` are rounded as
 *  `JSON.parse` rounds them. Left so because ids are sent as plain digits. */
function unsafeInteger(token: string): boolean {
  return /^-?\d{16,}$/.test(token) && !Number.isSafeInteger(Number(token));
}

/** Whether `text` might hold an unsafe integer at all: none can without 16 digits in a row, so
 *  most bodies skip the slower exact path. */
const mayHoldBigInt = (text: string) => /\d{16}/.test(text);

/** The value of `all` (valid JSON tokens), built without recursion so deep nesting cannot
 *  overflow the stack. Keys are set as own properties, so a `"__proto__"` key stays a key. */
function build(all: string[]): unknown {
  let root: unknown;
  const stack: { c: unknown[] | Record<string, unknown>; key: string }[] = [];
  const put = (v: unknown) => {
    const top = stack[stack.length - 1];
    if (!top) root = v;
    else if (Array.isArray(top.c)) top.c.push(v);
    else Object.defineProperty(top.c, top.key, { value: v, enumerable: true, writable: true, configurable: true });
  };
  for (let k = 0; k < all.length; k++) {
    const t = all[k];
    if (t === '{' || t === '[') {
      const c = t === '{' ? {} : [];
      put(c);
      stack.push({ c, key: '' });
    } else if (t === '}' || t === ']') {
      stack.pop();
    } else if (t === ',' || t === ':') {
      // structure only
    } else if (t[0] === '"') {
      const s = JSON.parse(t) as string;
      const top = stack[stack.length - 1];
      if (top && !Array.isArray(top.c) && all[k + 1] === ':') top.key = s;
      else put(s);
    } else if (t === 'true' || t === 'false' || t === 'null') {
      put(JSON.parse(t));
    } else {
      put(unsafeInteger(t) ? new BigNumber(t) : Number(t));
    }
  }
  return root;
}

/** `text` parsed like `JSON.parse`, except that integers beyond a number's exact range come back
 *  as `BigNumber`s with their digits intact. Throws on invalid JSON, like `JSON.parse`. */
export function parseJson(text: string): unknown {
  const plain = JSON.parse(text); // the same error, and message, as JSON.parse for invalid input
  if (!mayHoldBigInt(text)) return plain;
  const all = tokens(text);
  return all.some(unsafeInteger) ? build(all) : plain;
}

/** `text` re-laid out like `JSON.stringify(…, null, indent)` (one line when `indent` is 0),
 *  except that integers beyond a number's exact range keep every digit. Throws on invalid JSON,
 *  like `JSON.parse`. */
export function formatJson(text: string, indent = 2): string {
  const plain = JSON.parse(text);
  if (!mayHoldBigInt(text)) return JSON.stringify(plain, null, indent);
  const all = tokens(text);
  if (!all.some(unsafeInteger)) return JSON.stringify(plain, null, indent);
  let out = '';
  let depth = 0;
  const nl = () => (indent ? `\n${' '.repeat(indent * depth)}` : '');
  for (let k = 0; k < all.length; k++) {
    const t = all[k];
    if (t === '{' || t === '[') {
      const close = t === '{' ? '}' : ']';
      if (all[k + 1] === close) {
        out += t + close;
        k++;
      } else {
        depth++;
        out += t + nl();
      }
    } else if (t === '}' || t === ']') {
      depth--;
      out += nl() + t;
    } else if (t === ',') {
      out += ',' + nl();
    } else if (t === ':') {
      out += indent ? ': ' : ':';
    } else {
      // strings and other numbers written as JSON.stringify writes them; unsafe integers as sent
      out += unsafeInteger(t) ? t : JSON.stringify(JSON.parse(t));
    }
  }
  return out;
}

/** `value` as JSON text like `JSON.stringify(value, null, indent)`, with each `BigNumber`
 *  written as a bare number instead of a quoted string. */
export function stringifyJson(value: unknown, indent = 0): string {
  // a per-call tag, so no real string can be mistaken for a placeholder
  const tag = `${Math.random().toString(36).slice(2)}:`;
  // the replacer sees the value after `toJSON`, so it looks at the holder's own value
  const text = JSON.stringify(
    value,
    function (this: Record<string, unknown>, k: string, v: unknown) {
      const raw = this[k];
      return raw instanceof BigNumber ? tag + raw.text : v;
    },
    indent,
  );
  return text.split(`"${tag}`).map((part, i) => (i === 0 ? part : part.replace('"', ''))).join('');
}
