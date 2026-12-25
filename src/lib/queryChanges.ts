/** What a query or command would change, for a second click before it runs. Each function
 *  returns a short description ("DELETE", "FLUSHALL"), or null when it only reads. They lean to
 *  asking: anything unrecognised or ambiguous asks too, and for SQL and MongoDB says that it could
 *  not tell (`sure: false`) rather than calling a typo a change.
 *
 *  Known gap: a SELECT that calls a function with side effects defined in the database itself
 *  (not one of the built-ins listed below) still reads as a read. Left so because only the
 *  database knows what its functions do; a read-only database user is the real guard. */

import mongoReads from './mongo-reads.json';

/** The databases that take SQL here; each reads quotes and comments its own way. */
type SqlDriver = 'postgres' | 'mysql' | 'clickhouse';

/** Whether the character before `i` continues a name: `a$$` and `note'` start no literal of their
 *  own there. */
const inName = (sql: string, i: number) => i > 0 && /[\w$\u0080-\uffff]/.test(sql[i - 1]);

/** One SQL text split into statements as `driver` splits it, each with its string literals blanked
 *  and its comments removed, so a word inside a string or a comment can neither hide a statement
 *  nor end one. What differs:
 *  - Postgres: `--` always starts a comment, comments nest, a backslash escapes only in `E'…'`,
 *    `$tag$…$tag$` is a string.
 *  - MySQL: `#` starts a comment, `--` only before a space, a backslash escapes in `'` and `"`,
 *    and `/*! … *\/` is code.
 *  - ClickHouse: `--`, `# ` and `#!` start comments, a backslash escapes in every quote,
 *    `$tag$…$tag$` is a string.
 *  `flip` reads the backslashes the other way, as a server set so would (MySQL's
 *  NO_BACKSLASH_ESCAPES, Postgres without standard_conforming_strings). `unsure` names what may
 *  make the split differ from the database's: an executable comment, a quote left open. */
function sqlStatements(sql: string, driver: SqlDriver, flip = false): { statements: string[]; unsure: string | null; backslash: boolean } {
  const statements: string[] = [];
  let cur = '';
  let unsure: string | null = null;
  let backslash = false;
  let i = 0;
  const n = sql.length;
  /** Go to the end of the line: Postgres ends a comment at a lone carriage return too. */
  const skipLine = () => {
    while (i < n && sql[i] !== '\n' && !(driver === 'postgres' && sql[i] === '\r')) i++;
  };
  while (i < n) {
    const c = sql[i];
    const next = sql[i + 1];
    if (c === "'" || c === '"' || (c === '`' && driver !== 'postgres')) {
      // a quoted string or name: a doubled quote stays inside, and so does an escaped one
      const e = driver === 'postgres' && c === "'" && /e/i.test(sql[i - 1] ?? '') && !inName(sql, i - 1);
      const escapes = e || (driver === 'postgres' ? c === "'" && flip : driver === 'mysql' ? c !== '`' && !flip : !flip);
      let j = i + 1;
      while (j < n) {
        if (sql[j] === '\\') backslash = true;
        if (sql[j] === '\\' && escapes) j += 2;
        else if (sql[j] === c && sql[j + 1] === c) j += 2;
        else if (sql[j] === c) break;
        else j++;
      }
      if (j >= n) unsure ??= 'a quote left open';
      cur += c === "'" ? "''" : `${c}x${c}`;
      i = j + 1;
    } else if (c === '$' && driver !== 'mysql' && !inName(sql, i)) {
      // a dollar-quoted string: $$…$$ or $tag$…$tag$ (a tag starts with no digit: $1 is a parameter)
      const tag = sql.slice(i).match(/^\$(?:[A-Za-z_\u0080-\uffff][\w\u0080-\uffff]*)?\$/)?.[0];
      if (tag) {
        const end = sql.indexOf(tag, i + tag.length);
        if (end < 0) unsure ??= 'a quote left open';
        cur += "''";
        i = end < 0 ? n : end + tag.length;
      } else {
        cur += c;
        i++;
      }
    } else if (
      (c === '-' && next === '-' && (driver !== 'mysql' || i + 2 >= n || /[\x00-\x20\x7f]/.test(sql[i + 2]))) ||
      (c === '#' && (driver === 'mysql' || (driver === 'clickhouse' && (next === ' ' || next === '!'))))
    ) {
      cur += ' ';
      skipLine();
    } else if (c === '/' && next === '*') {
      if (driver === 'mysql' && /^M?!/.test(sql.slice(i + 2, i + 4))) unsure ??= 'an executable comment';
      let depth = 1;
      i += 2;
      while (i < n && depth) {
        if (sql[i] === '*' && sql[i + 1] === '/') {
          depth--;
          i += 2;
        } else if (driver === 'postgres' && sql[i] === '/' && sql[i + 1] === '*') {
          depth++;
          i += 2;
        } else i++;
      }
      if (depth) unsure ??= 'a comment left open';
      cur += ' ';
    } else if (c === ';') {
      statements.push(cur);
      cur = '';
      i++;
    } else {
      cur += c;
      i++;
    }
  }
  statements.push(cur);
  return { statements: statements.map((s) => s.trim()).filter(Boolean), unsure, backslash };
}

