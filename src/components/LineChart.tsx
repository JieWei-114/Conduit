import { useMemo, useState } from 'react';
import type { Point } from '../lib/types';
import { zoneOf } from '../lib/feed';

export interface Line {
  label: string;
  points: Point[];
}

const W = 600;
const H = 160;
/** Six colours, then the same six dashed, then dotted: eighteen lines told apart. */
const DASHES = ['', '6 3', '1.5 3'];

/** A number short enough for an axis: 4 significant digits, large ones with a suffix. */
export function fmtNumber(v: number): string {
  if (!Number.isFinite(v)) return String(v);
  return new Intl.NumberFormat('en', { maximumSignificantDigits: 4, notation: Math.abs(v) >= 1e5 ? 'compact' : 'standard' }).format(v);
}

/** A time on the chart: the clock, and the day too when the chart spans more than 12 hours or
 *  crosses midnight (6h and 24h ranges), where the same clock time could be either day. */
function fmtClock(t: number, withDate: boolean): string {
  const clock = new Date(t).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  return withDate ? `${new Date(t).toLocaleDateString([], { month: 'short', day: 'numeric' })} ${clock}` : clock;
}

/** Whether a chart from `t0` to `t1` names the day with its times. */
function needsDate(t0: number, t1: number): boolean {
  return t1 - t0 > 12 * 3600_000 || new Date(t0).toDateString() !== new Date(t1).toDateString();
}

/** A line's points as the runs to draw: split where a value is missing (NaN) or where the time to
 *  the next point is well past the usual step (a scrape that did not happen). */
function runsOf(points: Point[]): Point[][] {
  const steps = points
    .slice(1)
    .map((p, i) => p.t - points[i].t)
    .sort((a, b) => a - b);
  const usual = steps.length ? steps[Math.floor(steps.length / 2)] : 0;
  const runs: Point[][] = [];
  let run: Point[] = [];
  for (const p of points) {
    const prev = run[run.length - 1];
    if (!Number.isFinite(p.v) || (prev && usual > 0 && p.t - prev.t > usual * 2.5)) {
      if (run.length) runs.push(run);
      run = Number.isFinite(p.v) ? [p] : [];
    } else run.push(p);
  }
  if (run.length) runs.push(run);
  return runs;
}

/** The values the y axis spans for lines from `v0` to `v1` (thresholds included): at least 1% of
 *  their size, so a value that barely moves (100.01 to 100.03) is drawn nearly flat rather than
 *  as a wall from the bottom to the top; a flat line at 0 spans ±1. Then 5% of room above and
 *  below, so a line at the top or the bottom is not drawn on the edge. */
export function valueRange(v0: number, v1: number): [number, number] {
  const mid = (v0 + v1) / 2;
  const least = Math.abs(mid) * 0.01 || 2;
  if (v1 - v0 < least) [v0, v1] = [mid - least / 2, mid + least / 2];
  const pad = (v1 - v0) * 0.05;
  return [v0 - pad, v1 + pad];
}

const styleOf = (i: number) => ({ className: `log-c${i % 6}`, dash: DASHES[Math.floor(i / 6) % DASHES.length] });

function Swatch({ i }: { i: number }) {
  const { className, dash } = styleOf(i);
  return (
    <svg className={`chart-swatch ${className}`} viewBox="0 0 16 6" aria-hidden>
      <line x1={0} x2={16} y1={3} y2={3} strokeDasharray={dash || undefined} />
    </svg>
  );
}

/** Lines over time, with a dashed line at each threshold and the values under the pointer (or,
 *  focused, under the arrow keys). `floor`: the least a value can be (a count's 0), so the axis
 *  never reaches below it; `limitLabel` names the dashed line in the legend. */
