/** One Commands line split into arguments the way redis-cli reads it: spaces separate them,
 *  quotes group words. In double quotes a backslash escapes: `\"`, `\\`, `\n`, `\r`, `\t`, `\b`,
 *  `\a` and `\xHH` (a byte); in single quotes only `\'` is an escape and other backslashes stay as
 *  they are. So a value holding both kinds of quote can be typed. */
export function tokenize(line: string): string[] {
  const out: string[] = [];
  const n = line.length;
  let i = 0;
  const CTRL: Record<string, string> = { n: '\n', r: '\r', t: '\t', b: '\b', a: '\x07' };
  while (i < n) {
    while (i < n && /\s/.test(line[i])) i++;
    if (i >= n) break;
    let arg = '';
    while (i < n && !/\s/.test(line[i])) {
      const q = line[i];
      if (q !== '"' && q !== "'") {
        arg += line[i++];
        continue;
      }
      i++;
      while (i < n && line[i] !== q) {
        const c = line[i + 1];
        if (line[i] === '\\' && i + 1 < n && q === "'" && c === "'") {
          arg += "'";
          i += 2;
        } else if (line[i] === '\\' && i + 1 < n && q === '"') {
          const hex = c === 'x' ? line.slice(i + 2, i + 4) : '';
          if (/^[0-9a-f]{2}$/i.test(hex)) {
            arg += String.fromCharCode(parseInt(hex, 16));
            i += 4;
          } else {
            arg += CTRL[c] ?? c;
            i += 2;
          }
        } else arg += line[i++];
      }
      i++; // the closing quote
    }
    out.push(arg);
  }
  return out;
}
