/** What can be told about a Redis Lua script by reading it, before it runs. */
export interface LuaNote {
  line: number;
  text: string;
}

/** The script with its comments and the inside of its strings blanked, each character in its
 *  place; `strings` false keeps the strings. */
function code(script: string, strings: boolean): string {
  return script.replace(/--\[(=*)\[[\s\S]*?\]\1\]|--[^\n]*|\[(=*)\[[\s\S]*?\]\2\]|"(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'/g, (m) => {
    if (!m.startsWith('--') && !strings) return m;
    return m.replace(/[^\n]/g, ' ');
  });
}

const lineOf = (s: string, at: number) => s.slice(0, at).split('\n').length;

/** Commands that hold every other client up while they run over the whole database. */
const SLOW = new Set(['keys', 'flushall', 'flushdb', 'smembers', 'hgetall']);
/** Commands whose first argument is not a key. */
const NO_KEY = new Set(['keys', 'scan', 'time', 'publish', 'spublish', 'ping', 'echo', 'info', 'dbsize', 'flushall', 'flushdb', 'select', 'eval', 'object', 'xread', 'xreadgroup', 'randomkey', 'config', 'script', 'function', 'memory', 'debug', 'bitop', 'client', 'cluster', 'command', 'wait', 'lolwut']);

/** The highest KEYS[n] or ARGV[n] the script names, 0 for none. */
function highest(script: string, name: 'KEYS' | 'ARGV'): number {
  return Math.max(0, ...[...code(script, true).matchAll(new RegExp(`\\b${name}\\s*\\[\\s*(\\d+)\\s*\\]`, 'g'))].map((m) => Number(m[1])));
}

export function luaNotes(script: string, keys: number, args: number): LuaNote[] {
  const out: LuaNote[] = [];
  const text = code(script, false);
  for (const m of text.matchAll(/\bredis\s*\.\s*p?call\s*\(\s*(['"])(\w+)\1\s*(?:,\s*(['"])((?:[^'"\\\n]|\\.)*)\3)?/g)) {
    const cmd = m[2].toLowerCase();
    const line = lineOf(text, m.index);
    if (SLOW.has(cmd)) out.push({ line, text: `${cmd.toUpperCase()} reads everything at once, and Redis serves nobody else while a script runs.` });
    if (m[4] !== undefined && !NO_KEY.has(cmd)) out.push({ line, text: `The key '${m[4]}' is written in the script. Pass it in KEYS: a cluster picks the server by KEYS.` });
  }
  const missing = (name: 'KEYS' | 'ARGV', given: number, what: string) => {
    const need = highest(script, name);
    if (need > given) {
      const at = code(script, true).search(new RegExp(`\\b${name}\\s*\\[\\s*${need}\\s*\\]`));
      out.push({ line: lineOf(script, at), text: `${name}[${need}] is used, but ${given ? `only ${given}` : 'no'} ${what}${given === 1 ? ' is' : 's are'} given: it will be nil.` });
    }
  };
  missing('KEYS', keys, 'key');
  missing('ARGV', args, 'argument');
  return out.sort((a, b) => a.line - b.line);
}

/** One entry per line; a line end at the bottom adds nothing, an empty line in between is an empty
 *  entry (an argument may be empty). */
export function entries(text: string): string[] {
  const t = text.replace(/\r\n?/g, '\n').replace(/\n$/, '');
  return t === '' ? [] : t.split('\n');
}

/** Equal replies counted together, the most common first. */
export function tally(replies: string[]): { reply: string; n: number }[] {
  const by = new Map<string, number>();
  for (const r of replies) by.set(r, (by.get(r) ?? 0) + 1);
  return [...by].map(([reply, n]) => ({ reply, n })).sort((a, b) => b.n - a.n);
}

/** A key as it was read, for before and after. */
export interface KeyState {
  type: string;
  ttl: number;
  value: string;
  /** only its first part was read */
  part?: boolean;
}

/** What happened to a key, in a word; its TTL counting down is no change. */
export function keyChange(a: KeyState | null, b: KeyState | null): string {
  if (!a && !b) return 'not there';
  if (!a) return 'created';
  if (!b) return 'deleted';
  const parts = [];
  if (a.type !== b.type || a.value !== b.value) parts.push('changed');
  if (a.ttl < 0 !== b.ttl < 0) parts.push(b.ttl < 0 ? 'expiry removed' : 'expiry set');
  else if (b.ttl > a.ttl) parts.push('expiry renewed');
  return parts.join(', ') || (b.part ? 'no change in the part read' : 'no change');
}

export const LUA_EXAMPLES = [
  {
    name: 'Claim once',
    script: "-- the first caller gets 1, everyone after it 0\nif redis.call('SET', KEYS[1], ARGV[1], 'NX', 'EX', ARGV[2]) then\n  return 1\nend\nreturn 0",
    keys: 'test:claim:1',
    args: 'player-1\n60',
  },
  {
    name: 'Release my lock',
    script: "-- deletes the lock only when it is still mine\nif redis.call('GET', KEYS[1]) == ARGV[1] then\n  return redis.call('DEL', KEYS[1])\nend\nreturn 0",
    keys: 'test:lock:1',
    args: 'my-token',
  },
  {
    name: 'Take stock',
    script: "-- takes ARGV[1] only when enough is left; -1 when not\nlocal left = tonumber(redis.call('GET', KEYS[1]) or '0')\nlocal take = tonumber(ARGV[1])\nif left < take then return -1 end\nreturn redis.call('DECRBY', KEYS[1], take)",
    keys: 'test:stock:1',
    args: '1',
  },
  {
    name: 'Rate limit',
    script: "-- 1 while under the limit of ARGV[1] in ARGV[2] seconds, else 0\nlocal n = redis.call('INCR', KEYS[1])\nif n == 1 then redis.call('EXPIRE', KEYS[1], ARGV[2]) end\nreturn n <= tonumber(ARGV[1]) and 1 or 0",
    keys: 'test:rate:1',
    args: '5\n60',
  },
];
