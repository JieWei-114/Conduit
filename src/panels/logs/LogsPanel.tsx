import { Halves } from '../../components/Fold';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { CopyButton } from '../../components/AttemptLog';
import { Empty, PanelHead, SavedStart, Section } from '../../components/ui';
import { LS_COMMANDS, RegisteredCommandPicker, SavedBar, loadJson as load, placeholders, useRegistered, useSavedSources, type Registered } from '../../components/SavedSources';
import { downloadText, isSensitiveHeader } from '../../lib/share';
import { filterOf, parseLine, type Level, type Parsed } from './logParse';
import { parseJson, stringifyJson } from '../../lib/json';
import { KubeFields } from '../../components/KubeTarget';
import { OPEN_LOG } from '../../lib/nav';
import { localInputToMs, msToLocalInput } from '../../lib/feed';
import { keptParams, reopensByItself, sinceSeconds, slsWindowProblem } from './logSource';
import { StreamSource } from '../../lib/streams';
import { StaleGuard } from '../../lib/staleGuard';
import { plural } from '../../lib/text';

const LS_SOURCES = 'conduit.logs.sources.v1';
const LS_FORM = 'conduit.logs.form.v1';
/** The sources open in tabs and the one shown (not their lines), reopened after a reload. */
const LS_OPEN = 'conduit.logs.open.v1';
/** Lines each open source keeps; older ones drop off the top. */
const LINES_MAX = 50_000;
/** One row's height in the list, in px: rows are drawn only where they show. */
const ROW = 26;
const LEVELS: (Level | 'none')[] = ['fatal', 'error', 'warn', 'info', 'debug', 'trace', 'none'];

type Kind = 'file' | 'command' | 'pod' | 'sls';

interface Form {
  kind: Kind;
  path: string;
  /** the last lines of a file to start with */
  back: string;
  /** a registered command's name (Commands panel) */
  command: string;
  params: Record<string, string>;
  /** how its times that name no zone are read: `local`, or minutes east of UTC ("0", "480") */
  zone: string;
  /** a pod source: where (empty kubeconfig: ~/.kube/config), and the Deployment whose pods, or
   *  one pod; its container (empty: each pod's default); the run before the last restart */
  kubeconfig: string;
  context: string;
  namespace: string;
  deployment: string;
  pod: string;
  container: string;
  /** every line of the last while (`15m`, `2h`) instead of the last `back` lines; empty: off */
  since: string;
  previous: boolean;
  /** an Alibaba Cloud SLS query, run with the user's `aliyun` CLI profile (an IDaaS sign-in) */
  slsProfile: string;
  slsRegion: string;
  slsProject: string;
  slsLogstore: string;
  slsQuery: string;
  /** how far back it looks, in minutes, or `custom`: from `slsFrom` to `slsTo` (UTC RFC 3339;
   *  no end: up to now, followed) */
  slsMinutes: string;
  slsFrom: string;
  slsTo: string;
  slsLines: string;
}

interface Row {
  n: number;
  src: string;
  /** when it arrived, ms since the epoch */
  at: number;
  /** the time it is placed at: the one it says, else the last one its source said (a stack
   *  trace's next lines stay with their first), else null */
  t: number | null;
  text: string;
  p: Parsed;
  err?: boolean;
  /** something about the source itself (it was rotated, a pod went away), not a line it printed */
  sys?: boolean;
  /** the pod that wrote it, when a source follows every pod of a Deployment */
  pod?: string;
}

/** A row as text: its pod in front when it has one, as `kubectl logs --prefix` writes it. */
const rowText = (r: Row) => (r.pod ? `${r.pod} | ${r.text}` : r.text);

interface Opened {
  key: string;
  label: string;
  /** its colour, for as long as it is open */
  color: number;
  /** an SLS query's last look: when, how many lines were new, and how often it asks */
  look?: { at: number; added: number; every: number };
  /** the saved source's name, when it is one: its lines are kept for the assistant under it */
  saved?: string;
  form: Form;
  rows: Row[];
  dropped: number;
  running: boolean;
  error?: string;
  notice?: string;
}

const BLANK: Form = {
  kind: 'file',
  path: '',
  back: '200',
  command: '',
  params: {},
  zone: 'local',
  kubeconfig: '',
  context: '',
  namespace: '',
  deployment: '',
  pod: '',
  container: '',
  since: '',
  previous: false,
  slsProfile: '',
  slsRegion: 'ap-southeast-1',
  slsProject: '',
  slsLogstore: '',
  slsQuery: '',
  slsMinutes: '60',
  slsFrom: '',
  slsTo: '',
  slsLines: '100',
};

/** How far back an SLS query looks. */
const SLS_WINDOWS: [string, string][] = [
  ['15', 'Last 15 minutes'],
  ['60', 'Last hour'],
  ['360', 'Last 6 hours'],
  ['1440', 'Last 24 hours'],
  ['10080', 'Last 7 days'],
  ['custom', 'Custom…'],
];

/** Every offset from UTC a place keeps, in minutes: the whole hours from −12 to +14 and the
 *  half and three-quarter ones (India +05:30, Nepal +05:45, Adelaide +09:30, Newfoundland −03:30…). */
const OFFSETS = [
  ...Array.from({ length: 27 }, (_, i) => (i - 12) * 60),
  -570, -210, 210, 270, 330, 345, 390, 525, 570, 630, 765,
].sort((a, b) => a - b);

/** The zones a source's times may be written in, when they name none. */
const ZONES: [string, string][] = [
  ['local', 'Local time (this Mac)'],
  ['0', 'UTC'],
  ...OFFSETS.filter((m) => m !== 0).map((m): [string, string] => {
    const a = Math.abs(m);
    return [String(m), `UTC${m > 0 ? '+' : '−'}${String(Math.floor(a / 60)).padStart(2, '0')}:${String(a % 60).padStart(2, '0')}`];
  }),
];

