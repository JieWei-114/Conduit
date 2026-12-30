import { Halves } from '../../components/Fold';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useFlash } from '../../hooks/useFlash';
import { Empty, PanelHead, SavedStart, Section } from '../../components/ui';
import { SecretField } from '../../components/SecretField';
import { type Line } from '../../components/LineChart';
import { History, capWithin, quantilesOver, rates, seriesKey, type KeptSeries } from './metricsMath';
import { ChartCard, MetricList, PromqlView, isBucketOf, labelText, valueOf, type Chart, type NewChart } from './MetricsViews';
import { RegisteredCommandPicker, SavedBar, loadJson, placeholders, useRegistered, useSavedSources } from '../../components/SavedSources';
import { plural } from '../../lib/text';

const LS_SOURCES = 'conduit.metrics.sources.v1';
const LS_FORM = 'conduit.metrics.form.v1';
/** The charts of the source last scraped (what they draw and their lines to watch, not the
 *  values), brought back when that source is started again after a reload. */
const LS_CHARTS = 'conduit.metrics.charts.v1';
/** How long a scrape's values are kept: an hour. */
const KEEP_MS = 60 * 60 * 1000;
const EVERY = ['1', '2', '5', '10', '30', '60'];
/** A Prometheus server is queried at most every 5 s, so Live offers no less. */
const LIVE_EVERY = ['5', '10', '30', '60'];
const QUANTILES = [0.5, 0.95, 0.99];
/** A quantile chart describes the observations of the last minute at each scrape. */
const QUANTILE_WINDOW_MS = 60_000;

type Kind = 'endpoint' | 'prometheus' | 'command';

interface Form {
  kind: Kind;
  url: string;
  token: string;
  command: string;
  params: Record<string, string>;
  /** seconds between scrapes */
  every: string;
  /** a Prometheus source's last query and its range in minutes, kept with it */
  promql: string;
  range: number;
}

interface Sample {
  name: string;
  labels: Record<string, string>;
  value: number | string;
}

const BLANK: Form = {
  kind: 'endpoint',
  url: '',
  token: '',
  command: '',
  params: {},
  every: '5',
  promql: '',
  range: 60,
};

/** What a scrape reads, without how often: the same source scraped at another interval keeps its
 *  history and charts. */
const sourceKey = (f: Form) => JSON.stringify([f.kind, f.url.trim(), f.token, f.command, f.params]);
/** Scrapes kept for an interval: an hour's worth. */
const capFor = (every: string) => Math.ceil(KEEP_MS / (Math.max(1, Number(every) || 5) * 1000)) + 1;
/** The memory the series not charted may take: what fits of the hour is kept (a large endpoint
 *  scraped often keeps less, and the panel says how much). Charted series always keep the hour. */
const BROWSE_BUDGET = 128 << 20;

/** A span of time in words: "13 min", "45 s", "1 h". */
function span(ms: number): string {
  if (ms >= KEEP_MS) return '1 h';
  return ms >= 60_000 ? `${Math.round(ms / 60_000)} min` : `${Math.round(ms / 1000)} s`;
}

