import { useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { call, when, type Skill } from './api';
import { ErrorLine, useDraft, useLoad } from './ui';

interface Case {
  id: string;
  ask: string;
  want: string;
  on: boolean;
  by: string;
}
interface Outcome {
  old: string;
  new: string;
  why: string;
  unseen: { ask: string; points: { text: string; old: number; new: number; of: number }[]; oldAnswer: string; newAnswer: string }[];
  better: boolean;
  verdict: string;
  turns: number;
  seconds: number;
  at: string;
}
interface Whole {
  cases: Case[];
  versions: { id: number; body: string; replacedAt: string }[];
  run: { step: string | null; turns: number; error: string } | null;
  outcome: Outcome | null;
  fewest: number;
  /** the most turns of the AI an improvement would take */
  turns: number;
  writer: string;
}

/** A skill's tests, a better text made from them, and the texts it had before. */
export default function SkillTests({ s }: { s: Skill }) {
  const at = `/evolve/${s.id}`;
  const { value: v, error, reload, setError } = useLoad(() => call<Whole>('GET', at), ['evolve', 'agents'], [s.id]);
  const does = (method: 'POST' | 'PATCH' | 'DELETE', path: string, body?: unknown) =>
    call(method, path, body).then(
      () => (setError(''), reload(), true),
      (e: Error) => (setError(e.message), false),
    );
  if (!v) return <ErrorLine error={error} />;
  const ai = v.writer === 'codex' ? 'Codex' : 'Claude';
  const step = v.run?.step;
  const on = v.cases.filter((c) => c.on).length;
  const waiting = v.cases.length - on;
  const less = v.fewest - on;
  return (
    <section className="skill-tests" aria-label="Tests">
      <h3>Tests</h3>
      <div className="hint m-0">
        Requests this skill should handle, and what a good answer has. {ai} answers them with the skill as it is, rewrites it from what went wrong, and compares the two on tests it was not shown. It has no tools there, so a test holds what is needed to answer. Nothing
        changes until you say so.
      </div>
      <ErrorLine error={error || v.run?.error || ''} />
      {v.cases.map((c, i) => (
        <CaseRow key={c.id} c={c} n={i + 1} busy={!!step} does={does} />
      ))}
      <NewCase add={(ask, want) => does('POST', `${at}/cases`, { ask, want })} />
      <div className="skill-do">
        {step ? (
          <>
            <span role="status">
              {step}… <span className="hint m-0">{v.run?.turns} turns so far</span>
            </span>
            <button type="button" className="btn-secondary" onClick={() => does('POST', `${at}/stop`)}>
              Stop
            </button>
          </>
        ) : (
          <>
            <button type="button" className="btn-primary" disabled={less > 0 || !s.body.trim()} onClick={() => does('POST', `${at}/improve`)}>
              Improve the skill
            </button>
            <button type="button" className="btn-secondary" disabled={!s.body.trim()} onClick={() => does('POST', `${at}/draft`)}>
              Suggest tests
            </button>
            <span className="hint m-0">
              {less > 0
                ? `${less} more ${less === 1 ? 'test' : 'tests'} to start${waiting ? `; ${waiting} suggested ${waiting === 1 ? 'waits' : 'wait'} for your yes` : ''}.`
                : `Up to ${v.turns} turns of your ${ai}, from the plan you have. The skill and its tests are sent to it; to suggest tests, up to six of your notes near the skill too.`}
            </span>
          </>
        )}
      </div>
      {v.outcome && !step && <Result o={v.outcome} body={s.body} take={() => does('POST', `${at}/take`)} />}
      {v.versions.length > 0 && (
        <details>
          <summary>Earlier texts ({v.versions.length})</summary>
          {v.versions.map((x) => (
            <details key={x.id} className="skill-version">
              <summary>Until {when(x.replacedAt)}</summary>
              <pre>{x.body}</pre>
              <button type="button" className="btn-secondary btn-sm" onClick={() => does('POST', `${at}/versions/${x.id}`)}>
                Go back to this text
              </button>
            </details>
          ))}
        </details>
      )}
    </section>
  );
}

type Does = (method: 'POST' | 'PATCH' | 'DELETE', path: string, body?: unknown) => Promise<boolean>;

function CaseRow({ c, n, busy, does }: { c: Case; n: number; busy: boolean; does: Does }) {
  const del = useArmedConfirm();
  const save = (change: Partial<Case>) => does('PATCH', `/evolve/cases/${c.id}`, change);
  const ask = useDraft(c.ask, (v) => save({ ask: v }));
  const want = useDraft(c.want, (v) => save({ want: v }));
  return (
    <details className="skill-case" open={!c.on || undefined}>
      <summary>
        <span className="skill-case-ask">
          {n}. {c.ask}
        </span>
        {!c.on && <span className="task-ai">Suggested</span>}
      </summary>
      <label htmlFor={`ask-${c.id}`}>Request</label>
      <textarea id={`ask-${c.id}`} rows={3} disabled={busy} {...ask} />
      <label htmlFor={`want-${c.id}`}>A good answer, one point a line</label>
      <textarea id={`want-${c.id}`} rows={3} disabled={busy} {...want} />
      <div className="skill-do">
        {!c.on && (
          <button type="button" className="btn-secondary btn-sm" disabled={busy} onClick={() => save({ on: true })}>
            Use this test
          </button>
        )}
        <button
          type="button"
          className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`}
          disabled={busy}
          onBlur={del.disarm}
          onClick={() => (del.isArmed('d') ? void does('DELETE', `/evolve/cases/${c.id}`) : del.arm('d'))}
        >
          {del.showsArmed('d') ? confirmLabel('delete it') : 'Delete'}
        </button>
      </div>
    </details>
  );
}

function NewCase({ add }: { add: (ask: string, want: string) => Promise<boolean> }) {
  const [open, setOpen] = useState(false);
  const [ask, setAsk] = useState('');
  const [want, setWant] = useState('');
  if (!open)
    return (
      <div>
        <button type="button" className="btn-ghost btn-sm" onClick={() => setOpen(true)}>
          + Add a test
        </button>
      </div>
    );
  return (
    <form
      className="skill-case"
      onSubmit={async (e) => {
        e.preventDefault();
        if (!(await add(ask, want))) return;
        setAsk('');
        setWant('');
        setOpen(false);
      }}
    >
      <label htmlFor="new-ask">Request</label>
      <textarea id="new-ask" rows={3} autoFocus value={ask} placeholder="As you would write it, with the facts it needs" onChange={(e) => setAsk(e.target.value)} />
      <label htmlFor="new-want">A good answer, one point a line</label>
      <textarea id="new-want" rows={3} value={want} placeholder={'Asks which cluster before restarting\nSays how to undo it'} onChange={(e) => setWant(e.target.value)} />
      <div className="skill-do">
        <button className="btn-secondary btn-sm" disabled={!ask.trim() || !want.trim()}>
          Add
        </button>
        <button type="button" className="btn-ghost btn-sm" onClick={() => setOpen(false)}>
          Cancel
        </button>
      </div>
    </form>
  );
}

function Result({ o, body, take }: { o: Outcome; body: string; take: () => void }) {
  return (
    <div className="skill-result" role="region" aria-label="Last comparison">
      <div>
        <b>{o.new && body === o.new ? 'In use' : o.better ? 'A better text is ready' : 'Last comparison'}</b>{' '}
        <span className="hint m-0">
          {when(o.at)}, {o.turns} turns, {o.seconds < 90 ? `${o.seconds} s` : `${Math.round(o.seconds / 60)} min`}
        </span>
      </div>
      <div>{o.verdict}</div>
      {o.new && (
        <>
          {o.why && <div className="hint m-0">What changed: {o.why}</div>}
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>A good answer</th>
                  <th>Before</th>
                  <th>New</th>
                </tr>
              </thead>
              <tbody>
                {o.unseen.flatMap((c, i) => [
                  <tr key={i}>
                    <th colSpan={3} scope="rowgroup">
                      {c.ask}
                    </th>
                  </tr>,
                  ...c.points.map((p, j) => (
                    <tr key={`${i} ${j}`} className={p.new < p.old ? 'worse' : p.new > p.old ? 'gained' : ''}>
                      <td>{p.text}</td>
                      <td>
                        {p.old} of {p.of}
                      </td>
                      <td>
                        {p.new} of {p.of}
                      </td>
                    </tr>
                  )),
                ])}
              </tbody>
            </table>
          </div>
          <details>
            <summary>The new text, and what changed</summary>
            <Changes a={o.old} b={o.new} />
          </details>
          <details>
            <summary>Their answers</summary>
            {o.unseen.map((c, i) => (
              <div key={i} className="skill-answers">
                <b>{c.ask}</b>
                <div>
                  <pre aria-label="Before">{c.oldAnswer}</pre>
                  <pre aria-label="New">{c.newAnswer}</pre>
                </div>
              </div>
            ))}
          </details>
          {body !== o.new &&
            (body === o.old ? (
              <div className="skill-do">
                <button type="button" className={o.better ? 'btn-primary' : 'btn-secondary'} onClick={take}>
                  {o.better ? 'Use the new text' : 'Use it all the same'}
                </button>
                <span className="hint m-0">The text of now is kept under Earlier texts.</span>
              </div>
            ) : (
              <div className="hint m-0">The procedure was changed since: compare again.</div>
            ))}
        </>
      )}
    </div>
  );
}

/** Lines taken out and put in, by the longest run of lines the two share. */
export function lineChanges(a: string, b: string): { line: string; is: 'same' | 'out' | 'in' }[] {
  const x = a.split('\n');
  const y = b.split('\n');
  const same = Array.from({ length: x.length + 1 }, () => new Array<number>(y.length + 1).fill(0));
  for (let i = x.length - 1; i >= 0; i--) for (let j = y.length - 1; j >= 0; j--) same[i][j] = x[i] === y[j] ? same[i + 1][j + 1] + 1 : Math.max(same[i + 1][j], same[i][j + 1]);
  const out: { line: string; is: 'same' | 'out' | 'in' }[] = [];
  let i = 0;
  let j = 0;
  while (i < x.length || j < y.length) {
    if (i < x.length && j < y.length && x[i] === y[j]) out.push({ line: x[i++], is: (j++, 'same') });
    else if (j >= y.length || (i < x.length && same[i + 1][j] >= same[i][j + 1])) out.push({ line: x[i++], is: 'out' });
    else out.push({ line: y[j++], is: 'in' });
  }
  return out;
}

function Changes({ a, b }: { a: string; b: string }) {
  return (
    <pre className="skill-changes">
      {lineChanges(a, b).map((l, i) => (
        <span key={i} className={l.is}>
          {l.is === 'in' ? '+ ' : l.is === 'out' ? '- ' : '  '}
          {l.line || ' '}
        </span>
      ))}
    </pre>
  );
}