/** Where a row sorts on the merged timeline: the time it is placed at, then its arrival order. */
const order = (r: Row) => r.t ?? r.at;
function insertSorted(list: Row[], row: Row) {
  const last = list[list.length - 1];
  // lines mostly arrive in order: on the end
  if (!last || order(row) > order(last) || (order(row) === order(last) && row.n > last.n)) {
    list.push(row);
    return;
  }
  let lo = 0;
  let hi = list.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    const m = list[mid];
    if (order(m) < order(row) || (order(m) === order(row) && m.n < row.n)) lo = mid + 1;
    else hi = mid;
  }
  list.splice(lo, 0, row);
}
const MERGED = '\u0000merged';

function fmtTime(ms: number): string {
  const d = new Date(ms);
  const p = (n: number, w = 2) => String(n).padStart(w, '0');
  const time = `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}.${p(d.getMilliseconds(), 3)}`;
  // another day says which: lines from yesterday and today look alike otherwise
  return d.toDateString() === new Date().toDateString() ? time : `${p(d.getMonth() + 1)}-${p(d.getDate())} ${time}`;
}

/** `value`, once it has stayed the same for `ms`: a filter is applied when typing pauses. */
function useSettled<T>(value: T, ms = 200): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const t = setTimeout(() => setSettled(value), ms);
    return () => clearTimeout(t);
  }, [value, ms]);
  return settled;
}