export function LineChart({ lines, above, below, title, floor, from, limitLabel }: { lines: Line[]; above?: number; below?: number; title: string; floor?: number; from?: number; limitLabel?: string }) {
  const [hover, setHover] = useState<number | null>(null);
  // the values under the cursor are read out only while stepped through with the keys: a pointer
  // moving over the chart would have a screen reader announce every move
  const [keyed, setKeyed] = useState(false);
  const box = useMemo(() => {
    let [t0, t1, v0, v1] = [Infinity, -Infinity, Infinity, -Infinity];
    for (const l of lines)
      for (const p of l.points) {
        if (!Number.isFinite(p.v)) continue;
        t0 = Math.min(t0, p.t);
        t1 = Math.max(t1, p.t);
        v0 = Math.min(v0, p.v);
        v1 = Math.max(v1, p.v);
      }
    if (t0 === Infinity) return null;
    for (const x of [above, below]) if (x != null && Number.isFinite(x)) [v0, v1] = [Math.min(v0, x), Math.max(v1, x)];
    [v0, v1] = valueRange(v0, v1);
    // the room below never goes past what a value can be (a count's 0)
    if (floor != null) v0 = Math.max(floor, v0);
    // a chart read for its size, not its wiggles, starts at `from`
    if (from != null) v0 = Math.min(from, v0);
    if (t0 === t1) [t0, t1] = [t0 - 1, t1 + 1];
    return { t0, t1, v0, v1 };
  }, [lines, above, below, floor, from]);
  /** every time a line has a value at, for the arrow keys to step through */
  const times = useMemo(() => [...new Set(lines.flatMap((l) => l.points.filter((p) => Number.isFinite(p.v)).map((p) => p.t)))].sort((a, b) => a - b), [lines]);
  if (!box)
    return <div className="hint">{lines.some((l) => l.points.length) ? 'Only non-finite values (+Inf, -Inf or NaN): nothing to draw.' : 'No values yet.'}</div>;
  const dated = needsDate(box.t0, box.t1);
  const x = (t: number) => ((t - box.t0) / (box.t1 - box.t0)) * W;
  const y = (v: number) => H - ((v - box.v0) / (box.v1 - box.v0)) * H;
  const at = hover == null ? null : box.t0 + (hover / W) * (box.t1 - box.t0);
  const nearest = (l: Line) => {
    const finite = l.points.filter((p) => Number.isFinite(p.v));
    if (at == null || !finite.length) return null;
    return finite.reduce((a, b) => (Math.abs(b.t - at) < Math.abs(a.t - at) ? b : a));
  };
  const latest = lines
    .map((l) => {
      const p = [...l.points].reverse().find((q) => Number.isFinite(q.v));
      return p ? `${l.label} ${fmtNumber(p.v)}` : null;
    })
    .filter(Boolean)
    .join(', ');
  const step = (dir: number) => {
    if (!times.length) return;
    const now = at ?? (dir > 0 ? -Infinity : Infinity);
    const i = dir > 0 ? times.findIndex((t) => t > now + 1e-6) : times.length - 1 - [...times].reverse().findIndex((t) => t < now - 1e-6);
    const t = times[i < 0 || i >= times.length ? (dir > 0 ? times.length - 1 : 0) : i];
    setHover(x(t));
  };
  return (
    <div className="chart">
      <div className="chart-axis" aria-hidden>
        <span>{fmtNumber(box.v1)}</span>
        <span>{fmtNumber(box.v0)}</span>
      </div>
      <svg
        viewBox={`0 0 ${W} ${H}`}
        preserveAspectRatio="none"
        role="img"
        tabIndex={0}
        aria-label={`${title}. Latest: ${latest || 'none'}. Arrow keys step through the values.`}
        onMouseMove={(e) => {
          const r = e.currentTarget.getBoundingClientRect();
          setKeyed(false);
          setHover(((e.clientX - r.left) / r.width) * W);
        }}
        onMouseLeave={() => setHover(null)}
        onFocus={() => hover == null && times.length && setHover(x(times[times.length - 1]))}
        onBlur={() => {
          setHover(null);
          setKeyed(false);
        }}
        onKeyDown={(e) => {
          setKeyed(true);
          const keys: Record<string, () => void> = {
            ArrowLeft: () => step(-1),
            ArrowRight: () => step(1),
            Home: () => times.length && setHover(x(times[0])),
            End: () => times.length && setHover(x(times[times.length - 1])),
            Escape: () => setHover(null),
          };
          if (keys[e.key]) {
            e.preventDefault();
            keys[e.key]();
          }
        }}
      >
        {[above, below].map((v, i) =>
          v != null && Number.isFinite(v) ? <line key={i} className="chart-line-limit" x1={0} x2={W} y1={y(v)} y2={y(v)} vectorEffect="non-scaling-stroke" /> : null,
        )}
        {lines.map((l, i) => {
          const { className, dash } = styleOf(i);
          return runsOf(l.points).map((run, j) => (
            <polyline
              key={`${i}-${j}`}
              className={`${run.length === 1 ? 'chart-dot' : 'chart-series'} ${className}`}
              // a point on its own is drawn as a zero-length line with round caps: a dot
              points={(run.length === 1 ? [run[0], run[0]] : run).map((p) => `${x(p.t).toFixed(1)},${y(p.v).toFixed(1)}`).join(' ')}
              strokeDasharray={run.length > 1 && dash ? dash : undefined}
              vectorEffect="non-scaling-stroke"
            />
          ));
        })}
        {hover != null && <line className="chart-cross" x1={hover} x2={hover} y1={0} y2={H} vectorEffect="non-scaling-stroke" />}
      </svg>
      <div className="chart-foot">
        <span>{fmtClock(box.t0, dated)}</span>
        {at != null ? (
          <span className="chart-values" aria-live={keyed ? 'polite' : undefined}>
            {fmtClock(at, dated)} <span className="faint">{zoneOf(new Date(at))}</span>
            {lines.map((l, i) => {
              const p = nearest(l);
              return p ? (
                <span key={i} className={styleOf(i).className}>
                  {' '}
                  {lines.length > 1 && <Swatch i={i} />}
                  {lines.length > 1 ? `${l.label} ` : ''}
                  {fmtNumber(p.v)}
                </span>
              ) : null;
            })}
          </span>
        ) : (
          <span className="chart-legend">
            {lines.length > 1 &&
              lines.map((l, i) => (
                <span key={i} className={styleOf(i).className}>
                  <Swatch i={i} /> {l.label}{' '}
                </span>
              ))}
            {limitLabel &&
              [above, below].map((v, i) =>
                v != null && Number.isFinite(v) ? (
                  <span key={`limit-${i}`}>
                    <svg className="chart-swatch" viewBox="0 0 16 6" aria-hidden>
                      <line className="chart-line-limit" x1={0} x2={16} y1={3} y2={3} style={{ stroke: 'var(--bad)' }} />
                    </svg>{' '}
                    {limitLabel} {fmtNumber(v)}
                  </span>
                ) : null,
              )}
          </span>
        )}
        <span>{fmtClock(box.t1, dated)}</span>
      </div>
    </div>
  );
}