const SQL_READS = new Set(['select', 'show', 'explain', 'describe', 'desc', 'values', 'table']);
const SQL_WRITE_WORDS = new Set(['insert', 'update', 'delete', 'merge', 'upsert', 'drop', 'truncate', 'alter', 'create', 'grant', 'revoke', 'replace', 'copy', 'call', 'do', 'lock', 'vacuum', 'reindex', 'cluster', 'refresh', 'set', 'reset', 'load']);

/** Whether a read statement (strings blanked, comments gone) holds a write where a statement
 *  goes: at the start of a bracket (`WITH d AS (DELETE …)`) or after one (`WITH … ) INSERT`), not
 *  as a function (`replace(…)`) or a column (`SELECT copy, do FROM t`). `INTO` anywhere is
 *  `SELECT … INTO` a table or a file. */
function writesAsStatement(text: string): boolean {
  const toks = text.toLowerCase().match(/[a-z_][a-z0-9_$]*|[()]|[^\s\w]/g) ?? [];
  return toks.some((t, i) => {
    if (t === 'into') return true;
    if (!SQL_WRITE_WORDS.has(t) || toks[i + 1] === '(') return false;
    const prev = toks[i - 1];
    return prev === '(' || prev === ')';
  });
}

/** Locking reads, and built-in functions that change state, called from a SELECT. */
const SQL_SIDE_EFFECTS = /\bfor\s+(update|share|no\s+key\s+update|key\s+share)\b|\block\s+in\s+share\s+mode\b|\b(nextval|setval|pg_terminate_backend|pg_cancel_backend|pg_reload_conf|pg_rotate_logfile|set_config|dblink_exec|dblink|lo_unlink|lo_import|lo_export|pg_advisory_lock|pg_advisory_xact_lock|pg_file_write|get_lock|load_file)\s*\(/i;
/** Built-ins that hold the server rather than change it: asked about as not known to be a read. */
const SQL_STALLS = /\b(sleep|pg_sleep|pg_sleep_for|pg_sleep_until|benchmark)\s*\(/i;

/** Verbs that write, beyond the words that write inside a statement: transaction control and
 *  maintenance. Any other verb is unknown (a typo, a dialect's own) and is asked about as such. */
const SQL_WRITE_VERBS = new Set([...SQL_WRITE_WORDS, 'begin', 'start', 'commit', 'rollback', 'savepoint', 'release', 'analyze', 'analyse', 'optimize', 'rename', 'comment', 'prepare', 'execute', 'deallocate', 'handler', 'kill', 'flush', 'purge', 'install', 'uninstall', 'attach', 'detach', 'system', 'use', 'listen', 'notify', 'discard', 'security', 'import', 'export']);

/** What a query changes: `what` names it; `sure` is false when it could not be told that it only
 *  reads (an unknown first word, a stalling call, an executable comment), which is not the same
 *  as knowing that it writes. */
export interface Change {
  what: string;
  sure: boolean;
}

/** One statement's change, or null for a plain read. */
function statementChange(text: string): Change | null {
  const verb = (text.match(/^\(*\s*([a-z]+)/i)?.[1] ?? '').toLowerCase();
  // EXPLAIN ANALYZE (or ANALYSE) runs the statement it explains.
  if (verb === 'explain' && /\banaly[sz]e\b/i.test(text)) return { what: 'EXPLAIN ANALYZE (runs it)', sure: true };
  if (verb === 'show' || verb === 'describe' || verb === 'desc') return null;
  if (verb === 'with' || SQL_READS.has(verb)) {
    if (SQL_SIDE_EFFECTS.test(text)) return { what: `${verb.toUpperCase()} … (locks or changes state)`, sure: true };
    if (writesAsStatement(text)) return { what: `${verb.toUpperCase()} … (writes)`, sure: true };
    const stall = text.match(SQL_STALLS)?.[1];
    if (stall) return { what: `${verb.toUpperCase()} … ${stall.toLowerCase()}()`, sure: false };
    return null;
  }
  if (!verb) return { what: 'this statement', sure: false };
  return { what: SQL_WRITE_VERBS.has(verb) ? verb.toUpperCase() : `"${text.match(/^\(*\s*([a-z]+)/i)![1]}"`, sure: SQL_WRITE_VERBS.has(verb) };
}

/** What the statements of one text change together, or null when every one only reads. */
function statementsChange(statements: string[]): Change | null {
  const each = statements.map(statementChange);
  if (statements.length === 1) return each[0];
  const changes = each.filter((c): c is Change => !!c);
  if (!changes.length) return null;
  return { what: `${statements.length} statements`, sure: changes.some((c) => c.sure) };
}

/** A SQL statement (or several) that may write on `driver`, or null when every statement only
 *  reads. A text the database may split another way than here is asked about too. */
export function sqlChange(sql: string, driver: SqlDriver): Change | null {
  const { statements, unsure, backslash } = sqlStatements(sql, driver);
  const change = statementsChange(statements);
  if (change) return change;
  if (unsure) return { what: unsure, sure: false };
  // a backslash in a string: a server set to read it the other way could end the string elsewhere
  if (backslash && statementsChange(sqlStatements(sql, driver, true).statements)) return { what: 'a backslash in a string', sure: false };
  return null;
}

/** The commands that only read: one list with the server's, which runs the assistant's reads. */
const MONGO_READ_COMMANDS = new Set<string>(mongoReads.commands);

/** Whether `v` holds `$out` or `$merge` at any depth: a stage that writes, wherever it sits. */
function mongoWrites(v: unknown): boolean {
  if (Array.isArray(v)) return v.some(mongoWrites);
  if (v && typeof v === 'object') return Object.entries(v).some(([k, x]) => k === '$out' || k === '$merge' || mongoWrites(x));
  return false;
}

/** MongoDB commands known to write; any other command that is not a known read is asked about as
 *  one that could not be told to be a read. */
const MONGO_WRITE_COMMANDS = new Set(['insert', 'update', 'delete', 'findandmodify', 'drop', 'dropdatabase', 'create', 'createindexes', 'dropindexes', 'renamecollection', 'collmod', 'createuser', 'dropuser', 'updateuser', 'grantrolestouser', 'revokerolesfromuser', 'shutdown', 'killop', 'compact', 'reindex', 'convertToCapped'.toLowerCase(), 'clonecollectionascapped', 'bulkwrite']);

/** A Mongo query (the panel's JSON form) that may write, or null for a read. */
export function mongoChange(query: string): Change | null {
  let q: unknown;
  try {
    q = JSON.parse(query);
  } catch {
    return null; // not run anyway: the panel reports the JSON error
  }
  if (!q || typeof q !== 'object') return null;
  const o = q as Record<string, unknown>;
  if (o.command && typeof o.command === 'object') {
    const name = Object.keys(o.command as object)[0] ?? '';
    if (!MONGO_READ_COMMANDS.has(name.toLowerCase())) return { what: `command ${name}`, sure: MONGO_WRITE_COMMANDS.has(name.toLowerCase()) };
    return mongoWrites(o.command) ? { what: `command ${name} with $out/$merge`, sure: true } : null;
  }
  if (Array.isArray(o.pipeline) && mongoWrites(o.pipeline)) return { what: 'aggregate with $out/$merge', sure: true };
  return null;
}

/** Redis commands that empty, delete, take out, run scripts, block or reconfigure: confirmed even
 *  though ordinary writes (SET, HSET, INCR…) are not, so the Commands tab stays quick for everyday
 *  use. */
const REDIS_DANGEROUS = new Set([
  // empty or delete
  'flushall', 'flushdb', 'del', 'unlink', 'getdel', 'hdel', 'srem', 'zrem', 'zremrangebyscore',
  'zremrangebyrank', 'zremrangebylex', 'lrem', 'ltrim', 'xdel', 'xtrim', 'rename', 'renamenx',
  'move', 'swapdb', 'restore', 'copy', 'migrate', 'expireat', 'pexpireat', 'hgetdel',
  // take elements out (a pop removes what it returns), or set an expiry while reading
  'lpop', 'rpop', 'spop', 'zpopmin', 'zpopmax', 'lmpop', 'zmpop', 'getex', 'hgetex',
  // run code
  'eval', 'evalsha', 'eval_ro', 'evalsha_ro', 'fcall', 'fcall_ro', 'script', 'function',
  // block or stream forever
  'keys', 'monitor', 'subscribe', 'psubscribe', 'ssubscribe', 'blpop', 'brpop', 'blmove',
  'brpoplpush', 'bzpopmin', 'bzpopmax', 'blmpop', 'bzmpop', 'wait', 'waitaof',
  // the server itself
  'config', 'shutdown', 'debug', 'replicaof', 'slaveof', 'cluster', 'acl', 'client', 'failover',
  'save', 'bgsave', 'bgrewriteaof', 'module', 'memory', 'slowlog', 'latency',
]);

/** Whether one argv is dangerous: in the list, an EXPIRE that deletes now, or a SORT that
 *  stores its result over a key. */
function redisArgvDanger(argv: string[]): string | null {
  const cmd = (argv[0] ?? '').toLowerCase();
  if (REDIS_DANGEROUS.has(cmd)) return cmd;
  if ((cmd === 'expire' || cmd === 'pexpire') && !(Number(argv[2]) > 0)) return `${cmd} ≤ 0`;
  if ((cmd === 'sort' || cmd === 'sort_ro') && argv.some((a) => a.toLowerCase() === 'store')) return 'sort … store';
  // a consumer group or consumer removed, with what it had pending
  const sub = (argv[1] ?? '').toLowerCase();
  if (cmd === 'xgroup' && (sub === 'destroy' || sub === 'delconsumer')) return `xgroup ${sub}`;
  return null;
}

/** The dangerous commands among `argvs` (one argv per line), or null when there are none. */
export function redisChange(argvs: string[][]): string | null {
  const hits = [...new Set(argvs.map(redisArgvDanger).filter((c): c is string => !!c))];
  return hits.length ? hits.map((c) => c.toUpperCase()).join(', ') : null;
}

/** Whether a batch switches database (`SELECT n`), so the URL no longer says which one a later
 *  command hits. */
export function redisSwitchesDb(argvs: string[][]): boolean {
  return argvs.some((a) => (a[0] ?? '').toLowerCase() === 'select');
}

/** Where a connection URL points, without its password: host, port and database. */
export function targetOf(url: string): string {
  try {
    const u = new URL(url.trim());
    const db = u.pathname && u.pathname !== '/' ? u.pathname : '';
    return `${u.hostname}${u.port ? `:${u.port}` : ''}${db}` || url.trim();
  } catch {
    // not a URL: a libpq `key=value` string shows its host and database only, never the rest
    const t = url.trim();
    const kv = (k: string) => t.match(new RegExp(`(?:^|\\s)${k}\\s*=\\s*('[^']*'|\\S+)`, 'i'))?.[1]?.replace(/^'|'$/g, '');
    if (/^\s*\w+\s*=/.test(t)) {
      const host = kv('host') ?? kv('hostaddr') ?? 'localhost';
      const port = kv('port');
      const db = kv('dbname');
      return `${host}${port ? `:${port}` : ''}${db ? `/${db}` : ''}`;
    }
    return t.replace(/\/\/[^@/]*@/, '//');
  }
}