export default function LogsPanel() {
  const sources = useSavedSources<Form>(LS_SOURCES, BLANK);
  const { saved, setPicked, current } = sources;
  const [form, setForm] = useState<Form>(() => ({ ...BLANK, ...load(LS_FORM, {}) }));
  const formState = form;
  const [opened, setOpened] = useState<Opened[]>([]);
  const [view, setView] = useState('');
  const [flashMsg, flash] = useFlash();

  // the view's filters
  const [include, setInclude] = useState('');
  const [exclude, setExclude] = useState('');
  const [regex, setRegex] = useState(false);
  const [hidden, setHidden] = useState<Set<string>>(new Set());
  const [mergedOff, setMergedOff] = useState<Set<string>>(new Set());
  const [paused, setPaused] = useState<number | null>(null);
  const [selected, setSelected] = useState<Row | null>(null);

  const streams = useRef(new Map<string, StreamSource>());
  /** each source's start: stopped, closed or started again before the server answers, the earlier
   *  one opens no stream */
  const [guard] = useState(() => new StaleGuard());
  const pending = useRef(new Map<string, Row[]>());
  const frame = useRef(0);
  const seq = useRef(0);
  const colors = useRef(0);
  /** the last time each source's lines said */
  const lastTime = useRef(new Map<string, number>());
  const listRef = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const [scroll, setScroll] = useState({ top: 0, height: 600 });

  useEffect(() => localStorage.setItem(LS_FORM, JSON.stringify(form)), [form]);
  useEffect(
    () => () => {
      for (const es of streams.current.values()) es.close();
      cancelAnimationFrame(frame.current);
    },
    [],
  );

  // a log source may follow a command that streams its lines
  const registered = useRegistered(true);
  const chosen = registered.find((c) => c.name === form.command);
  const params = chosen ? placeholders(chosen.command) : [];

  const set = <K extends keyof Form>(k: K, v: Form[K]) => setForm((f) => ({ ...f, [k]: v }));

  /** every open source's lines on one timeline, kept in order as they arrive (not sorted again) */
  const timeline = useRef<Row[]>([]);
  const [timelineVersion, setTimelineVersion] = useState(0);
  const openedNow = useRef<Opened[]>([]);
  openedNow.current = opened;
  /** take a source's lines off the timeline (cleared, closed, restarted) */
  const dropFromTimeline = (keys: Set<string>) => {
    timeline.current = timeline.current.filter((r) => !keys.has(r.src));
    setTimelineVersion((v) => v + 1);
  };

  const flushRows = () => {
    frame.current = 0;
    const batches = pending.current;
    pending.current = new Map();
    // the timeline: new lines placed, the ones a source dropped off its top dropped here too
    const dropped = new Set<number>();
    for (const [key, add] of batches) {
      const o = openedNow.current.find((x) => x.key === key);
      if (!o) continue;
      const over = o.rows.length + add.length - LINES_MAX;
      for (const r of o.rows.concat(add).slice(0, Math.max(0, over))) dropped.add(r.n);
      for (const r of add) insertSorted(timeline.current, r);
    }
    if (dropped.size) timeline.current = timeline.current.filter((r) => !dropped.has(r.n));
    setTimelineVersion((v) => v + 1);
    setOpened((all) =>
      all.map((o) => {
        const add = batches.get(o.key);
        if (!add) return o;
        const rows = o.rows.concat(add);
        const over = Math.max(0, rows.length - LINES_MAX);
        return { ...o, rows: over ? rows.slice(over) : rows, dropped: o.dropped + over };
      }),
    );
  };
  const addRow = (key: string, text: string, at: number, err?: boolean, sys?: boolean, pod?: string) => {
    const list = pending.current.get(key) ?? [];
    const zone = openedNow.current.find((o) => o.key === key)?.form.zone ?? 'local';
    // a notice is placed at when it happened, and its text is never read for a time or a level
    const p: Parsed = sys ? { ts: null, level: null, message: text, fields: null } : parseLine(text, zone === 'local' ? 'local' : Number(zone));
    if (p.ts != null) lastTime.current.set(key, p.ts);
    list.push({ n: seq.current++, src: key, at, t: sys ? at : (p.ts ?? lastTime.current.get(key) ?? null), text, p, err, sys, pod });
    pending.current.set(key, list);
    if (!frame.current) frame.current = requestAnimationFrame(flushRows);
  };
  const update = (key: string, fields: Partial<Opened>) => setOpened((all) => all.map((o) => (o.key === key ? { ...o, ...fields } : o)));

  /** Start (or restart) reading a source into its tab. */
  const start = async (key: string, f: Form, savedName?: string) => {
    streams.current.get(key)?.close();
    const current = guard.begin(key);
    update(key, { running: true, error: undefined, notice: undefined });
    let url: string;
    if (f.kind === 'file') {
      const q = new URLSearchParams({ path: f.path.trim(), back: String(Math.max(0, Number(f.back) || 0)) });
      url = `/api/logs/file?${q}`;
    } else if (f.kind === 'sls') {
      const q = new URLSearchParams({
        slsProfile: f.slsProfile.trim(),
        slsRegion: f.slsRegion.trim(),
        slsProject: f.slsProject.trim(),
        slsLogstore: f.slsLogstore.trim(),
        slsQuery: f.slsQuery,
        slsMinutes: f.slsMinutes,
        slsLines: f.slsLines,
      });
      if (f.slsMinutes === 'custom') {
        q.set('slsFrom', f.slsFrom);
        if (f.slsTo) q.set('slsTo', f.slsTo);
      }
      url = `/api/logs/sls?${q}`;
    } else if (f.kind === 'pod') {
      const q = new URLSearchParams({
        kubeconfig: f.kubeconfig,
        context: f.context,
        namespace: f.namespace.trim(),
        deployment: f.deployment.trim(),
        pod: f.pod.trim(),
        container: f.container.trim(),
        back: String(Math.max(0, Number(f.back) || 0)),
        previous: String(f.previous && !!f.pod.trim()),
      });
      const since = sinceSeconds(f.since);
      if (since) q.set('since', String(since));
      if (savedName) q.set('source', savedName);
      url = `/api/logs/pod?${q}`;
    } else {
      const c = load<Registered[]>(LS_COMMANDS, []).find((x) => x.name === f.command);
      if (!c) return update(key, { running: false, error: `there is no registered command named "${f.command}"` });
      const r = await fetch('/api/commands/start', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ command: c.command, cwd: c.cwd || undefined, params: f.params, logSource: savedName }),
      })
        .then((r) => r.json())
        .catch((e) => ({ ok: false, error: `Conduit's server did not answer (${e?.message ?? e})` }));
      if (!current()) return;
      if (!r.ok) return update(key, { running: false, error: r.error });
      url = `/api/commands/stream?id=${encodeURIComponent(r.id)}`;
    }
    const es = new StreamSource(url);
    streams.current.set(key, es);
    const end = (fields: Partial<Opened>) => {
      es.close();
      if (streams.current.get(key) === es) streams.current.delete(key);
      cancelAnimationFrame(frame.current);
      flushRows();
      update(key, { running: false, ...fields });
    };
    /** An event's data as JSON, or null for a malformed frame (dropped; the stream goes on). */
    const data = (e: Event): any => {
      try {
        return JSON.parse((e as MessageEvent).data || '{}');
      } catch {
        return null;
      }
    };
    es.addEventListener('line', (e) => {
      const d = data(e);
      // a Deployment's pod comes apart from its line, so the line's own JSON, level and time are read
      if (d && typeof d.text === 'string') addRow(key, d.text, d.at ?? Date.now(), d.stream === 'err', false, typeof d.pod === 'string' ? d.pod : undefined);
    });
    // something about the source (rotated, a pod gone, a look that failed): a row of its own on
    // the timeline, so an earlier one is never replaced by a later one
    es.addEventListener('notice', (e) => {
      const d = data(e);
      if (d?.notice) addRow(key, String(d.notice), d.at ?? Date.now(), false, true);
    });
    // an SLS query asked again: when, and how many lines were new
    es.addEventListener('look', (e) => {
      const d = data(e);
      if (d) update(key, { look: { at: d.at ?? Date.now(), added: d.new ?? 0, every: d.everySeconds ?? 30 } });
    });
    // a log read to its end on purpose (a pod's run before its restart, a closed SLS window): done, not a failure
    es.addEventListener('end', (e) => end({ notice: data(e)?.notice }));
    es.addEventListener('exit', (e) => {
      const d = data(e) ?? {};
      end({ error: d.exitCode === 0 ? undefined : `the command ended with exit code ${d.exitCode ?? 'none (a signal)'}` });
    });
    es.addEventListener('error', (e) => {
      let error = "the stream from Conduit's server closed";
      try {
        const data = (e as MessageEvent).data;
        if (data) error = JSON.parse(data).error ?? error;
      } catch {
        /* the stream itself failed */
      }
      end({ error });
    });
  };

  /** Start a stopped source again from the beginning: what it showed is cleared first, on the
   *  timeline too, so its last lines (a file's, a pod's, an SLS window's) are not shown twice. */
  const restart = (key: string) => {
    const o = openedNow.current.find((x) => x.key === key);
    if (!o) return;
    pending.current.delete(key);
    lastTime.current.delete(key);
    dropFromTimeline(new Set([key]));
    update(key, { rows: [], dropped: 0, look: undefined });
    setSelected(null);
    void start(key, o.form, o.saved);
  };

  const stop = (key: string) => {
    guard.drop(key);
    streams.current.get(key)?.close();
    streams.current.delete(key);
    update(key, { running: false });
  };

  const close = (key: string) => {
    stop(key);
    setOpened((all) => all.filter((o) => o.key !== key));
    dropFromTimeline(new Set([key]));
    if (view === key) setView('');
  };

  const missing = form.kind === 'command' ? params.filter((p) => !(form.params[p] ?? '').length) : [];
  const readyOf = (f: Form) =>
    f.kind === 'file'
      ? !!f.path.trim()
      : f.kind === 'pod'
        ? !!(f.context && f.namespace.trim() && (f.deployment.trim() || f.pod.trim())) && sinceSeconds(f.since) != null
        : f.kind === 'sls'
          ? !!(f.slsProfile.trim() && f.slsProject.trim() && f.slsLogstore.trim()) && !slsWindowProblem(f)
          : !!chosen && missing.length === 0;
  const ready = readyOf(form);
  /** Why a source cannot be opened (or saved) yet, in the words of what to do. */
  const notReady = (f: Form): string =>
    f.kind === 'file'
      ? 'Write the file path first.'
      : f.kind === 'pod'
        ? sinceSeconds(f.since) == null
          ? 'Since reads as a number and a unit: 90s, 15m, 2h or 1d.'
          : 'Pick the context, namespace, and a Deployment or a pod.'
        : f.kind === 'sls'
          ? slsWindowProblem(f) ?? 'Fill in the profile, project and logstore first.'
          : chosen
            ? `Fill in ${missing.join(', ')}.`
            : 'Pick a registered command first.';

  const open = (form: Form = formState) => {
    if (!readyOf(form)) return;
    const savedName = current && sources.same(current, form) ? current.name : undefined;
    const podLabel = () => `${form.pod.trim() || form.deployment.trim()}${form.previous ? ' (before restart)' : ''}`;
    const label =
      savedName ??
      (form.kind === 'file' ? form.path.trim().split('/').pop() || form.path : form.kind === 'pod' ? podLabel() : form.kind === 'sls' ? form.slsLogstore.trim() : form.command);
    const key = savedName ? `s:${savedName}` : `u:${seq.current++}`;
    const f = form.kind === 'command' ? { ...form, params: Object.fromEntries(params.map((p) => [p, form.params[p] ?? ''])) } : form;
    lastTime.current.delete(key);
    // opened again: it starts empty, on the timeline too
    dropFromTimeline(new Set([key]));
    setOpened((all) => {
      const color = all.find((o) => o.key === key)?.color ?? colors.current++ % 6;
      return [...all.filter((o) => o.key !== key), { key, label, color, saved: savedName, form: f, rows: [], dropped: 0, running: true }];
    });
    setView(key);
    setPaused(null);
    setRestored(null);
    following.current = true;
    void start(key, f, savedName);
  };

  // a source another panel opens here (Deploy: a pod's log): shown in the form and opened at once
  const openNow = useRef(open);
  openNow.current = open;
  useEffect(() => {
    const on = (e: Event) => {
      const f = { ...BLANK, ...((e as CustomEvent).detail as Partial<Form>) };
      setPicked('');
      setForm(f);
      openNow.current(f);
    };
    window.addEventListener(OPEN_LOG, on);
    return () => window.removeEventListener(OPEN_LOG, on);
  }, []);

  const save = (name: string) => {
    sources.save(name, form);
    flash(`Saved "${name}"`);
  };

  // the tabs open, reopened after a reload: their lines were in memory only, so a file starts again
  // from its last lines; a command, an SLS query or a pod waits for Restart (reopensByItself)
  const [restored, setRestored] = useState<{ tabs: number; waiting: number } | null>(null);
  const startNow = useRef(start);
  startNow.current = start;
  useEffect(() => {
    const kept = load<{ tabs?: Pick<Opened, 'key' | 'label' | 'color' | 'saved' | 'form'>[]; view?: string }>(LS_OPEN, {});
    const tabs = (kept.tabs ?? []).filter((t) => t && typeof t.key === 'string' && t.form && typeof t.form.kind === 'string');
    if (!tabs.length) return;
    const keyNumbers = tabs.map((t) => Number(t.key.slice(2))).filter((n) => Number.isFinite(n));
    seq.current = Math.max(seq.current, ...keyNumbers.map((n) => n + 1));
    colors.current = Math.max(colors.current, ...tabs.map((t) => (Number(t.color) || 0) + 1));
    const registered = load<Registered[]>(LS_COMMANDS, []);
    const all: Opened[] = tabs.map((t) => {
      const form = { ...BLANK, ...t.form };
      // a parameter left out of the save (its name says credential) has to be typed again
      const reg = form.kind === 'command' ? registered.find((x) => x.name === form.command) : undefined;
      const notKept = reg ? placeholders(reg.command).filter((p) => !(p in (form.params ?? {}))) : [];
      const error = notKept.length
        ? `${notKept.join(', ')} ${notKept.length === 1 ? 'was' : 'were'} not kept over the reload (a credential is never saved): open the command again from the form`
        : undefined;
      return { ...t, form, rows: [], dropped: 0, running: reopensByItself(form.kind), ...(error ? { error } : {}) };
    });
    setOpened(all);
    openedNow.current = all;
    if (kept.view && (kept.view === MERGED || all.some((o) => o.key === kept.view))) setView(kept.view);
    for (const o of all) if (o.running) void startNow.current(o.key, o.form, o.saved);
    setRestored({ tabs: all.length, waiting: all.filter((o) => !o.running).length });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const openKept = JSON.stringify(
    opened.map(({ key, label, color, saved, form }) => ({
      key,
      label,
      color,
      saved,
      form: form.kind === 'command' ? { ...form, params: keptParams(form.params, isSensitiveHeader) } : form,
    })),
  );
  useEffect(() => {
    try {
      localStorage.setItem(LS_OPEN, JSON.stringify({ tabs: JSON.parse(openKept), view }));
    } catch {
      /* storage full or off: the tabs are simply not reopened */
    }
  }, [openKept, view]);

  // ---------- the view ----------

  const shown = opened.find((o) => o.key === view) ?? (view === MERGED ? null : opened[0] ?? null);
  const merged = view === MERGED;
  // the line open below belongs to what is shown: another source's tab closes it (Merged, which
  // holds every source's lines, keeps it)
  const shownKey = shown?.key;
  useEffect(() => {
    setSelected((s) => (s && (merged || s.src === shownKey) ? s : null));
  }, [shownKey, merged]);
  // a line opened is brought into view: its detail sits under the list, often below the fold
  const detailRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (selected) detailRef.current?.scrollIntoView({ block: 'nearest' });
  }, [selected?.n]);
  const colorOf = (key: string) => opened.find((o) => o.key === key)?.color ?? 0;
  const labelOf = (key: string) => opened.find((o) => o.key === key)?.label ?? key;
  const settledInclude = useSettled(include);
  const settledExclude = useSettled(exclude);
  const filter = useMemo(() => filterOf(settledInclude, settledExclude, regex), [settledInclude, settledExclude, regex]);

  const all: Row[] = useMemo(() => {
    if (!merged) return shown?.rows ?? [];
    // one timeline, already in order: the sources not ticked left out
    return mergedOff.size ? timeline.current.filter((r) => !mergedOff.has(r.src)) : timeline.current.slice();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [merged, shown, timelineVersion, mergedOff]);

  const rows = useMemo(() => {
    // a notice about a source is shown whatever the level chips say: it explains the lines around it
    const visible = all.filter((r) => (r.sys || !hidden.has(r.p.level ?? 'none')) && filter.test(rowText(r)));
    // paused: the view stays as it was; what arrives since waits below
    return paused == null ? visible : visible.filter((r) => r.n < paused);
  }, [all, hidden, filter, paused]);
  const waiting = paused == null ? 0 : all.filter((r) => r.n >= paused).length;

  // follow the newest line unless the reader scrolled up
  useEffect(() => {
    const el = listRef.current;
    if (el && following.current && paused == null) el.scrollTop = el.scrollHeight;
  }, [rows, paused]);
  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const measure = () => setScroll({ top: el.scrollTop, height: el.clientHeight });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [view, opened.length]);

  const first = Math.max(0, Math.floor(scroll.top / ROW) - 20);
  const last = Math.min(rows.length, Math.ceil((scroll.top + scroll.height) / ROW) + 20);
  const text = () => rows.map((r) => `${merged ? `[${labelOf(r.src)}] ` : ''}${r.sys ? '-- ' : ''}${rowText(r)}`).join('\n');
  const levelCounts = useMemo(() => {
    const c: Record<string, number> = {};
    for (const r of all) if (!r.sys) c[r.p.level ?? 'none'] = (c[r.p.level ?? 'none'] ?? 0) + 1;
    return c;
  }, [all]);

  return (
    <Halves>
      <div className="left">
        <PanelHead
          title="Logs"
          tagline="Follow a log file, a registered command's output (kubectl logs -f, ssh … tail -f), a Deployment's pods or an SLS query; filter it, and read several at once on one timeline."
        />

        <SavedBar
          sources={sources}
          canSave={() => (ready ? null : notReady(form))}
          onSave={save}
          onOpen={(f) => setForm(f)}
          onMessage={flash}
          aiHint={(s) =>
            s.aiRead
              ? `The assistant may read "${s.name}" (a file, its pods or its SLS query at any time; a command's output while it runs here) and wait for a line in it; what it reads goes to its provider, with your secrets masked.`
              : 'The assistant cannot read this source.'
          }
        />
        {flashMsg && <div className="toast">{flashMsg}</div>}

        <Section title="Source">
          <div className="seg seg-sm" role="group" aria-label="Kind of source">
            {(
              [
                ['file', 'File', 'A file on this machine, followed as it grows'],
                ['command', 'Command', "A registered command's output (Commands panel)"],
                ['pod', 'Pod', "A Kubernetes Deployment's pods, each line marked with its pod, or one pod"],
                ['sls', 'SLS', 'An Alibaba Cloud SLS query, run with your aliyun CLI profile and asked again every 30 s'],
              ] as const
            ).map(([id, label, title]) => (
              <button key={id} type="button" title={title} className={form.kind === id ? 'on' : ''} aria-pressed={form.kind === id} onClick={() => set('kind', id)}>
                {label}
              </button>
            ))}
          </div>
          {form.kind === 'sls' ? (
            <>
              <div className="row mt-2">
                <div>
                  <label className="field-first" htmlFor="logs-sls-profile">
                    Profile
                  </label>
                  <input id="logs-sls-profile" className="mono" value={form.slsProfile} spellCheck={false} placeholder="aliyun-idaas-role-…" onChange={(e) => set('slsProfile', e.target.value)} />
                </div>
                <div className="w-md">
                  <label className="field-first" htmlFor="logs-sls-region">
                    Region
                  </label>
                  <input id="logs-sls-region" className="mono" value={form.slsRegion} spellCheck={false} placeholder="ap-southeast-1" onChange={(e) => set('slsRegion', e.target.value)} />
                </div>
              </div>
              <div className="hint">
                The aliyun CLI profile it runs with (<code>alibaba-cloud-idaas show profiles</code> lists them); Conduit keeps no key. When
                the sign-in runs out, run <code>alibaba-cloud-idaas login --profile …</code> in a terminal.
              </div>
              <div className="row mt-2">
                <div>
                  <label className="field-first" htmlFor="logs-sls-project">
                    Project
                  </label>
                  <input id="logs-sls-project" className="mono" value={form.slsProject} spellCheck={false} placeholder="my-project-logs" onChange={(e) => set('slsProject', e.target.value)} />
                </div>
                <div>
                  <label className="field-first" htmlFor="logs-sls-logstore">
                    Logstore
                  </label>
                  <input id="logs-sls-logstore" className="mono" value={form.slsLogstore} spellCheck={false} placeholder="app-logstore" onChange={(e) => set('slsLogstore', e.target.value)} />
                </div>
              </div>
              <label htmlFor="logs-sls-query">Query</label>
              <textarea
                id="logs-sls-query"
                rows={2}
                className="mono"
                value={form.slsQuery}
                spellCheck={false}
                placeholder={'payment-service and "exiting with an error"'}
                onChange={(e) => set('slsQuery', e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && (e.metaKey || e.ctrlKey) && open()}
              />
              <div className="hint">SLS search syntax; empty: every line. Full-text search only where a field has no SQL index.</div>
              <div className="row mt-2">
                <div>
                  <label className="field-first" htmlFor="logs-sls-window">
                    Looks back over
                  </label>
                  <select id="logs-sls-window" value={form.slsMinutes} onChange={(e) => set('slsMinutes', e.target.value)}>
                    {SLS_WINDOWS.map(([v, label]) => (
                      <option key={v} value={v}>
                        {label}
                      </option>
                    ))}
                  </select>
                </div>
                <div className="w-sm">
                  <label className="field-first" htmlFor="logs-sls-lines">
                    Lines
                  </label>
                  <input id="logs-sls-lines" inputMode="numeric" value={form.slsLines} title="How many to start with, at most 1000: the newest, when there are more" onChange={(e) => set('slsLines', e.target.value)} />
                </div>
              </div>
              {form.slsMinutes === 'custom' && (
                <>
                  <div className="row mt-2">
                    <div>
                      <label className="field-first" htmlFor="logs-sls-from">
                        From
                      </label>
                      <input
                        id="logs-sls-from"
                        type="datetime-local"
                        step={1}
                        value={form.slsFrom ? msToLocalInput(Date.parse(form.slsFrom)) : ''}
                        onChange={(e) => {
                          const ms = localInputToMs(e.target.value);
                          set('slsFrom', ms == null ? '' : new Date(ms).toISOString());
                        }}
                      />
                    </div>
                    <div>
                      <label className="field-first" htmlFor="logs-sls-to">
                        To
                      </label>
                      <input
                        id="logs-sls-to"
                        type="datetime-local"
                        step={1}
                        value={form.slsTo ? msToLocalInput(Date.parse(form.slsTo)) : ''}
                        onChange={(e) => {
                          const ms = localInputToMs(e.target.value);
                          set('slsTo', ms == null ? '' : new Date(ms).toISOString());
                        }}
                      />
                    </div>
                  </div>
                  <div className={`hint ${slsWindowProblem(form) && form.slsFrom ? 'text-bad' : ''}`}>
                    {(form.slsFrom && slsWindowProblem(form)) || 'This machine’s time. With no end it runs up to now and is followed; a window that has ended is read once.'}
                  </div>
                </>
              )}
              <div className="hint">
                Asked again every 30 s for what was written since (lines indexed late included); when more than 1000 came in between, the oldest are
                skipped and the tab says so.
              </div>
            </>
          ) : form.kind === 'pod' ? (
            <>
              <KubeFields
                id="logs-k8s"
                value={{ kubeconfig: form.kubeconfig, context: form.context, namespace: form.namespace, deployment: form.deployment }}
                onChange={(t) => setForm((f) => ({ ...f, ...t }))}
                deploymentOptional
                onEnter={() => open()}
              />
              <div className="row mt-2">
                <div>
                  <label className="field-first" htmlFor="logs-pod">
                    Pod (optional)
                  </label>
                  <input
                    id="logs-pod"
                    className="mono"
                    value={form.pod}
                    spellCheck={false}
                    placeholder="Empty: every pod of the Deployment"
                    onChange={(e) => {
                      const pod = e.target.value;
                      // the run before a restart is one pod's: it goes with the pod
                      setForm((f) => ({ ...f, pod, previous: pod.trim() ? f.previous : false }));
                    }}
                    onKeyDown={(e) => e.key === 'Enter' && open()}
                  />
                </div>
                <div className="w-md">
                  <label className="field-first" htmlFor="logs-container">
                    Container
                  </label>
                  <input id="logs-container" className="mono" value={form.container} spellCheck={false} placeholder="Its default" onChange={(e) => set('container', e.target.value)} />
                </div>
                <div className="w-sm">
                  <label className="field-first" htmlFor="logs-pod-back">
                    Start with
                  </label>
                  <input
                    id="logs-pod-back"
                    inputMode="numeric"
                    value={form.back}
                    disabled={!!sinceSeconds(form.since)}
                    title={sinceSeconds(form.since) ? 'Since is set: every line of that while is shown' : "How many of each pod's last lines to show first"}
                    onChange={(e) => set('back', e.target.value)}
                  />
                </div>
                <div className="w-sm">
                  <label className="field-first" htmlFor="logs-pod-since">
                    Since
                  </label>
                  <input
                    id="logs-pod-since"
                    value={form.since}
                    spellCheck={false}
                    placeholder="15m, 2h"
                    aria-invalid={sinceSeconds(form.since) == null}
                    title="Every line of the last while instead of the last lines: 90s, 15m, 2h, 1d"
                    onChange={(e) => set('since', e.target.value)}
                  />
                </div>
              </div>
              {sinceSeconds(form.since) == null && <div className="hint text-bad">Since reads as a number and a unit: 90s, 15m, 2h or 1d.</div>}
              <label className="check mt-2" title="The log of its run before the last restart: why it stopped">
                <input type="checkbox" checked={form.previous} disabled={!form.pod.trim()} onChange={(e) => set('previous', e.target.checked)} />
                Before its last restart (one pod)
              </label>
            </>
          ) : form.kind === 'file' ? (
            <div className="row mt-2">
              <div>
                <label className="field-first" htmlFor="logs-path">
                  File
                </label>
                <input
                  id="logs-path"
                  className="mono"
                  value={form.path}
                  spellCheck={false}
                  placeholder="/var/log/system.log or ~/app/logs/app.log"
                  onChange={(e) => set('path', e.target.value)}
                  onKeyDown={(e) => e.key === 'Enter' && open()}
                />
              </div>
              <div className="w-sm">
                <label className="field-first" htmlFor="logs-back">
                  Start with
                </label>
                <input id="logs-back" inputMode="numeric" value={form.back} title="How many of its last lines to show first" onChange={(e) => set('back', e.target.value)} />
              </div>
            </div>
          ) : (
            <>
              <RegisteredCommandPicker
                id="logs"
                registered={registered}
                command={form.command}
                onCommand={(c) => set('command', c)}
                values={form.params}
                onValue={(p, v) => set('params', { ...form.params, [p]: v })}
                onEnter={() => open()}
                example={
                  <>
                    Register it in the Commands panel first, for example <code>kubectl logs -f deploy/{'{{app}}'}</code>. Commands
                    marked "changes things" are not offered here.
                  </>
                }
              />
            </>
          )}
          {/* an SLS line carries its time in UTC: nothing to read a zone for */}
          {form.kind !== 'sls' && (
            <>
              <label htmlFor="logs-zone">Times without a zone are in</label>
              <select id="logs-zone" value={form.zone} onChange={(e) => set('zone', e.target.value)} title="How to read a time a line writes without a zone (a pod's UTC, a server abroad)">
                {ZONES.map(([v, label]) => (
                  <option key={v} value={v}>
                    {label}
                  </option>
                ))}
              </select>
            </>
          )}
        </Section>

        <div className="action-bar">
          <button className="btn-primary" disabled={!ready} onClick={() => open()}>
            Open
          </button>
          <span className="hint">{!ready ? notReady(form) : 'Opens in a tab on the right. Open two or more to read them on one timeline.'}</span>
        </div>
      </div>

      <div className="right">
        {opened.length === 0 && saved.length > 0 ? (
          <SavedStart
            title="No logs open"
            what="sources"
            action="Open"
            items={saved.map((s) => ({ name: s.name, hint: s.kind === 'file' ? s.path : s.kind === 'pod' ? `${s.namespace}/${s.deployment || s.pod}` : s.kind === 'sls' ? `${s.slsProject}/${s.slsLogstore}` : s.command }))}
            onOpen={(name) => {
              const s = saved.find((x) => x.name === name);
              if (!s) return;
              const f = sources.formOf(s);
              setPicked(name);
              setForm(f);
              open(f);
            }}
          />
        ) : opened.length === 0 ? (
          <Empty
            title="No logs open"
            hint={
              <>
                Pick a file (<code>~/app/logs/app.log</code>), a registered command (<code>kubectl logs -f deploy/api</code>), a
                Deployment&apos;s pods or an SLS query on the left and press <kbd>Open</kbd>. Open several to read them together under{' '}
                <b>Merged</b>.
              </>
            }
          />
        ) : (
          <>
            {restored && (
              <div className="hint m-0 inline" role="note">
                <span className="grow">
                  Reopened {restored.tabs === 1 ? 'the tab' : `${restored.tabs} tabs`} open before the reload. Not kept: the lines shown before it (they were in memory only)
                  {restored.waiting
                    ? `; ${restored.waiting === 1 ? 'one waits' : `${restored.waiting} wait`} for Restart (a command, an SLS query or a pod is not opened again unasked)`
                    : ''}.
                </span>
                <button className="btn-ghost btn-sm" onClick={() => setRestored(null)}>
                  Dismiss
                </button>
              </div>
            )}
            <div className="tabs" role="tablist" aria-label="Open logs">
              {opened.map((o) => (
                <span key={o.key} role="presentation" className={`tab ${(shown?.key === o.key && !merged) ? 'active' : ''}`}>
                  <button role="tab" aria-selected={shown?.key === o.key && !merged} className="tab-name" onClick={() => setView(o.key)}>
                    <span className={`log-dot log-c${colorOf(o.key)}`} aria-hidden />
                    {o.label}
                    {o.running ? '' : ' (stopped)'}
                  </button>
                  <button className="tab-x" title={`Close ${o.label}`} aria-label={`Close ${o.label}`} onClick={() => close(o.key)}>
                    ×
                  </button>
                </span>
              ))}
              {opened.length > 1 && (
                <span role="presentation" className={`tab ${merged ? 'active' : ''}`}>
                  <button role="tab" aria-selected={merged} className="tab-name" onClick={() => setView(MERGED)}>
                    Merged
                  </button>
                </span>
              )}
            </div>

            {merged ? (
              <div className="chips" role="group" aria-label="Sources on the timeline">
                {opened.map((o) => (
                  <button
                    key={o.key}
                    type="button"
                    className="chip"
                    aria-pressed={!mergedOff.has(o.key)}
                    onClick={() => setMergedOff((s) => toggle(s, o.key))}
                  >
                    <span className={`log-dot log-c${colorOf(o.key)}`} aria-hidden />
                    {o.label}
                  </button>
                ))}
                <span className="hint m-0">Ordered by the time each line says; ≈ marks one that says none, placed after its source's last line with a time (or by when it arrived).</span>
              </div>
            ) : (
              shown && (
                <div className={`status ${shown.error ? 'bad' : shown.running ? 'busy' : ''}`}>
                  <span role="status">
                    {shown.error ??
                      (!shown.running
                        ? 'Stopped'
                        : shown.form.kind === 'sls'
                          ? `Asked again every ${shown.look?.every ?? 30} s${shown.look ? ` · last look ${new Date(shown.look.at).toLocaleTimeString()} (${shown.look.added} new)` : ''}`
                          : 'Following…')}
                  </span>
                  {shown.notice && (
                    <>
                      <span className="sep">·</span>
                      <span>{shown.notice}</span>
                    </>
                  )}
                  {shown.dropped > 0 && (
                    <>
                      <span className="sep">·</span>
                      <span>{plural(shown.dropped, 'older line')} dropped</span>
                    </>
                  )}
                  <span className="grow" />
                  {shown.running ? (
                    <button className="btn-ghost btn-sm" onClick={() => stop(shown.key)}>
                      Stop
                    </button>
                  ) : (
                    <button
                      className="btn-ghost btn-sm"
                      title={shown.error ? 'Try to open it again' : 'Start it again from the beginning: what it showed is cleared first'}
                      onClick={() => restart(shown.key)}
                    >
                      {shown.error ? 'Retry' : 'Restart'}
                    </button>
                  )}
                </div>
              )
            )}

            <div className="logs-bar">
              <input aria-label="Show lines with" placeholder={regex ? 'Show lines matching…' : 'Show lines with…'} value={include} spellCheck={false} onChange={(e) => setInclude(e.target.value)} />
              <input aria-label="Hide lines with" placeholder={regex ? 'Hide lines matching…' : 'Hide lines with…'} value={exclude} spellCheck={false} onChange={(e) => setExclude(e.target.value)} />
              <label className="check" title="Read both as regular expressions (any case)">
                <input type="checkbox" checked={regex} onChange={(e) => setRegex(e.target.checked)} />
                Regex
              </label>
              <button className={`btn-ghost btn-sm ${paused != null ? 'btn-on' : ''}`} aria-pressed={paused != null} onClick={() => setPaused((p) => (p == null ? seq.current : null))} title="Hold the view still; lines keep arriving below">
                {paused != null ? `Resume${waiting ? ` (${waiting} new)` : ''}` : 'Pause'}
              </button>
              <CopyButton text={text} label="Copy" title="The lines shown, as text" />
              <button className="btn-ghost btn-sm" disabled={!rows.length} onClick={() => downloadText('logs', merged ? 'merged' : (shown?.label ?? 'log'), 'log', text(), 'text/plain')}>
                Export
              </button>
              <button
                className="btn-ghost btn-sm"
                title="Remove the lines shown so far"
                onClick={() => {
                  const cleared = new Set(opened.filter((o) => (merged ? !mergedOff.has(o.key) : o.key === shown?.key)).map((o) => o.key));
                  setOpened((all) => all.map((o) => (cleared.has(o.key) ? { ...o, rows: [] } : o)));
                  dropFromTimeline(cleared);
                  setSelected(null);
                }}
              >
                Clear
              </button>
            </div>
            {filter.error && <div className="hint text-bad">The pattern does not read: {filter.error}</div>}
            <div className="chips" role="group" aria-label="Levels shown">
              {LEVELS.filter((l) => levelCounts[l]).map((l) => (
                <button key={l} type="button" className={`chip log-lv-${l}`} aria-pressed={!hidden.has(l)} onClick={() => setHidden((s) => toggle(s, l))}>
                  {l === 'none' ? 'no level' : l} {levelCounts[l]}
                </button>
              ))}
              <span className="hint m-0">
                {rows.length} of {plural(all.length, 'line')}
              </span>
            </div>

            <div
              ref={listRef}
              className="logs-list mt-2"
              role="log"
              aria-label="Log lines"
              tabIndex={0}
              onScroll={(e) => {
                const el = e.currentTarget;
                following.current = el.scrollHeight - el.scrollTop - el.clientHeight < ROW * 2;
                setScroll({ top: el.scrollTop, height: el.clientHeight });
              }}
              onKeyDown={(e) => {
                // up and down move the selection, the list scrolling to keep it in view
                if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
                e.preventDefault();
                const at = selected ? rows.findIndex((r) => r.n === selected.n) : -1;
                const next = Math.max(0, Math.min(rows.length - 1, at < 0 ? rows.length - 1 : at + (e.key === 'ArrowDown' ? 1 : -1)));
                if (!rows[next]) return;
                setSelected(rows[next]);
                const el = e.currentTarget;
                if (next * ROW < el.scrollTop) el.scrollTop = next * ROW;
                else if ((next + 1) * ROW > el.scrollTop + el.clientHeight) el.scrollTop = (next + 1) * ROW - el.clientHeight;
              }}
            >
              <div style={{ height: rows.length * ROW, position: 'relative' }}>
                {rows.slice(first, last).map((r, i) => (
                  <button
                    key={r.n}
                    type="button"
                    className={`log-row ${r.err ? 'log-err' : ''} ${r.sys ? 'log-sys' : ''} ${selected?.n === r.n ? 'on' : ''}`}
                    style={{ top: (first + i) * ROW }}
                    onClick={() => setSelected(selected?.n === r.n ? null : r)}
                  >
                    <span
                      className="log-time"
                      title={r.sys ? 'When it happened' : r.p.ts != null ? 'The time the line says' : r.t != null ? 'The line says no time: the last one its source said' : 'The line says no time: when it arrived'}
                    >
                      {r.p.ts == null && !r.sys ? '≈' : ''}
                      {fmtTime(r.t ?? r.at)}
                    </span>
                    {merged && <span className={`log-src log-c${colorOf(r.src)}`}>{labelOf(r.src)}</span>}
                    {r.sys && <span className="log-lv">notice</span>}
                    {r.p.level && <span className={`log-lv log-lv-${r.p.level}`}>{r.p.level}</span>}
                    {r.pod && <span className="log-pod">{r.pod}</span>}
                    <span className="log-msg">{r.p.message || ' '}</span>
                  </button>
                ))}
              </div>
            </div>
            {selected && (
              <div className="log-detail mt-2" ref={detailRef}>
                <div className="inline">
                  <b>{merged ? labelOf(selected.src) : 'Line'}</b>
                  {selected.pod && <span className="log-pod">{selected.pod}</span>}
                  <span className="hint m-0">
                    {selected.sys ? `a notice about the source, ${new Date(selected.at).toLocaleString()}` : selected.p.ts == null ? `says no time; arrived ${new Date(selected.at).toLocaleString()}` : `says ${new Date(selected.p.ts).toLocaleString()}`}
                  </span>
                  <span className="grow" />
                  <CopyButton text={selected.text} label="Copy line" />
                  <button className="btn-ghost btn-sm" onClick={() => setSelected(null)}>
                    Close
                  </button>
                </div>
                <pre className="cmd-out mt-2">{selected.p.fields ? stringifyJson(parseJson(selected.text.trim()), 2) : selected.text}</pre>
              </div>
            )}
          </>
        )}
      </div>
    </Halves>
  );
}

function toggle(s: Set<string>, k: string): Set<string> {
  const next = new Set(s);
  if (next.has(k)) next.delete(k);
  else next.add(k);
  return next;
}
