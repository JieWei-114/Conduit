import { useState } from 'react';
import type { Kind, Report } from './SafetyPanel';

export interface Listed {
  checks: { id: string; kind: Kind; name: string }[];
  /** What no check here looks at. */
  beyond: { name: string; how: string }[];
}
export type State = 'found' | 'part' | 'pass' | 'none' | 'todo' | 'beyond';

const STATES: Record<State, string> = { found: 'To look at', part: 'Partly read', pass: 'Pass', none: 'Nothing to check', todo: 'Not run yet', beyond: 'Not covered' };
const KINDS: Record<Kind, string> = { site: 'The site', folder: 'The code', history: 'Its history', packages: 'What it depends on', scan: 'Active scan' };

/** How one check went: a pass only when there was something to look at and all of it was read. */
export function stateOf(id: string, r?: Report): { state: State; found: number; aside: number; unread: number } {
  const c = r?.checks.find((x) => x.id === id);
  if (!r || !c) return { state: 'todo', found: 0, aside: 0, unread: 0 };
  const found = r.found.filter((f) => f.check === id).length + c.hidden;
  const state = found ? 'found' : !c.looked && !c.unread ? 'none' : c.unread ? 'part' : 'pass';
  return { state, found, aside: r.aside.filter((f) => f.check === id).length, unread: c.unread };
}

/** Every check, how it went, and what is not looked at by any. */
export function Checklist({ all, reports, open }: { all: Listed; reports: Partial<Record<Kind, Report>>; open: (kind: Kind, check: string) => void }) {
  const [only, setOnly] = useState<State | null>(null);
  const rows = all.checks.map((c) => ({ ...c, ...stateOf(c.id, reports[c.kind]) }));
  const count = (s: State) => (s === 'beyond' ? all.beyond.length : rows.filter((r) => r.state === s).length);
  const has = (Object.keys(STATES) as State[]).filter(count);
  const at = only && has.includes(only) ? only : null;
  return (
    <div className="safety-list">
      <div className="safety-bar" aria-hidden="true">
        {has.map((s) => (
          <span key={s} className={`is-${s}`} style={{ flexGrow: count(s) }} />
        ))}
      </div>
      <div className="safety-levels" role="group" aria-label="How the checks went">
        <button type="button" className={`btn-sm ${at ? 'btn-ghost' : 'btn-secondary btn-on'}`} aria-pressed={!at} onClick={() => setOnly(null)}>
          All ({rows.length + all.beyond.length})
        </button>
        {has.map((s) => (
          <button key={s} type="button" className={`btn-sm ${s === at ? 'btn-secondary btn-on' : 'btn-ghost'}`} aria-pressed={s === at} onClick={() => setOnly(s)}>
            <i className={`safety-dot is-${s}`} aria-hidden="true" /> {STATES[s]} ({count(s)})
          </button>
        ))}
      </div>
      {(Object.keys(KINDS) as Kind[]).map((kind) => {
        const here = rows.filter((r) => r.kind === kind && (!at || r.state === at));
        return (
          here.length > 0 && (
            <div key={kind} role="group" aria-label={`Checks: ${KINDS[kind]}`}>
              <h4>{KINDS[kind]}</h4>
              <ul>
                {here.map((r) => (
                  <li key={r.id}>
                    <i className={`safety-dot is-${r.state}`} aria-hidden="true" />
                    <span>{r.name}</span>
                    {r.state === 'found' ? (
                      <button type="button" className="btn-ghost btn-sm" onClick={() => open(kind, r.id)}>
                        {r.found} to look at
                      </button>
                    ) : (
                      <em className={`is-${r.state}`} title={r.state === 'part' ? `Nothing found in what was read; ${r.unread} could not be read` : undefined}>
                        {STATES[r.state]}
                        {r.aside > 0 && ` (${r.aside} set aside)`}
                      </em>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          )
        );
      })}
      {(!at || at === 'beyond') && (
        <div role="group" aria-label="Checks: Not covered">
          <h4>Not covered here: look at these yourself</h4>
          <ul>
            {all.beyond.map((b) => (
              <li key={b.name}>
                <i className="safety-dot is-beyond" aria-hidden="true" />
                <details>
                  <summary>{b.name}</summary>
                  <p>{b.how}</p>
                </details>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}
