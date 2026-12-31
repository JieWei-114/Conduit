import { useState } from 'react';
import { CopyButton } from '../../components/AttemptLog';
import { Icon } from '../../components/Icon';
import { Empty, Section } from '../../components/ui';
import { plural } from '../../lib/text';

type Row = Record<string, unknown>;

/** What Preview changes came to. */
export interface Tried {
  verb: string;
  table: string;
  affected: number;
  key: string[];
  columns: string[];
  /** `alone`: only this side could be read */
  rows: { before: Row | null; after: Row | null; alone?: boolean; returned?: boolean }[];
  notes: string[];
  /** rows matched, but hold these values already */
  same?: boolean;
}

/** What Why slow found. */
export interface Plan {
  ran: boolean;
  findings: { slow: boolean; text: string }[];
  steps: { depth: number; what: string; how: string }[];
  raw: unknown;
}

const text = (v: unknown) => (v === null || v === undefined ? 'NULL' : typeof v === 'object' ? JSON.stringify(v) : String(v));
const cut = (s: string) => (s.length > 200 ? `${s.slice(0, 200)}…` : s);

/** What becomes of a row, in a word. */
export function rowChange(r: Tried['rows'][number]): 'new' | 'gone' | 'changed' | 'before' | 'after' | 'returned' {
  if (r.returned) return 'returned';
  if (r.alone) return r.before ? 'before' : 'after';
  return !r.before ? 'new' : !r.after ? 'gone' : 'changed';
}
const SAYS = { new: 'new', gone: 'deleted', changed: 'changed', before: 'before', after: 'after', returned: 'returned' };

/** The columns worth showing: the key, then those that change; all of them for a row that is new,
 *  deleted or known from one side only. */
export function shownColumns(t: Tried): string[] {
  if (t.rows.some((r) => rowChange(r) !== 'changed')) return t.columns;
  return t.columns.filter((c) => t.key.includes(c) || t.rows.some((r) => text(r.before?.[c]) !== text(r.after?.[c])));
}

/** The rows a change touches, as they are and as they would be. */
export function TriedView({ t }: { t: Tried }) {
  const cols = shownColumns(t);
  const left = t.columns.length - cols.length;
  return (
    <>
      {t.notes.map((n) => (
        <div key={n} className="hint">
          {n}
        </div>
      ))}
      {t.affected === 0 ? (
        <Empty compact title="No row would change" hint={t.same ? 'Rows match, but they hold these values already.' : 'Look at the WHERE: nothing matches it now.'} />
      ) : (
        t.rows.length > 0 && (
          <Section title={t.table ? `Rows of ${t.table}` : 'Rows'}>
            <div className="table-scroll">
              <table className="rtable tried">
                <thead>
                  <tr>
                    <th />
                    {cols.map((c) => (
                      <th key={c}>{c}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {t.rows.map((r, i) => {
                    const what = rowChange(r);
                    return (
                      <tr key={i}>
                        <td>
                          <span className={`badge ${what === 'gone' ? 'badge-bad' : what === 'new' ? 'badge-ok' : ''}`}>{SAYS[what]}</span>
                        </td>
                        {cols.map((c) => {
                          const [was, will] = [text(r.before?.[c]), text(r.after?.[c])];
                          if (what !== 'changed' || was === will) return <td key={c}>{cut(r.after ? will : was)}</td>;
                          return (
                            <td key={c} className="tried-diff" title={`${was}\n→\n${will}`}>
                              <del>{cut(was)}</del> <ins>{cut(will)}</ins>
                            </td>
                          );
                        })}
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
            <div className="hint">
              {t.affected > t.rows.length && rowChange(t.rows[0]) !== 'before' && `The first ${t.rows.length} of ${plural(t.affected, 'row')}. `}
              {left > 0 && `${plural(left, 'unchanged column')} left out.`}
            </div>
          </Section>
        )
      )}
      {t.affected > 0 && <div className="hint">It was run and rolled back. To keep the change, press Run.</div>}
    </>
  );
}

/** How the database gets at the rows, and what makes it slow. */
export function PlanView({ p }: { p: Plan }) {
  const [raw, setRaw] = useState(false);
  const slow = p.findings.some((f) => f.slow);
  const whole = typeof p.raw === 'string' ? p.raw : JSON.stringify(p.raw, null, 2);
  return (
    <>
      <Section title="What stands out">
        {!slow && <div className="hint">Nothing here explains a slow query.{!p.ran && ' These are estimates: the query was not run.'}</div>}
        <ul className="plan-findings">
          {p.findings.map((f, i) => (
            <li key={i} className={f.slow ? 'text-warn' : undefined}>
              <Icon name={f.slow ? 'warn' : 'yes'} />
              <span>{f.text}</span>
            </li>
          ))}
        </ul>
      </Section>
      <Section
        title="Steps"
        actions={
          <>
            <CopyButton label="Copy" title="Copy the plan as the database wrote it" text={() => whole} />
            <button type="button" className={`btn-secondary btn-sm ${raw ? 'btn-on' : ''}`} aria-pressed={raw} onClick={() => setRaw((r) => !r)}>
              As the database wrote it
            </button>
          </>
        }
      >
        {raw ? (
          <pre className="plan-raw">{whole}</pre>
        ) : (
          <ol className="plan-steps">
            {p.steps.map((s, i) => (
              <li key={i} style={{ marginInlineStart: `${Math.min(s.depth, 8) * 14}px` }}>
                <span className="mono">{s.what}</span>
                {s.how && <span className="faint">{s.how}</span>}
              </li>
            ))}
          </ol>
        )}
      </Section>
    </>
  );
}
