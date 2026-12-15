import { useEffect, useRef, useState, type ReactNode } from 'react';
import { LineChart, fmtNumber, type Line } from '../../components/LineChart';
import { rates, type History, type KeptSeries, type Labels } from './metricsMath';

/** The Metrics panel's views: a chart card with its lines to watch, the PromQL view, and the list
 *  of what a scrape found. The panel keeps the source, the scraping and the history. */

/** Series rows of an opened metric shown at a time; more on request. */
const ROWS_STEP = 200;
/** PromQL results charted at once; the rest are counted in a note. */
const MAX_QUERIED = 20;
const RANGES: [string, number][] = [
  ['15m', 15],
  ['1h', 60],
  ['6h', 360],
  ['24h', 1440],
];

/** What a chart draws: one series (as is, or a counter's rate), or a histogram's quantiles. */
export type Chart =
  | {
      id: number;
      kind: 'series';
      key: string;
      rate: boolean;
      above?: string;
      below?: string;
    }
  | {
      id: number;
      kind: 'quantiles';
      base: string;
      group: Labels;
      above?: string;
      below?: string;
    };

/** A chart before it has an id: `Omit` taken from each kind of chart on its own. */
export type NewChart = Chart extends infer C ? (C extends Chart ? Omit<C, 'id'> : never) : never;

export function labelText(l: Labels): string {
  const parts = Object.entries(l).map(([k, v]) => `${k}="${v}"`);
  return parts.length ? `{${parts.join(', ')}}` : '';
}

const num = (s?: string) => (s == null || s.trim() === '' || !Number.isFinite(Number(s)) ? undefined : Number(s));
export const valueOf = (v: number | string) => (typeof v === 'number' ? v : v === '+Inf' ? Infinity : v === '-Inf' ? -Infinity : Number(v));

/** Whether a kept series is one of the buckets a quantile chart of `base` and `group` reads: its
 *  labels are exactly the group's and `le`. A bucket with more labels belongs to a finer group. */
export function isBucketOf(c: { base: string; group: Labels }, k: KeptSeries): boolean {
  return k.name === `${c.base}_bucket` && Object.entries(c.group).every(([n, v]) => k.labels[n] === v) && Object.keys(k.labels).length === Object.keys(c.group).length + 1;
}

/** Every line whose latest value is past a line to watch, with by how much; null when none is. */
function crossed(lines: Line[], above?: string, below?: string): string | null {
  const a = num(above);
  const b = num(below);
  const out: string[] = [];
  for (const l of lines) {
    const v = l.points[l.points.length - 1]?.v;
    if (v == null || !Number.isFinite(v)) continue;
    if (a != null && v > a) out.push(`${l.label} is ${fmtNumber(v)}, ${fmtNumber(v - a)} above ${a}`);
    else if (b != null && v < b) out.push(`${l.label} is ${fmtNumber(v)}, ${fmtNumber(b - v)} below ${b}`);
  }
  return out.length ? out.join(' · ') : null;
}

/** A chart with its title, its lines to watch (Above, Below) and what else it offers on the right,
 *  red while a line is past one of them. */
export function ChartCard({
  id,
  title,
  lines,
  above,
  below,
  onLimit,
  extra,
  empty,
  foot,
}: {
  id: string;
  title: string;
  lines: Line[];
  above?: string;
  below?: string;
  onLimit: (k: 'above' | 'below', v: string) => void;
  extra?: ReactNode;
  /** said instead of the chart (a query that returned nothing) */
  empty?: ReactNode;
  /** said under the chart */
  foot?: ReactNode;
}) {
  const alert = crossed(lines, above, below);
  // a value that is not a number draws no line: said under the chart's head, rather than ignored
  const bad = (v?: string) => !!v?.trim() && num(v) === undefined;
  const badLimits = [bad(above) && 'Above', bad(below) && 'Below'].filter(Boolean) as string[];
  const limit = (k: 'above' | 'below', label: string, v?: string) => (
    <>
      <label htmlFor={`${id}-${k}`}>{label}</label>
      <input
        id={`${id}-${k}`}
        inputMode="decimal"
        value={v ?? ''}
        aria-invalid={bad(v) || undefined}
        aria-describedby={bad(v) ? `${id}-limits` : undefined}
        onChange={(e) => onLimit(k, e.target.value)}
      />
    </>
  );
  return (
    <div className={`chart-card mt-2 ${alert ? 'chart-alert' : ''}`}>
      <div className="chart-head">
        <b className="mono chart-title">{title}</b>
        <span className="chart-tools">
          {limit('above', 'Above', above)}
          {limit('below', 'Below', below)}
          {extra}
        </span>
      </div>
      {badLimits.length > 0 && (
        <div id={`${id}-limits`} className="hint text-bad m-0" role="note">
          {badLimits.join(' and ')} {badLimits.length > 1 ? 'are' : 'is'} not a number (for example 0.5, 200 or -3): no line is drawn.
        </div>
      )}
      {alert && <div className="text-bad">{alert}</div>}
      {empty ?? <LineChart title={title} lines={lines} above={num(above)} below={num(below)} />}
      {foot}
    </div>
  );
}

