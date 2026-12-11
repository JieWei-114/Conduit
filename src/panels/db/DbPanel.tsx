import { memo, useCallback, useMemo, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { useArmedConfirm } from '../../hooks/useArmedConfirm';
import { mongoChange, sqlChange, targetOf } from '../../lib/queryChanges';
import { SaveAs } from '../../components/SaveAs';
import { rowKeyDown, rowTabIndex } from '../../lib/rowNav';
import { useDialog } from '../../hooks/useDialog';
import { AiReadToggle, Empty, LongField, PanelHead, ReqTabs, SavedStart, Section, usePersist } from '../../components/ui';
import { EXAMPLES } from '../../lib/examples';
import { CopyButton, OutcomeView, type Outcome } from '../../components/AttemptLog';
import { downloadJson, downloadText } from '../../lib/share';
import { formatJson } from '../../lib/json';
import type { AttemptError, AttemptLog } from '../../lib/types';
import { forAi, reportAiResult, useAiHeld, useAiPrepare, type AiTag } from '../../ai/assistant';
import { AiNote } from '../../ai/AiNote';

const LS_FORM = 'conduit.db.form.v1';
/** What the assistant is told when the user ran a query of their own in place of its own. */
const REPLACED_BY_USER = { opened: false, error: 'the user ran a different query in its place; nothing of it is sent to you' };
const LS_TABS = 'conduit.db.tabs.v1';
const LS_CONNS = 'conduit.db.conns.v1';
const LS_HISTORY = 'conduit.db.history.v1';
const HISTORY_MAX = 40;

type Driver = 'postgres' | 'mysql' | 'mongodb' | 'clickhouse';

interface DbForm {
  driver: Driver;
  url: string;
  query: string;
}
interface SavedConn {
  name: string;
  driver: Driver;
  url: string;
  /** the AI assistant may run read-only queries through it */
  aiRead?: boolean;
}
interface HistItem {
  at: string;
  driver: Driver;
  query: string;
  ok: boolean;
  rowCount?: number;
  affected?: number | null;
  durationMs?: number;
  error?: string;
}

const PLACEHOLDER_URL: Record<Driver, string> = {
  postgres: 'postgres://user:pass@localhost:5432/mydb',
  mysql: 'mysql://user:pass@localhost:3306/mydb',
  mongodb: 'mongodb://user:pass@localhost:27017/mydb',
  clickhouse: 'http://user:pass@localhost:8123/mydb',
};
const PLACEHOLDER_QUERY: Record<Driver, string> = {
  postgres: 'SELECT * FROM users LIMIT 20',
  mysql: 'SELECT * FROM users LIMIT 20',
  mongodb: '{"collection":"users","filter":{},"limit":20}',
  clickhouse: 'SELECT * FROM events LIMIT 20',
};

const DEFAULTS: DbForm = { driver: 'postgres', url: '', query: '' };

interface DbRes {
  ok: boolean;
  /** column names in SELECT order */
  columns?: string[];
  rows?: Record<string, unknown>[];
  /** rows sent back (at most ROWS_CAP), on every driver */
  rowCount?: number;
  /** how many rows the result had in all, when the server said so and more than were sent */
  totalRows?: number | null;
  /** rows an INSERT / UPDATE / DELETE touched; set instead of rows */
  affected?: number | null;
  truncated?: boolean;
  /** how it ran, worth knowing ("no database in the URL: using test", a script's last result) */
  note?: string | null;
  /** Cancel stopped it */
  cancelled?: boolean;
  durationMs?: number;
  error?: string;
  detail?: AttemptError;
  log?: AttemptLog;
  /** values to mask in a copied log: the connection's password */
  secrets?: string[];
}

/** A listed table: its name as shown, and as SQL names it (quoted for the driver). */
interface TableItem {
  name: string;
  ref: string;
}

/** A table's columns, as the server lists them. */
interface Column {
  name: string;
  type: string;
  nullable: boolean;
  default?: string | null;
  key?: string | null;
}

/** The last List tables / collections call of a tab, shown in the schema browser. */
interface SchemaOutcome {
  o: Outcome;
  secrets: string[];
}

/** Rows the server hands back per query (and so the most a CSV export can hold). */
const ROWS_CAP = 500;
/** How long the server lets one query run before it stops it. */
const QUERY_LIMIT_S = 60;
const RUN_KEY = navigator.platform.includes('Mac') ? '⌘↵' : 'Ctrl↵';
/** Ids for runs, so Cancel names the one to stop. */
let runSeq = 0;

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`;

/** What a query came to, in one line: "20 rows", "First 500 of 1234 rows", "3 rows affected". */
function resultText(r: DbRes): string {
  if (r.affected != null) return `${plural(r.affected, 'row')} affected`;
  const n = r.rowCount ?? r.rows?.length ?? 0;
  if (!r.truncated) return plural(n, 'row');
  return r.totalRows != null ? `First ${n} of ${r.totalRows} rows` : `First ${n} rows, more not fetched`;
}

function resOutcome(r: DbRes): Outcome {
  return r.ok
    ? { ok: true, text: resultText(r), ms: r.durationMs, log: r.log }
    : { ok: false, text: r.error, detail: r.detail, ms: r.durationMs, log: r.log };
}

function maskDbPassword(url: string): string {
  return url
    .replace(/^([a-z][a-z0-9+.-]*:\/\/[^:/?#@\s]*):([^@\s]+)@/i, '$1:••••@')
    .replace(/(\bpassword\s*=\s*)('(?:[^'\\]|\\.)*'|[^\s&;]+)/gi, '$1••••');
}

/** The password in a connection URL or a `key=value` connection string, to mask in copied logs. */
function urlSecrets(raw: string): string[] {
  const out: string[] = [];
  try {
    const u = new URL(raw.trim());
    if (u.password) {
      out.push(u.password);
      try {
        const dec = decodeURIComponent(u.password);
        if (dec !== u.password) out.push(dec);
      } catch {
        /* not percent-encoded */
      }
    }
  } catch {
    const m = /(?:^|\s)password=(\S+)/i.exec(raw);
    if (m) out.push(m[1]);
  }
  return out;
}

function loadJson<T>(key: string, fallback: T): T {
  try {
    return JSON.parse(localStorage.getItem(key) ?? 'null') ?? fallback;
  } catch {
    return fallback;
  }
}

// Chrome-style query tabs — each tab is an independent connection + query;
// saved connections and query history are shared.
interface DbTab {
  id: number;
  form: DbForm;
  /** the saved connection this tab was opened on, while its URL still matches */
  picked?: string;
  /** a query the AI assistant prepared, on the saved connection `conn`; it sees the rows only while
   *  that connection is AI can read and the tab still runs on it, else only how it went. `query` is
   *  the text it prepared: a different query the user runs is not reported as its own */
  ai?: AiTag & { conn: string; query: string };
}
function loadTabs(): { tabs: DbTab[]; activeId: number } {
  try {
    const raw = JSON.parse(localStorage.getItem(LS_TABS) ?? 'null');
    if (raw && Array.isArray(raw.tabs) && raw.tabs.length) {
      const tabs: DbTab[] = raw.tabs.map((t: any, i: number) => ({
        id: t.id ?? i + 1,
        form: { ...DEFAULTS, ...(t.form ?? {}) },
        ...(typeof t.picked === 'string' ? { picked: t.picked } : {}),
      }));
      const activeId = tabs.some((t) => t.id === raw.activeId) ? raw.activeId : tabs[0].id;
      return { tabs, activeId };
    }
  } catch {
    /* fall through */
  }
  const old = loadJson<Partial<DbForm>>(LS_FORM, {});
  return { tabs: [{ id: 1, form: { ...DEFAULTS, ...old } }], activeId: 1 };
}

/** click a table name → a sensible default query for the driver, the name quoted as SQL needs */
function queryForTable(driver: Driver, t: TableItem): string {
  if (driver === 'mongodb') return JSON.stringify({ collection: t.name, filter: {}, limit: 20 });
  return `SELECT * FROM ${t.ref} LIMIT 50`;
}

function toCsv(rows: Record<string, unknown>[], cols: string[]): string {
  const esc = (v: unknown) => {
    const s = v == null ? '' : typeof v === 'object' ? JSON.stringify(v) : String(v);
    return /[",\r\n]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
  };
  return [cols.map(esc).join(','), ...rows.map((r) => cols.map((c) => esc(r[c])).join(','))].join('\n');
}

export default function DbPanel() {
  const init = useRef<{ tabs: DbTab[]; activeId: number } | null>(null);
  if (!init.current) init.current = loadTabs();
  const [tabs, setTabs] = useState<DbTab[]>(init.current.tabs);
  const [activeId, setActiveId] = useState<number>(init.current.activeId);
  const active = tabs.find((t) => t.id === activeId) ?? tabs[0];
  const form = active.form;
  const setForm = (u: DbForm | ((f: DbForm) => DbForm)) =>
    setTabs((ts) =>
      ts.map((t) => (t.id === active.id ? { ...t, form: typeof u === 'function' ? (u as (f: DbForm) => DbForm)(t.form) : u } : t)),
    );

  const [conns, setConns] = useState<SavedConn[]>(() => loadJson(LS_CONNS, []));
  // the saved connection this tab runs on: the one it was opened on while the URL is still that
  // one's, else one saved with this URL; each tab its own
  const picked =
    (active.picked && conns.some((c) => c.name === active.picked && c.driver === form.driver && c.url === form.url.trim()) && active.picked) ||
    conns.find((c) => c.driver === form.driver && c.url === form.url.trim())?.name ||
    '';
  const setPicked = (name: string) => setTabs((ts) => ts.map((t) => (t.id === active.id ? { ...t, picked: name || undefined } : t)));
  const connDelete = useArmedConfirm();
  const [tableFilter, setTableFilter] = useState('');
  const [hist, setHist] = useState<HistItem[]>(() => loadJson(LS_HISTORY, []));
  const [view, setView] = useState<'table' | 'json'>('table');
  const [expanded, setExpanded] = useState<{ v: string } | null>(null);
  const closeExpanded = useCallback(() => setExpanded(null), []);
  const dialogRef = useDialog(expanded !== null, closeExpanded);
  // per-tab result / busy / schema list
  const [resMap, setResMap] = useState<Record<number, DbRes | null>>({});
  const [busyMap, setBusyMap] = useState<Record<number, boolean>>({});
  const [tablesMap, setTablesMap] = useState<Record<number, TableItem[]>>({});
  // a table's columns, opened from the schema list: per tab, by table name
  const [colsMap, setColsMap] = useState<Record<number, Record<string, { busy?: boolean; cols?: Column[]; o?: Outcome }>>>({});
  const [schemaMap, setSchemaMap] = useState<Record<number, SchemaOutcome | null>>({});
  const [listingMap, setListingMap] = useState<Record<number, boolean>>({});
  const res = resMap[activeId] ?? null;
  const busy = !!busyMap[activeId];
  const tables = tablesMap[activeId] ?? [];
  const schema = schemaMap[activeId] ?? null;
  const listing = !!listingMap[activeId];
  const setTables = (t: TableItem[]) => {
    setTablesMap((m) => ({ ...m, [activeId]: t }));
    setSchemaMap((m) => ({ ...m, [activeId]: null }));
    setColsMap((m) => ({ ...m, [activeId]: {} }));
  };
  const openCols = colsMap[activeId] ?? {};

  const set = <K extends keyof DbForm>(k: K, v: DbForm[K]) => setForm((f) => ({ ...f, [k]: v }));

  const persisted = useMemo(() => ({ tabs, activeId }), [tabs, activeId]);
  usePersist(LS_TABS, persisted, () => JSON.stringify({ tabs, activeId }));
  const openCell = useCallback((v: string) => setExpanded({ v }), []);

  // ── tab operations ──────────────────────────────────────────────────────────
  const tabLabel = (t: DbTab) => {
    const q = t.form.query.replace(/\s+/g, ' ').trim();
    return q ? q.slice(0, 22) : t.form.driver;
  };
  const addTab = () => {
    const id = Math.max(0, ...tabs.map((t) => t.id)) + 1;
    // clone current connection so a new tab is ready to query the same DB
    setTabs((ts) => [...ts, { id, form: { ...DEFAULTS, driver: form.driver, url: form.url } }]);
    setActiveId(id);
  };
  const closeTab = (id: number) => {
    if (tabs.length === 1) return;
    const idx = tabs.findIndex((t) => t.id === id);
    const next = tabs.filter((t) => t.id !== id);
    setTabs(next);
    setResMap((m) => { const c = { ...m }; delete c[id]; return c; });
    setBusyMap((m) => { const c = { ...m }; delete c[id]; return c; });
    setTablesMap((m) => { const c = { ...m }; delete c[id]; return c; });
    setSchemaMap((m) => { const c = { ...m }; delete c[id]; return c; });
    setListingMap((m) => { const c = { ...m }; delete c[id]; return c; });
    setColsMap((m) => { const c = { ...m }; delete c[id]; return c; });
    if (id === activeId) setActiveId(next[Math.max(0, idx - 1)].id);
  };

  const persistConns = (next: SavedConn[]) => {
    setConns(next);
    localStorage.setItem(LS_CONNS, JSON.stringify(next));
  };

  const [flashMsg, flash] = useFlash();
  const [urlFocus, setUrlFocus] = useState(false);
  const driverHist = hist.filter((h) => (h.driver ?? 'postgres') === form.driver);

  const loadTables = async () => {
    if (!form.url.trim() || listingMap[active.id]) return; // no double submit
    const tid = active.id; // pin — schema must land on the tab it was requested from
    const secrets = urlSecrets(form.url);
    const noun = form.driver === 'mongodb' ? 'collection' : 'table';
    setListingMap((m) => ({ ...m, [tid]: true }));
    // the outcome stays beside the schema browser, so it never replaces a query result
    let o: Outcome;
    try {
      const r = await fetch('/api/db/schema', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ driver: form.driver, url: form.url }),
      }).then((x) => x.json());
      if (r.ok) {
        const refs: string[] = r.refs ?? r.tables;
        setTablesMap((m) => ({ ...m, [tid]: (r.tables as string[]).map((name, i) => ({ name, ref: refs[i] ?? name })) }));
        setColsMap((m) => ({ ...m, [tid]: {} }));
        o = { ok: true, text: plural(r.tables.length, noun), ms: r.durationMs, log: r.log };
      } else {
        o = { ok: false, text: r.error, detail: r.detail, ms: r.durationMs, log: r.log };
      }
    } catch (e) {
      o = { ok: false, text: String(e) };
    }
    setSchemaMap((m) => ({ ...m, [tid]: { o, secrets } }));
    setListingMap((m) => ({ ...m, [tid]: false }));
  };

  // a table's columns, shown under it; a second click closes them
  const toggleCols = async (t: TableItem) => {
    const tid = active.id;
    if (openCols[t.name] && !openCols[t.name].busy) {
      setColsMap((m) => { const c = { ...(m[tid] ?? {}) }; delete c[t.name]; return { ...m, [tid]: c }; });
      return;
    }
    const put = (v: { busy?: boolean; cols?: Column[]; o?: Outcome }) => setColsMap((m) => ({ ...m, [tid]: { ...(m[tid] ?? {}), [t.name]: v } }));
    put({ busy: true });
    try {
      const r = await fetch('/api/db/columns', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ driver: form.driver, url: form.url, table: t.name }),
      }).then((x) => x.json());
      put(r.ok ? { cols: r.columns } : { o: { ok: false, text: r.error, detail: r.detail, ms: r.durationMs, log: r.log } });
    } catch (e) {
      put({ o: { ok: false, text: String(e) } });
    }
  };

  // the id of each tab's running query, for Cancel
  const runIds = useRef<Record<number, string>>({});
  const [cancelling, setCancelling] = useState<Record<number, boolean>>({});
  // A query that changes data runs on a second click, which names the change and the server.
  const runConfirm = useArmedConfirm();
  const change = form.driver === 'mongodb' ? mongoChange(form.query) : sqlChange(form.query);
  // The confirmation is for this query on this server: editing either asks again.
  const runKey = `${active.id}\n${form.url}\n${form.query}`;
  useAiHeld(
    'db',
    tabs.map((t) => t.ai),
    (id) => setTabs((ts) => ts.map((t) => (t.ai?.id === id ? { ...t, ai: undefined } : t))),
    (id) => {
      const t = tabs.find((x) => x.ai?.id === id);
      if (t) setActiveId(t.id);
    },
  );
  // the tabs and connections as they are now: a query's answer arrives after renders in which the
  // user may have taken AI read off, or pointed the tab elsewhere
  const now = useRef({ tabs, conns });
  now.current = { tabs, conns };
  // whether the assistant sees what a tab's query returns: its saved connection, as the tab runs it now
  const aiReads = (t: DbTab) => !!t.ai && now.current.conns.some((c) => c.name === t.ai!.conn && c.aiRead && c.driver === t.form.driver && c.url === t.form.url);
  const runChecked = () => {
    if (!form.url.trim() || !form.query.trim()) return;
    if (change && !runConfirm.isArmed(runKey)) return runConfirm.arm(runKey);
    runConfirm.disarm();
    run();
  };
  // a query the assistant prepares opens in a tab of its own, on its saved connection
  useAiPrepare('db', (tag, d: { connection: string; query: string }) => {
    const c = conns.find((x) => x.name === d.connection);
    if (!c) return reportAiResult(tag, { opened: false, error: `no saved connection named ${d.connection} in this window` });
    const id = Math.max(0, ...tabs.map((t) => t.id)) + 1;
    setTabs((ts) => [...ts, { id, form: { ...active.form, driver: c.driver, url: c.url, query: d.query }, picked: c.name, ai: { ...tag, conn: c.name, query: d.query } }]);
    setActiveId(id);
    setTablesMap((m) => ({ ...m, [id]: [] }));
  });

  const run = async (q = form.query) => {
    if (!form.url.trim() || !q.trim() || busyMap[active.id]) return; // no-op while a query runs
    const tid = active.id; // pin the originating tab
    const driver = form.driver;
    setBusyMap((m) => ({ ...m, [tid]: true }));
    let r: DbRes;
    // Cancel names this id; the server stops the statement and this request answers at once
    const id = `${Date.now().toString(36)}-${++runSeq}`;
    runIds.current[tid] = id;
    try {
      r = await fetch('/api/db/query', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ ...form, query: q, id }),
      }).then((x) => x.json());
    } catch (e) {
      r = { ok: false, error: String(e) };
    }
    delete runIds.current[tid];
    setCancelling((m) => ({ ...m, [tid]: false }));
    r.secrets = urlSecrets(form.url);
    setResMap((m) => ({ ...m, [tid]: r }));
    // the assistant's query, reported once: the rows (and the count, the error) only while the tab
    // runs on a connection it may read, since an error or a count can carry data out as well
    const tab = now.current.tabs.find((t) => t.id === tid);
    const tag = tab?.ai;
    if (tag) {
      // only the query it prepared is its own: another the user ran instead (a table clicked, the
      // text edited) says nothing about it, rows or count
      if (q.trim() !== tag.query.trim()) reportAiResult(tag, REPLACED_BY_USER);
      else if (!aiReads(tab)) reportAiResult(tag, { ok: !!r.ok, read: false });
      else if (!r.ok) reportAiResult(tag, { ok: false, error: r.error, durationMs: r.durationMs, cancelled: r.cancelled || undefined });
      else {
        // at most 100 rows, as arrays under the columns, and no more than the assistant is sent of anything
        const columns = r.columns?.length ? r.columns : [...new Set((r.rows ?? []).flatMap((x) => Object.keys(x)))];
        const rows = (r.rows ?? []).slice(0, 100).map((x) => columns.map((c) => x[c] ?? null));
        const fits = !forAi(JSON.stringify(rows)).cut;
        reportAiResult(tag, { ok: true, rowCount: r.rowCount, affected: r.affected, durationMs: r.durationMs, columns, rows: fits ? rows : [], cut: !fits || (r.rows?.length ?? 0) > 100 });
      }
      setTabs((ts) => ts.map((t) => (t.id === tid ? { ...t, ai: undefined } : t)));
    }
    const item: HistItem = {
      at: new Date().toISOString(),
      driver,
      query: q,
      ok: !!r.ok,
      rowCount: r.rowCount,
      affected: r.affected,
      durationMs: r.durationMs,
      error: r.ok ? undefined : r.error,
    };
    setHist((h) => {
      const next = [item, ...h].slice(0, HISTORY_MAX);
      localStorage.setItem(LS_HISTORY, JSON.stringify(next));
      return next;
    });
    setBusyMap((m) => ({ ...m, [tid]: false }));
  };

  // the server's column list keeps SELECT order (object keys would put numeric names first)
  const cols = useMemo(
    () =>
      res?.ok
        ? res.columns?.length
          ? res.columns
          : [...new Set((res.rows ?? []).flatMap((r) => Object.keys(r)))]
        : [],
    [res],
  );

  const exportRows = (fmt: 'csv' | 'json') => {
    if (!res?.ok || !res.rows) return;
    if (fmt === 'csv') downloadText('db', 'rows', 'csv', toCsv(res.rows, cols), 'text/csv');
    else downloadJson('db', 'rows', res.rows);
    if (res.truncated) flash(`The file holds the first ${res.rows.length} rows only (results are capped at ${ROWS_CAP})`);
  };
  const outcome: Outcome | null = busy ? { ok: true, busy: true, text: 'Running query…' } : res ? resOutcome(res) : null;

  const listLabel = form.driver === 'mongodb' ? 'List collections' : 'List tables';
  const shownTables = tableFilter
    ? tables.filter((t) => t.name.toLowerCase().includes(tableFilter.toLowerCase()))
    : tables;
  const cancelRun = async () => {
    const tid = active.id;
    const id = runIds.current[tid];
    if (!id) return;
    setCancelling((m) => ({ ...m, [tid]: true }));
    // the query's own request answers once the server has stopped it
    await fetch('/api/db/cancel', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ id }) }).catch(() => {});
  };

  const loadExample = (ex: typeof EXAMPLES.db) => {
    const fields = { driver: ex.driver, url: ex.url, query: ex.query };
    if (!form.url.trim() && !form.query.trim()) {
      setForm((f) => ({ ...f, ...fields }));
      setTables([]);
      return;
    }
    const id = Math.max(0, ...tabs.map((t) => t.id)) + 1;
    setTabs((ts) => [...ts, { id, form: { ...DEFAULTS, ...fields } }]);
    setActiveId(id);
  };

  return (
    <div className="grpc-wrap">
      <ReqTabs
        tabs={tabs}
        activeId={activeId}
        ariaLabel="Query tabs"
        label={tabLabel}
        title={(t) => t.form.query || t.form.url || 'New query'}
        state={(t) => (busyMap[t.id] ? 'busy' : undefined)}
        onSelect={setActiveId}
        onClose={closeTab}
        onAdd={addTab}
        addTitle="New tab with the same connection"
      />

      <div className="layout">
        <div className="left">
          <PanelHead
            title="Database"
            badge="postgres · mysql · mongodb · clickhouse"
            tagline="Connect with a URL, browse tables, run a query and export the rows."
          />
          {active.ai && (
            <AiNote tag={active.ai}>
              Check the query, then Run; the assistant reads{' '}
              {aiReads(active)
                ? `the rows (${active.ai.conn} is AI can read)`
                : active.form.url === conns.find((c) => c.name === active.ai!.conn)?.url
                  ? `only whether it worked (${active.ai.conn} is not AI can read)`
                  : `only whether it worked (this tab no longer runs on ${active.ai.conn})`}
              .
            </AiNote>
          )}

          <div className="saved-bar">
            <select
              value={picked}
              aria-label="Saved connections"
              onChange={(e) => {
                setPicked(e.target.value);
                const c = conns.find((x) => x.name === e.target.value);
                if (c) setForm((f) => ({ ...f, driver: c.driver, url: c.url }));
                setTables([]);
              }}
            >
              <option value="">{conns.length ? 'Open a saved connection…' : 'No saved connections yet'}</option>
              {conns.map((c) => (
                <option key={c.name} value={c.name}>
                  {c.name}
                  {c.aiRead ? ' (AI can read)' : ''}
                </option>
              ))}
            </select>
            <SaveAs
              canSave={() => (form.url.trim() ? null : 'Enter a connection URL first')}
              onSave={(name) => {
                // saving again under the same name keeps whether the assistant may read through it,
                // as long as it still points at the same place; another target starts unticked
                const old = conns.find((c) => c.name === name);
                const aiRead = old?.driver === form.driver && old.url === form.url.trim() ? old.aiRead : undefined;
                persistConns([...conns.filter((c) => c.name !== name), { name, driver: form.driver, url: form.url.trim(), aiRead }]);
                setPicked(name);
                return `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            <button
              className={`btn-secondary btn-danger ${connDelete.showsArmed(picked) ? 'btn-on' : ''}`}
              title={picked ? `Delete the saved connection ${picked} (and whether the assistant may read through it)` : 'Open a saved connection to delete it'}
              disabled={!picked}
              onClick={() => {
                if (!connDelete.isArmed(picked)) return connDelete.arm(picked);
                connDelete.disarm();
                persistConns(conns.filter((c) => c.name !== picked));
                setPicked('');
                flash(`Deleted "${picked}"`);
              }}
              onMouseLeave={connDelete.disarm}
              onBlur={connDelete.disarm}
            >
              {connDelete.showsArmed(picked) ? 'Click again to delete' : 'Delete'}
            </button>
          </div>
          {picked && conns.some((c) => c.name === picked) && (
            <AiReadToggle
              name={picked}
              checked={!!conns.find((c) => c.name === picked)?.aiRead}
              onChange={(on) => persistConns(conns.map((c) => (c.name === picked ? { ...c, aiRead: on } : c)))}
              offHint="The assistant cannot read here on its own. What it prepares here you run, and it learns only how that went."
            />
          )}
          {flashMsg && <div className="toast">{flashMsg}</div>}

          <Section title="Connection">
            <div className="row">
              <select
                className="w-md"
                aria-label="Driver"
                value={form.driver}
                onChange={(e) => {
                  const next = e.target.value as Driver;
                  setForm((f) => {
                    const prev = f.driver;
                    const urlIsDefault =
                      !f.url.trim() || f.url.trim() === PLACEHOLDER_URL[prev] || (prev === EXAMPLES.db.driver && f.url.trim() === EXAMPLES.db.url);
                    const queryIsDefault =
                      !f.query.trim() || f.query.trim() === PLACEHOLDER_QUERY[prev] || (prev === EXAMPLES.db.driver && f.query.trim() === EXAMPLES.db.query);
                    return {
                      ...f,
                      driver: next,
                      url: urlIsDefault ? '' : f.url,
                      query: queryIsDefault ? '' : f.query,
                    };
                  });
                  setTables([]);
                }}
              >
                <option value="postgres">PostgreSQL</option>
                <option value="mysql">MySQL</option>
                <option value="mongodb">MongoDB</option>
                <option value="clickhouse">ClickHouse</option>
              </select>
              <LongField
                url
                className="grow"
                value={urlFocus ? form.url : maskDbPassword(form.url)}
                spellCheck={false}
                aria-label="Connection URL"
                title={urlFocus || maskDbPassword(form.url) === form.url ? undefined : 'The password is hidden until you click into the field'}
                placeholder={PLACEHOLDER_URL[form.driver]}
                onFocus={(e) => {
                  // The field switches from the masked URL to the real one, so a caret placed by
                  // the click points into text the user could not see. Select it all instead: a
                  // paste replaces the URL, and an arrow key leaves the selection to edit a part.
                  const el = e.currentTarget;
                  const masked = maskDbPassword(form.url) !== form.url;
                  setUrlFocus(true);
                  if (masked) requestAnimationFrame(() => el.select());
                }}
                onBlur={() => setUrlFocus(false)}
                onChange={(v) => urlFocus && set('url', v)}
              />
            </div>
            <div className="hint">
              e.g. <code>{PLACEHOLDER_URL[form.driver]}</code>
              {form.driver === 'postgres' && (
                <>
                  . TLS when the server offers it; add <code>?sslmode=verify-full</code> to check the certificate, and{' '}
                  <code>&amp;sslrootcert=/path/ca.pem</code> for a cloud database's own CA.
                </>
              )}
              {form.driver === 'mysql' && (
                <>
                  . TLS when the server offers it; add <code>?ssl-mode=VERIFY_IDENTITY</code> to check the certificate, and{' '}
                  <code>&amp;ssl-ca=/path/ca.pem</code> for a cloud database's own CA.
                </>
              )}
            </div>
          </Section>

          <Section
            title={
              <>
                {form.driver === 'mongodb' ? 'Collections' : 'Tables'}
                {tables.length > 0 && <span className="count"> ({tables.length})</span>}
              </>
            }
            actions={
              <button
                className="btn-secondary btn-sm"
                onClick={loadTables}
                disabled={listing || !form.url.trim()}
                title={form.url.trim() ? 'Read the schema from this connection' : 'Enter a connection URL first'}
              >
                {listing ? 'Listing…' : listLabel}
              </button>
            }
          >
            <OutcomeView o={listing ? { ok: true, busy: true, text: 'Listing…' } : schema?.o} secrets={schema?.secrets ?? []} />
            {tables.length > 0 ? (
              <>
                <input placeholder="Filter" aria-label="Filter tables" value={tableFilter} onChange={(e) => setTableFilter(e.target.value)} />
                <div className="keylist">
                  {shownTables.map((t) => {
                    const c = openCols[t.name];
                    return (
                      <div key={t.name} className="table-item">
                        <div className="table-row">
                          <button
                            type="button"
                            className="keyrow grow"
                            onClick={() => {
                              const q = queryForTable(form.driver, t);
                              set('query', q);
                              run(q);
                            }}
                            title={`Run a first-rows query on ${t.name}`}
                          >
                            <span className="kname">{t.name}</span>
                          </button>
                          <button
                            type="button"
                            className={`open-mini ${c && !c.busy ? 'btn-on' : ''}`}
                            aria-expanded={!!c}
                            title={form.driver === 'mongodb' ? `The fields of ${t.name}, from its first 100 documents` : `The columns of ${t.name}: types, NULL, defaults, keys`}
                            onClick={() => toggleCols(t)}
                          >
                            {c?.busy ? '…' : form.driver === 'mongodb' ? 'Fields' : 'Columns'}
                          </button>
                        </div>
                        {c?.o && <OutcomeView o={c.o} secrets={urlSecrets(form.url)} />}
                        {c?.cols && <ColumnList cols={c.cols} mongo={form.driver === 'mongodb'} />}
                      </div>
                    );
                  })}
                </div>
                <div className="hint">
                  Click a {form.driver === 'mongodb' ? 'collection' : 'table'} to see its first rows, or{' '}
                  {form.driver === 'mongodb' ? 'Fields' : 'Columns'} for its {form.driver === 'mongodb' ? 'fields' : 'columns'}.
                </div>
              </>
            ) : (
              !schema?.o.ok ? (
                <Empty
                  compact
                  title={form.driver === 'mongodb' ? 'No collections yet' : 'No tables yet'}
                  hint={
                    <>
                      Press <kbd>{listLabel}</kbd> to click straight into a first-rows query.
                    </>
                  }
                />
              ) : null
            )}
          </Section>

          <Section
            title="Query"
            hint={
              form.driver === 'mongodb'
                ? 'JSON: {collection, filter?, projection?, sort?, skip?, limit?} · {collection, pipeline} · {command}. Results are capped at 500 documents.'
                : form.driver === 'postgres'
                  ? 'Plain SQL. Several statements run together; the last one shows. Each Run is its own connection, so SET and BEGIN last for that Run only. Results are capped at 500 rows.'
                  : 'Plain SQL for this driver. Each Run is its own connection. Results are capped at 500 rows.'
            }
          >
            <textarea
              rows={8}
              value={form.query}
              spellCheck={false}
              aria-label="Query"
              placeholder={PLACEHOLDER_QUERY[form.driver]}
              onChange={(e) => set('query', e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) runChecked();
              }}
            />
          </Section>

          {driverHist.length > 0 && (
            <Section
              title="Recent queries"
              actions={
                <button
                  className="btn-ghost btn-sm btn-danger"
                  onClick={() => {
                    const next = hist.filter((h) => (h.driver ?? 'postgres') !== form.driver);
                    setHist(next);
                    localStorage.setItem(LS_HISTORY, JSON.stringify(next));
                  }}
                  title="Forget the remembered queries for this driver"
                >
                  Clear
                </button>
              }
            >
              <div className="keylist">
                {driverHist.slice(0, 12).map((h, i) => (
                  <div
                    key={i}
                    className={`keyrow ${h.ok ? '' : 'hist-bad'}`}
                    role="button"
                    tabIndex={rowTabIndex(i)}
                    title={`Load this query into the box:\n${h.query}${h.error ? `\n\nFailed: ${h.error}` : ''}${
                      h.durationMs != null ? `\n${h.durationMs} ms` : ''
                    }`}
                    onClick={() => set('query', h.query)}
                    onKeyDown={rowKeyDown(() => set('query', h.query))}
                  >
                    <span className="badge">
                      {h.ok ? (h.affected != null ? `${h.affected} affected` : plural(h.rowCount ?? 0, 'row')) : 'error'}
                      {h.durationMs != null ? ` · ${h.durationMs} ms` : ''}
                    </span>
                    <span className="kname">{h.query.replace(/\s+/g, ' ').slice(0, 80)}</span>
                  </div>
                ))}
              </div>
            </Section>
          )}

          <div className="action-bar">
            {busy ? (
              <button
                className="btn-secondary"
                disabled={!!cancelling[active.id]}
                title="Stop this query: the database is asked to stop it (MongoDB stops a find or aggregate on its own within 60 s)"
                onClick={cancelRun}
              >
                {cancelling[active.id] ? 'Cancelling…' : 'Cancel'}
              </button>
            ) : (
              <button
                className={`btn-primary ${runConfirm.showsArmed(runKey) ? 'btn-danger btn-on btn-wrap' : ''}`}
                disabled={!form.url.trim() || !form.query.trim()}
                onClick={runChecked}
                onBlur={runConfirm.disarm}
                onMouseLeave={runConfirm.disarm}
              >
                {runConfirm.showsArmed(runKey) ? `Run ${change} on ${targetOf(form.url)}?` : 'Run'}
              </button>
            )}
            {!form.url.trim() ? (
              <span className="hint">Enter a connection URL first.</span>
            ) : !form.query.trim() ? (
              <span className="hint">Write a query first.</span>
            ) : change ? (
              <span className="hint text-warn">This changes data ({change}): Run asks once more.</span>
            ) : (
              <span className="hint">
                <kbd>{RUN_KEY}</kbd> in the query also runs it
              </span>
            )}
            <span className="spacer" />
            <span className="hint">Stops after {QUERY_LIMIT_S} s</span>
          </div>
        </div>

        <div className="right">
          <OutcomeView o={outcome} secrets={res?.secrets ?? []} />
          {res?.note && <div className="hint">{res.note}</div>}
          <div className={busy && res ? 'stale' : undefined}>
          {res?.ok && res.affected == null && (
            <div className="result-bar">
              <div className="seg seg-sm" role="group" aria-label="Result view">
                {(['table', 'json'] as const).map((v) => (
                  <button
                    type="button"
                    key={v}
                    className={view === v ? 'on' : ''}
                    aria-pressed={view === v}
                    onClick={() => setView(v)}
                  >
                    {v === 'table' ? 'Table' : 'JSON'}
                  </button>
                ))}
              </div>
              <span className="spacer" />
              {res.rows?.length ? (
                <>
                  <CopyButton
                    label="Copy JSON"
                    title="Copy the rows shown as JSON"
                    text={() => JSON.stringify(res.rows, null, 2)}
                  />
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    onClick={() => exportRows('csv')}
                    title={`Save the rows shown as a CSV file (at most ${ROWS_CAP})`}
                  >
                    Export CSV
                  </button>
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    onClick={() => exportRows('json')}
                    title={`Save the rows shown as a JSON file (at most ${ROWS_CAP})`}
                  >
                    Export JSON
                  </button>
                </>
              ) : null}
            </div>
          )}

          {res == null && !busy && !picked && conns.length > 0 && (
            <SavedStart
              title="No rows yet"
              what="connections"
              action="Use"
              items={conns.map((c) => ({ name: c.name, hint: c.driver }))}
              onOpen={(name) => {
                const c = conns.find((x) => x.name === name);
                if (!c) return;
                setPicked(name);
                setForm((f) => ({ ...f, driver: c.driver, url: c.url }));
                setTables([]);
              }}
            />
          )}
          {res == null && !busy && (picked || conns.length === 0) && (
            <Empty
              icon="⛁"
              title="No rows yet"
              hint={
                <>
                  Paste a connection URL on the left, then click a table or write a query and press <kbd>Run</kbd>.
                  For a local Postgres try <code>postgres://postgres:postgres@localhost:5432/postgres</code> with{' '}
                  <code>SELECT now()</code>.
                </>
              }
            >
              <button className="btn-secondary btn-sm" onClick={() => loadExample(EXAMPLES.db)}>
                Fill in this example
              </button>
            </Empty>
          )}

          {res?.ok && res.affected != null && (
            <div className="hint">
              {form.driver === 'postgres'
                ? 'The statement returned no rows. Add RETURNING, or run a SELECT, to see the data.'
                : 'The statement returned no rows. Run a SELECT to see the data.'}
            </div>
          )}
          {res?.ok && res.affected == null && view === 'json' && <pre>{JSON.stringify(res.rows, null, 2)}</pre>}
          {res?.ok && res.affected == null && view === 'table' &&
            (cols.length === 0 ? (
              <Empty
                compact
                title="Nothing matched"
                hint={
                  form.driver === 'mongodb'
                    ? 'Loosen the filter, or click a collection on the left to see its first documents.'
                    : 'Loosen the WHERE clause, or click a table on the left to see its first rows.'
                }
              />
            ) : (
              <>
                <ResultTable rows={res.rows ?? []} cols={cols} onExpand={openCell} />
                {!res.rows?.length && (
                  <div className="hint">
                    {form.driver === 'mongodb'
                      ? 'No documents matched: loosen the filter.'
                      : 'No rows matched: loosen the WHERE clause.'}
                  </div>
                )}
              </>
            ))}
          </div>

          {expanded && (
            <div className="modal" onClick={closeExpanded}>
              <div
                className="modal-box"
                ref={dialogRef}
                role="dialog"
                aria-modal="true"
                aria-label="Cell value"
                tabIndex={-1}
                onClick={(e) => e.stopPropagation()}
              >
                <div className="modal-head">
                  <span className="out-title">Cell value</span>
                  <span className="spacer" />
                  <CopyButton label="Copy value" title="Copy the full value" text={expanded.v} />
                  <button className="btn-ghost btn-sm" onClick={closeExpanded} title="Close (Esc)">
                    Close
                  </button>
                </div>
                <pre className="cell-json">
                  {(() => {
                    try {
                      return formatJson(expanded.v, 2);
                    } catch {
                      return expanded.v;
                    }
                  })()}
                </pre>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}

const cellText = (v: unknown): string => (v == null ? '' : typeof v === 'object' ? JSON.stringify(v) : String(v));

/** A table's columns, under its row in the schema list. */
function ColumnList({ cols, mongo }: { cols: Column[]; mongo: boolean }) {
  if (!cols.length) return <div className="hint">{mongo ? 'No documents to read fields from.' : 'No columns (or no access to them).'}</div>;
  return (
    <table className="rtable col-list">
      <tbody>
        {cols.map((c) => (
          <tr key={c.name}>
            <td className="mono">
              {c.name}
              {c.key ? <span className="faint"> · {c.key}</span> : null}
            </td>
            <td className="mono faint">
              {c.type}
              {c.nullable ? (mongo ? ' · not in every document' : ' · nullable') : ''}
              {c.default != null && c.default !== '' ? ` · default ${c.default}` : ''}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

const ResultTable = memo(function ResultTable({
  rows,
  cols,
  onExpand,
}: {
  rows: Record<string, unknown>[];
  cols: string[];
  onExpand: (v: string) => void;
}) {
  return (
    <div className="table-scroll">
      <table className="rtable data-table">
        <thead>
          <tr>
            {cols.map((c) => (
              <th key={c}>{c}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((r, i) => (
            <tr key={i}>
              {cols.map((c) => {
                const v = r[c];
                // NULL and an empty string are different values: NULL is shown as a dimmed word
                if (v === null || v === undefined)
                  return (
                    <td key={c} className="cell-null" title={v === null ? 'NULL' : 'Not in this document'}>
                      {v === null ? 'NULL' : '—'}
                    </td>
                  );
                const s = cellText(v);
                const long = s.length > 80;
                return (
                  <td
                    key={c}
                    className={long ? 'cell-click' : undefined}
                    title={long ? 'Click or press Enter to see the full value' : s || 'Empty string'}
                    tabIndex={long ? 0 : undefined}
                    role={long ? 'button' : undefined}
                    onClick={() => long && onExpand(s)}
                    onKeyDown={(e) => {
                      if (long && (e.key === 'Enter' || e.key === ' ')) {
                        e.preventDefault();
                        onExpand(s);
                      }
                    }}
                  >
                    {long ? s.slice(0, 80) + '…' : s}
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
});
