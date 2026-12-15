import { redisSwitchesDb } from '../../lib/queryChanges';

/** One Commands line split into arguments the way redis-cli reads it: spaces separate them,
 *  quotes group words. In double quotes a backslash escapes: `\"`, `\\`, `\n`, `\r`, `\t`, `\b`,
 *  `\a` and `\xHH` (a byte); in single quotes only `\'` is an escape and other backslashes stay as
 *  they are. So a value holding both kinds of quote can be typed. A line redis-cli refuses with
 *  "Invalid argument(s)" (a quote never closed, a closing quote with more right after it) comes
 *  back as `{ error }`, so it is never sent cut short. */
export function splitArgs(line: string): { args: string[] } | { error: string } {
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
      const opened = i;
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
      if (i >= n) return { error: `the ${q === '"' ? 'double' : 'single'} quote at column ${opened + 1} is never closed` };
      i++; // the closing quote
      if (i < n && !/\s/.test(line[i])) return { error: `the closing quote at column ${i} must be followed by a space` };
    }
    out.push(arg);
  }
  return { args: out };
}

/** `line`'s arguments; a line `splitArgs` refuses throws its reason. */
export function tokenize(line: string): string[] {
  const r = splitArgs(line);
  if ('error' in r) throw new Error(r.error);
  return r.args;
}

/** What a batch acts on, for its confirmation: `target` (host, port and database), or the whole
 *  server when a command there ignores the database (FLUSHALL empties every one of them). */
export function scopeOf(target: string, argvs: string[][]): string {
  if (argvs.some((a) => (a[0] ?? '').toLowerCase() === 'flushall')) return `every database of ${target.replace(/\/\d+$/, '')}`;
  return redisSwitchesDb(argvs) ? `${target} (this script switches database)` : target;
}

/** Whether a batch's results leave `key` deleted, so Target key lets go of it as Delete key does.
 *  Certain only: a DEL/UNLINK that removed every key it named (`DEL a b` answering 1 does not say
 *  which one went), or a GETDEL that found it; and no command after it names the key again
 *  (`DEL k` then `SET k v` leaves k there; a read after it keeps the target too, which is harmless). */
export function targetDeleted(results: { argv: string[]; ok: boolean; reply?: unknown }[], key: string): boolean {
  if (!key) return false;
  let gone = false;
  for (const x of results) {
    if (!x.argv.slice(1).includes(key)) continue;
    const cmd = (x.argv[0] ?? '').toLowerCase();
    const removed =
      x.ok &&
      (cmd === 'getdel' ? x.reply != null : (cmd === 'del' || cmd === 'unlink') && Number(x.reply) === x.argv.length - 1);
    gone = removed;
  }
  return gone;
}

/** The warning beside Run for a batch with commands that change things (`danger`, as
 *  `redisChange` lists them): FLUSHALL's reach said apart, the rest named. */
export function dangerHint(danger: string): string {
  const all = danger.split(', ');
  const others = all.filter((c) => c !== 'FLUSHALL');
  const rest = others.length ? `${others.join(', ')} can delete, take out, block or reconfigure` : '';
  if (others.length === all.length) return rest;
  const flush = 'FLUSHALL empties every database on the server, not only the one in use';
  return rest ? `${flush}; ${rest}` : flush;
}