type Post = (path: string, body: unknown) => Promise<any>;

/** PromQL on a connected Prometheus server: the query, its range, Run and Live, and the chart of
 *  its last answer. A failed run keeps the last chart and says why above it. */
export function PromqlView<S>({
  source,
  every,
  promql,
  range,
  onPromql,
  onRange,
  post,
}: {
  /** the server, while connected */
  source: S | null;
  /** seconds between Live runs */
  every: number;
  promql: string;
  range: number;
  onPromql: (q: string) => void;
  onRange: (minutes: number) => void;
  post: Post;
}) {
  const [live, setLive] = useState(false);
  const [queried, setQueried] = useState<{ query: string; lines: Line[]; total: number } | null>(null);
  const [error, setError] = useState('');
  const [limits, setLimits] = useState<{ above?: string; below?: string }>({});
  const seq = useRef(0);

  // disconnected: nothing runs again, and an answer on its way is dropped
  useEffect(() => {
    if (source) return;
    setLive(false);
    seq.current++;
  }, [source]);

  const run = async () => {
    if (!source || !promql.trim()) return;
    const end = Date.now() / 1000;
    const start = end - range * 60;
    const query = promql;
    // a slower, older answer never replaces a newer one
    const n = ++seq.current;
    const r = await post('/api/metrics/query', {
      source,
      query,
      start,
      end,
      step: Math.max(15, Math.round((range * 60) / 240)),
    });
    if (n !== seq.current) return;
    if (!r.ok) {
      setError(r.error);
      return;
    }
    setError('');
    const series = r.series as { labels: Labels; points: [number, number | string][] }[];
    setQueried({
      query,
      total: series.length,
      lines: series.slice(0, MAX_QUERIED).map((s) => ({
        label: labelText(s.labels) || query,
        points: s.points.map(([t, v]) => ({ t: t * 1000, v: valueOf(v) })),
      })),
    });
  };
  const runNow = useRef(run);
  runNow.current = run;

  useEffect(() => {
    if (!live || !source) return;
    // Prometheus is not asked more often than every 5 s, whatever the interval says
    const t = setInterval(() => void runNow.current(), Math.max(5, every) * 1000);
    return () => clearInterval(t);
  }, [live, source, every]);

  // a new range redraws what is charted over it, without waiting for Run
  const ranOnce = useRef(false);
  ranOnce.current = !!queried;
  useEffect(() => {
    if (ranOnce.current) void runNow.current();
  }, [range]);

  return (
    <>
      <div className="logs-bar">
        <input
          className="mono"
          aria-label="PromQL"
          placeholder='rate(http_requests_total{code=~"5.."}[5m])'
          value={promql}
          spellCheck={false}
          onChange={(e) => onPromql(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && void run()}
        />
        <div className="seg seg-sm" role="group" aria-label="Range">
          {RANGES.map(([label, m]) => (
            <button key={label} type="button" className={range === m ? 'on' : ''} aria-pressed={range === m} onClick={() => onRange(m)}>
              {label}
            </button>
          ))}
        </div>
        <button className="btn-primary btn-sm" disabled={!source || !promql.trim()} onClick={() => void run()}>
          Run
        </button>
        <label className="check" title={`Run it again every ${Math.max(5, every)} s`}>
          <input type="checkbox" checked={live} disabled={!source} onChange={(e) => setLive(e.target.checked)} />
          Live
        </label>
      </div>
      {error && (
        <div className="status bad mt-2">
          <span role="status">
            {error}
            {queried ? (live ? ' · the chart below is from the last run that worked; Live tries again' : ' · the chart below is from the last run that worked') : ''}
          </span>
        </div>
      )}
      {queried && (
        <ChartCard
          id="prom"
          title={queried.query}
          lines={queried.lines}
          above={limits.above}
          below={limits.below}
          onLimit={(k, v) => setLimits((l) => ({ ...l, [k]: v }))}
          empty={queried.lines.length === 0 ? <div className="hint">The query returned no series.</div> : undefined}
          foot={
            queried.total > queried.lines.length && (
              <div className="hint">
                Charting {queried.lines.length} of the {queried.total} series it returned; narrow the query (by a label, or with <code>topk</code>) to see the others.
              </div>
            )
          }
        />
      )}
    </>
  );
}

/** What the scrapes found, by family: each opened to its series with their latest value (a
 *  counter's rate) and a Chart button, a histogram's label groups to chart as quantiles. */
export function MetricList({
  listed,
  families,
  typeOf,
  isCounter,
  hist,
  onChart,
}: {
  listed: [string, [string, KeptSeries][]][];
  families: Record<string, { type: string; help: string }>;
  typeOf: (name: string) => string;
  isCounter: (name: string) => boolean;
  hist: History | null;
  onChart: (c: NewChart) => void;
}) {
  const [open, setOpen] = useState<string | null>(null);
  const [rowsShown, setRowsShown] = useState(ROWS_STEP);
  return (
    <div className="met-list mt-2" role="list" aria-label="Metrics">
      {listed.map(([name, series]) => {
        const type = typeOf(name);
        const histogram = type === 'histogram';
        return (
          <div key={name} role="listitem" className="met-item">
            <button
              type="button"
              className="met-head"
              aria-expanded={open === name}
              onClick={() => {
                setOpen(open === name ? null : name);
                setRowsShown(ROWS_STEP);
              }}
            >
              <span className="mono">{name}</span>
              {type && <span className="badge">{type}</span>}
              <span className="faint">{series.length.toLocaleString('en')} series</span>
            </button>
            {families[name]?.help && <div className="hint m-0">{families[name].help}</div>}
            {open === name && (
              <div className="met-series">
                {histogram &&
                  groupsOf(name, series).map((g) => (
                    <div key={JSON.stringify(g)} className="inline">
                      <span className="mono grow">
                        {name}
                        {labelText(g)}
                      </span>
                      <button className="btn-ghost btn-sm" onClick={() => onChart({ kind: 'quantiles', base: name, group: g })}>
                        Chart p50 / p95 / p99
                      </button>
                    </div>
                  ))}
                {(() => {
                  const rows = series.filter(([, s]) => !(histogram && s.name.endsWith('_bucket')));
                  const shownRows = rows.slice(0, rowsShown);
                  return (
                    <>
                      {shownRows.map(([key, s]) => {
                        const counter = isCounter(s.name);
                        const last = hist?.last(key);
                        const r = counter ? rates(hist?.points(key).slice(-2) ?? [])[0]?.v : undefined;
                        return (
                          <div key={key} className="inline">
                            <span className="mono grow">
                              {s.name}
                              {labelText(s.labels)}
                            </span>
                            <span className="mono">{last != null && Number.isNaN(last) ? 'NaN' : counter ? (r != null && Number.isFinite(r) ? `${fmtNumber(r)}/s` : '') : last != null ? fmtNumber(last) : ''}</span>
                            <button className="btn-ghost btn-sm" onClick={() => onChart({ kind: 'series', key, rate: counter })}>
                              Chart
                            </button>
                          </div>
                        );
                      })}
                      {rows.length > shownRows.length && (
                        <button className="btn-ghost btn-sm" onClick={() => setRowsShown((n) => n + ROWS_STEP)}>
                          Show {Math.min(ROWS_STEP, rows.length - shownRows.length)} more of {rows.length}
                        </button>
                      )}
                    </>
                  );
                })()}
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}

/** A histogram's label groups (its labels without `le`), from its `_bucket` series. */
function groupsOf(base: string, series: [string, KeptSeries][]): Labels[] {
  const groups = new Map<string, Labels>();
  for (const [, s] of series)
    if (s.name === `${base}_bucket`) {
      const { le: _le, ...rest } = s.labels;
      groups.set(JSON.stringify(rest), rest);
    }
  return [...groups.values()];
}