export default function MetricsPanel() {
  // a source's query is part of it, but changing it does not make it another source: "AI can
  // read" stays when it is saved again
  const sources = useSavedSources<Form>(LS_SOURCES, BLANK, ['promql', 'range']);
  const { saved, setPicked } = sources;
  const [form, setForm] = useState<Form>(() => ({
    ...BLANK,
    ...loadJson(LS_FORM, {}),
    token: '',
  }));
  // a draft an earlier Conduit kept with its token: written back without it
  useEffect(() => {
    const draft = loadJson<Partial<Form> | null>(LS_FORM, null);
    if (draft?.token) localStorage.setItem(LS_FORM, JSON.stringify({ ...draft, token: '' }));
  }, []);
  const [running, setRunning] = useState<Form | null>(null);
  const [error, setError] = useState('');
  const [families, setFamilies] = useState<Record<string, { type: string; help: string }>>({});
  // the scrapes, outside React's state: a fixed-size ring that each scrape writes in place
  // every series, for as long as the budget allows
  const hist = useRef<History | null>(null);
  // the series charts draw, for the whole hour
  const chartHist = useRef<History | null>(null);
  const histSource = useRef('');
  const [version, setVersion] = useState(0);
  const [lastAt, setLastAt] = useState(0);
  /** the view of the source last started, kept after Stop */
  const [shown, setShown] = useState<Kind | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [search, setSearch] = useState('');
  const [charts, setCharts] = useState<Chart[]>([]);
  const [flashMsg, flash] = useFlash();
  /** each Prometheus connection: a new one starts the PromQL view afresh */
  const [connection, setConnection] = useState(0);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const seq = useRef(0);

  const registered = useRegistered();
  const chosen = registered.find((c) => c.name === form.command);
  const params = chosen ? placeholders(chosen.command) : [];
  const missing = form.kind === 'command' ? params.filter((p) => !(form.params[p] ?? '').length) : [];
  const ready = form.kind === 'command' ? !!chosen && missing.length === 0 : !!form.url.trim();

  const set = <K extends keyof Form>(k: K, v: Form[K]) =>
    setForm((f) => {
      const next = { ...f, [k]: v };
      // the draft keeps no token: a credential lives only in a saved source (the Keychain)
      localStorage.setItem(LS_FORM, JSON.stringify({ ...next, token: '' }));
      return next;
    });
  // each kind's URL, kept while another kind is picked: a /metrics URL is not a Prometheus server's
  const urls = useRef<Partial<Record<Kind, string>>>({});
  /** Pick another kind of source: the URL becomes the one last written for that kind. */
  const switchKind = (k: Kind) => {
    if (k === form.kind) return;
    if (form.kind !== 'command') urls.current[form.kind] = form.url;
    setForm((f) => {
      const next = { ...f, kind: k, url: k === 'command' ? f.url : (urls.current[k] ?? '') };
      localStorage.setItem(LS_FORM, JSON.stringify({ ...next, token: '' }));
      return next;
    });
  };
  const save = (name: string) => {
    sources.save(name, form);
    flash(`Saved "${name}"`);
  };

  const post = (path: string, body: unknown) =>
    fetch(path, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    })
      .then((r) => r.json())
      .catch((e) => ({
        ok: false,
        error: `Conduit's server did not answer (${e?.message ?? e})`,
      }));

  // ---------- scraping ----------

  const scrapeOnce = async (src: Form, run: number) => {
    const began = Date.now();
    const r = await post('/api/metrics/scrape', { source: src });
    if (run !== seq.current) return;
    if (!r.ok) {
      setError(r.error);
    } else {
      setError('');
      setFamilies(r.families ?? {});
      setLastAt(r.at);
      const samples = (r.samples as Sample[]).map((x) => ({ name: x.name, labels: x.labels, v: valueOf(x.value) }));
      const h = hist.current;
      if (h) {
        h.add(r.at, samples, KEEP_MS);
        // as many scrapes as the budget holds for this many series (changed only when it is well
        // off, since a resize copies every series)
        const fits = capWithin(BROWSE_BUDGET, h.series.size, capFor(src.every));
        if (fits < h.cap || fits > h.cap * 1.25) h.resize(fits);
      }
      const wanted = chartedRef.current;
      chartHist.current?.add(r.at, wanted.size ? samples.filter((x) => wanted.has(seriesKey(x.name, x.labels))) : [], KEEP_MS);
      setVersion((v) => v + 1);
    }
    // every N seconds from when each scrape began, as Prometheus scrapes, not N seconds after the
    // last one ended; a scrape slower than N starts the next at once
    const every = Math.max(1, Number(src.every) || 5) * 1000;
    timer.current = setTimeout(() => void scrapeOnce(src, run), Math.max(0, began + every - Date.now()));
  };

  // a saved source started with one click: started once the form holds it
  const [startNext, setStartNext] = useState(0);
  useEffect(() => {
    if (startNext) void start();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [startNext]);

  const start = async () => {
    if (!ready || connecting) return;
    stop();
    const src = {
      ...form,
      params: Object.fromEntries(params.map((p) => [p, form.params[p] ?? ''])),
    };
    setError('');
    setShown(src.kind);
    if (src.kind === 'prometheus') {
      // a query of `1` says whether the URL is a Prometheus server that answers
      const run = ++seq.current;
      // now, not when it answers: a query may be typed meanwhile
      setConnection((n) => n + 1);
      setConnecting(true);
      const r = await post('/api/metrics/query', { source: src, query: '1' });
      setConnecting(false);
      if (run !== seq.current) return;
      if (!r.ok) {
        setError(r.error);
        return;
      }
      setRunning(src);
      return;
    }
    const key = sourceKey(src);
    if (hist.current && chartHist.current && histSource.current === key) {
      hist.current.resize(capWithin(BROWSE_BUDGET, hist.current.series.size, capFor(src.every)));
      chartHist.current.resize(capFor(src.every));
    } else {
      hist.current = new History(capFor(src.every));
      chartHist.current = new History(capFor(src.every));
      histSource.current = key;
      setFamilies({});
      setLastAt(0);
      const kept = loadJson<{ source?: string; charts?: Chart[] }>(LS_CHARTS, {});
      setCharts(kept.source === key && Array.isArray(kept.charts) ? kept.charts : []);
      setReloaded(null);
      setVersion((v) => v + 1);
    }
    setRunning(src);
    void scrapeOnce(src, ++seq.current);
  };
  const stop = () => {
    seq.current++;
    clearTimeout(timer.current);
    setRunning(null);
    setConnecting(false);
  };
  useEffect(() => () => clearTimeout(timer.current), []);
  // another kind of source in the form (picked, or a saved one opened): what ran stops, since the
  // right side and the action bar (Stop, the PromQL view, the hint) describe the form's source
  useEffect(() => {
    if (!shown || shown === form.kind) return;
    stop();
    setShown(null);
    setError('');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [form.kind]);

  // ---------- the browser ----------

  /** How much of the hour the series not charted keep, when the budget holds less than all of it. */
  const every = Number((running ?? form).every) || 5;
  const keptSpan = hist.current && hist.current.cap < capFor(String(every)) ? span((hist.current.cap - 1) * every * 1000) : '';

  /** Each family's name, with a histogram's or summary's `_bucket`, `_sum`, `_count` under it.
   *  `_created` (when a counter started, as a timestamp) is not a value to watch, so it is left
   *  out. */
  const listed = useMemo(() => {
    const byFamily = new Map<string, [string, KeptSeries][]>();
    for (const entry of hist.current?.series ?? []) {
      const name = entry[1].name;
      const base = name.replace(/_(bucket|sum|count|total|created)$/, '');
      if (name.endsWith('_created') && base !== name && (families[base] || !families[name])) continue;
      const fam = families[name] ? name : families[base] ? base : name;
      const list = byFamily.get(fam);
      if (list) list.push(entry);
      else byFamily.set(fam, [entry]);
    }
    return [...byFamily.entries()].filter(([name]) => !search || name.toLowerCase().includes(search.toLowerCase())).sort(([a], [b]) => a.localeCompare(b));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version, families, search]);

  const familyOf = (name: string) => families[name] ?? families[name.replace(/_(bucket|sum|count|total)$/, '')];
  const typeOf = (name: string) => familyOf(name)?.type ?? '';
  /** A counter, or a histogram's or summary's `_sum` / `_count`, which only ever go up too. */
  const isCounter = (name: string) => {
    const type = typeOf(name);
    return type === 'counter' || /_total$/.test(name) || ((type === 'histogram' || type === 'summary') && /_(sum|count)$/.test(name));
  };

  /** The series the charts draw: a chart's series, a quantile chart's buckets. */
  const chartedRef = useRef<Set<string>>(new Set());
  useEffect(() => {
    const h = hist.current;
    const keys = new Set<string>();
    for (const c of charts) {
      if (c.kind === 'series') keys.add(c.key);
      else for (const [key, k] of h?.series ?? []) if (isBucketOf(c, k)) keys.add(key);
    }
    chartedRef.current = keys;
    // a newly charted series starts with what browsing kept of it; one no longer charted goes
    const ch = chartHist.current;
    if (!ch || !h) return;
    let adopted = false;
    for (const key of keys) {
      const k = h.series.get(key);
      if (k && !ch.series.has(key)) {
        ch.adopt(key, k.name, k.labels, h.points(key));
        adopted = true;
      }
    }
    for (const key of [...ch.series.keys()]) if (!keys.has(key)) ch.series.delete(key);
    // drawn now rather than at the next scrape (a minute away at the slowest)
    if (adopted) setVersion((v) => v + 1);
  }, [charts, version]);

  useEffect(() => {
    if (!histSource.current) return;
    try {
      localStorage.setItem(LS_CHARTS, JSON.stringify({ source: histSource.current, charts }));
    } catch {
      /* storage full or off: the charts are simply not brought back */
    }
  }, [charts]);
  // after a reload: what was not kept, and what Start brings back
  const [reloaded, setReloaded] = useState<number | null>(() => {
    const kept = loadJson<{ charts?: Chart[] }>(LS_CHARTS, {});
    return Array.isArray(kept.charts) && kept.charts.length ? kept.charts.length : null;
  });

  const addChart = (c: NewChart) => setCharts((cs) => [...cs, { ...c, id: Date.now() + Math.random() } as Chart]);
  const setLimit = (id: number, k: 'above' | 'below', v: string) => setCharts((cs) => cs.map((c) => (c.id === id ? { ...c, [k]: v } : c)));

  const linesOf = (c: Chart): { title: string; lines: Line[] } => {
    const h = chartHist.current;
    const since = lastAt - KEEP_MS;
    if (c.kind === 'series') {
      const k = h?.series.get(c.key);
      const title = k ? `${k.name}${labelText(k.labels)}${c.rate ? ' per second' : ''}` : c.key;
      const points = h ? h.points(c.key, since) : [];
      return {
        title,
        lines: k ? [{ label: title, points: c.rate ? rates(points) : points }] : [],
      };
    }
    // at each scrape, the quantiles of what was observed over the minute before it; the bucket
    // series line up by scrape, so one that was missed is a gap rather than a shifted value
    const buckets = [...(h?.series ?? [])]
      .filter(([, k]) => isBucketOf(c, k))
      .map(([key, k]) => ({
        le: valueOf(k.labels.le),
        points: h!.points(key, since),
      }));
    const window = Math.max(1, Math.round(QUANTILE_WINDOW_MS / (Math.max(1, Number(running?.every ?? form.every) || 5) * 1000)));
    const lines = QUANTILES.map((q) => ({
      label: `p${q * 100}`,
      points: quantilesOver(q, buckets, window),
    }));
    return {
      title: `${c.base}${labelText(c.group)} p50 / p95 / p99 over the last minute`,
      lines,
    };
  };

  const prometheus = form.kind === 'prometheus';
  const everyOptions = prometheus ? LIVE_EVERY : EVERY;

  return (
    <Halves>
      <div className="left">
        <PanelHead
          title="Metrics"
          tagline="Scrape a service's Prometheus /metrics, query a Prometheus server with PromQL, or chart the numbers a registered command prints (kubectl top pods). Counters as rates, histograms as quantiles, a line to watch."
        />

        <SavedBar
          sources={sources}
          canSave={() => (ready ? null : 'Fill in the source first')}
          onSave={save}
          onOpen={(f) => setForm(f)}
          onMessage={flash}
          aiHint={(s) =>
            s.aiRead
              ? `The assistant may read "${s.name}" (scraping or querying it itself) and wait for a value to cross a line; what it reads goes to its provider, secrets masked.`
              : 'The assistant cannot read this source.'
          }
        />
        {flashMsg && <div className="toast">{flashMsg}</div>}

        <Section title="Source">
          <div className="seg seg-sm" role="group" aria-label="Kind of source">
            {(
              [
                ['endpoint', 'Endpoint', "A service's Prometheus /metrics URL"],
                ['prometheus', 'Prometheus', 'A Prometheus server, for PromQL'],
                ['command', 'Command', 'A registered command that prints numbers'],
              ] as const
            ).map(([id, label, title]) => (
              <button key={id} type="button" title={title} className={form.kind === id ? 'on' : ''} aria-pressed={form.kind === id} onClick={() => switchKind(id)}>
                {label}
              </button>
            ))}
          </div>
          {form.kind !== 'command' ? (
            <>
              <label htmlFor="met-url">{form.kind === 'endpoint' ? 'Metrics URL' : 'Prometheus URL'}</label>
              <input
                id="met-url"
                className="mono"
                value={form.url}
                spellCheck={false}
                placeholder={form.kind === 'endpoint' ? 'http://localhost:9100/metrics' : 'http://localhost:9090'}
                onChange={(e) => set('url', e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && void start()}
              />
              <label htmlFor="met-token">Bearer token (optional)</label>
              <SecretField secret id="met-token" value={form.token} onChange={(v) => set('token', v)} onEnter={() => void start()} />
            </>
          ) : (
            <RegisteredCommandPicker
              id="met"
              registered={registered}
              command={form.command}
              onCommand={(c) => set('command', c)}
              values={form.params}
              onValue={(p, v) => set('params', { ...form.params, [p]: v })}
              onEnter={() => void start()}
              example={
                <>
                  Register one in the Commands panel that runs once, for example <code>kubectl top pods -n {'{{ns}}'}</code>: a table with a header, or Prometheus' text.
                </>
              }
            />
          )}
          <label htmlFor="met-every">{prometheus ? 'Live queries every' : 'Scrape every'}</label>
          <select id="met-every" value={prometheus && Number(form.every) < 5 ? '5' : form.every} onChange={(e) => set('every', e.target.value)}>
            {everyOptions.map((s) => (
              <option key={s} value={s}>
                {s} s
              </option>
            ))}
          </select>
        </Section>

        <div className="action-bar">
          {running ? (
            <button className="btn-secondary" onClick={stop}>
              Stop
            </button>
          ) : (
            <button className="btn-primary" disabled={!ready || connecting} onClick={() => void start()}>
              {prometheus ? (connecting ? 'Connecting…' : 'Connect') : 'Start'}
            </button>
          )}
          <span className="hint">
            {running
              ? running.kind === 'prometheus'
                ? 'Write PromQL on the right.'
                : `Scraping every ${running.every} s; keeping the last ${keptSpan || 'hour'}${keptSpan ? ' (charts keep the hour)' : ''}.`
              : !ready
                ? form.kind === 'command'
                  ? chosen
                    ? `Fill in ${missing.join(', ')}.`
                    : 'Pick a registered command first.'
                  : 'Write the URL first.'
                : prometheus
                  ? 'Then query it with PromQL.'
                  : 'Scrapes it again and again, charting what you pick.'}
          </span>
        </div>
      </div>

      <div className="right">
        {reloaded != null && !running && (
          <div className="hint m-0 inline" role="note">
            <span className="grow">
              Not kept across the reload: the values scraped before it (they were in memory only). Start the same source again and its{' '}
              {reloaded === 1 ? 'chart comes' : `${reloaded} charts come`} back with their lines to watch.
            </span>
            <button className="btn-ghost btn-sm" onClick={() => setReloaded(null)}>
              Dismiss
            </button>
          </div>
        )}
        {error && (
          <div className="status bad">
            <span role="status">{error}</span>
          </div>
        )}
        {!running && !connecting && !shown && saved.length > 0 ? (
          <SavedStart
            title="No metrics yet"
            what="sources"
            action="Start"
            items={saved.map((s) => ({ name: s.name, hint: s.kind === 'command' ? s.command : s.url }))}
            onOpen={(name) => {
              const s = saved.find((x) => x.name === name);
              if (!s) return;
              setPicked(name);
              setForm(sources.formOf(s));
              setStartNext((n) => n + 1);
            }}
          />
        ) : !running && !connecting && !shown ? (
          <Empty
            title="No metrics yet"
            hint={
              <>
                Point it at a service's <code>/metrics</code> (for example <code>http://localhost:9100/metrics</code>) and press <kbd>Start</kbd>, or at a Prometheus server to query it with PromQL.
              </>
            }
          />
        ) : (running?.kind ?? shown) === 'prometheus' ? (
          <PromqlView
            key={connection}
            source={running}
            every={Number((running ?? form).every) || 5}
            promql={form.promql}
            range={form.range}
            onPromql={(q) => set('promql', q)}
            onRange={(m) => set('range', m)}
            post={post}
          />
        ) : (
          <>
            <div className="inline">
              <span className="hint m-0">
                {[
                  running ? '' : 'Stopped',
                  lastAt
                    ? `last scrape ${new Date(lastAt).toLocaleTimeString()} · ${(hist.current?.series.size ?? 0).toLocaleString('en')} series${keptSpan ? ` · the last ${keptSpan} kept (charts keep the hour)` : ''}`
                    : running
                      ? 'Scraping…'
                      : '',
                ]
                  .filter(Boolean)
                  .join(' · ')
                  .replace(/^l/, 'L')}
              </span>
            </div>
            {charts.map((c) => {
              const { title, lines } = linesOf(c);
              return (
                <ChartCard
                  key={c.id}
                  id={`c${c.id}`}
                  title={title}
                  lines={lines}
                  above={c.above}
                  below={c.below}
                  onLimit={(k, v) => setLimit(c.id, k, v)}
                  extra={
                    <button className="btn-ghost btn-sm" aria-label={`Remove the chart of ${title}`} onClick={() => setCharts((cs) => cs.filter((x) => x.id !== c.id))}>
                      Remove
                    </button>
                  }
                />
              );
            })}
            <div className="logs-bar">
              <input aria-label="Metrics with" placeholder="Metrics with…" value={search} spellCheck={false} onChange={(e) => setSearch(e.target.value)} />
              <span className="hint m-0">{plural(listed.length, 'metric')}</span>
            </div>
            <MetricList key={histSource.current} listed={listed} families={families} typeOf={typeOf} isCounter={isCounter} hist={hist.current} onChart={addChart} />
          </>
        )}
      </div>
    </Halves>
  );
}
