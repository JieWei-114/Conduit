import { useEffect, useMemo, useRef, useState } from 'react';
import { answered } from '../ai/panel/api';
import { confirmLabel, useArmedConfirm } from '../hooks/useArmedConfirm';
import { checkText, isSet, outcome, type Answer, type Check, type Fill } from '../lib/checks';
import { plural } from '../lib/text';
import { maskSecrets } from '../lib/vars';
import { ConfirmChange } from './ConfirmChange';
import { looksProd } from './KubeTarget';
import { Needed, type Need } from './LoadNeed';
import { Empty, Section } from './ui';

const MOST = 200;
/** Different answers listed. */
const LISTED = 30;

type Came = ReturnType<typeof outcome>;
const SAYS: Record<Came, string> = { won: 'succeeded', refused: 'refused', unknown: 'no clear answer' };

interface Burst extends Need {
  replies: unknown[];
  sent: number;
  /** the most that were under way at the same moment */
  together: number;
  spreadMs: number;
}
interface Run {
  /** what was sent: an answer is judged only beside the request it is to */
  request: string;
  answers: Answer[];
  /** how many of them got as far as going out */
  sent: number;
  secrets: string[];
  fill: Fill;
  together: number;
  spreadMs: number;
  expected: number | null;
}
interface State {
  times: string;
  expect: string;
  busy: boolean;
  error: string;
  need: (Need & { request: string }) | null;
  run: Run | null;
}
const FRESH: State = { times: '20', expect: '1', busy: false, error: '', need: null, run: null };

/** A burst per request tab, kept by the panel: looking at another tab meanwhile loses nothing. */
export function useBursts() {
  const [all, setAll] = useState<Record<number, State>>({});
  const ctls = useRef<Record<number, AbortController>>({});
  useEffect(() => () => Object.values(ctls.current).forEach((c) => c.abort()), []);
  return (id: number) => ({
    state: all[id] ?? FRESH,
    put: (next: Partial<State>) => setAll((m) => ({ ...m, [id]: { ...FRESH, ...m[id], ...next } })),
    start: () => (ctls.current[id] = new AbortController()).signal,
    stop: () => ctls.current[id]?.abort(),
  });
}

/** What the count of successes says about a thing meant to happen `expected` times. `unknown`:
 *  answers that do not say, so what they were may have happened too. */
export function verdict(got: number, expected: number, unknown = 0): { tone: 'ok' | 'bad' | 'warn'; text: string } {
  if (got > expected) return { tone: 'bad', text: `${got} succeeded, but only ${expected} should. Something let the extra ones through.` };
  if (unknown) return { tone: 'warn', text: `Cannot tell: ${got} succeeded, and ${unknown} gave no clear answer, so they may have been carried out too. Look at what your service recorded.` };
  if (got === expected) return { tone: 'ok', text: `${got} succeeded, as expected.` };
  return { tone: 'bad', text: `Only ${got} succeeded, and ${expected} should. If it was done before, put it back as it was and try again.` };
}

/** The request beside it, sent many times at the same moment. */
export function AtOnce({
  blocked,
  changes,
  where,
  checks,
  build,
  request,
  state,
  put,
  start,
  stop,
}: ReturnType<ReturnType<typeof useBursts>> & {
  /** why it cannot be sent, or null */
  blocked: string | null;
  /** it may change something */
  changes: boolean;
  where: string;
  checks: Check[];
  /** what is sent, as text: another one than was asked about or sent is another matter */
  request: string;
  build: (signal: AbortSignal) => Promise<{ kind: 'http' | 'grpc' | 'reflect'; request: object; secrets: string[]; fill: Fill; read: (reply: unknown) => Answer }>;
}) {
  const { times, expect, busy, error } = state;
  // what was asked or answered about another request is not about this one
  const need = state.need?.request === request ? state.need : null;
  const run = state.run?.request === request ? state.run : null;
  const [asking, setAsking] = useState('');
  const arm = useArmedConfirm();

  const n = /^\d+$/.test(times.trim()) ? Number(times) : 0;
  const badTimes = n < 2 || n > MOST;
  const wanted = expect.trim() === '' ? null : /^\d+$/.test(expect.trim()) ? Number(expect) : NaN;
  const badExpect = wanted !== null && (Number.isNaN(wanted) || wanted > n);
  const why = blocked ?? (badTimes ? `How many is 2 to ${MOST}.` : badExpect ? 'How many should succeed is a number, at most as many as are sent. Leave it empty to only count.' : null);
  const key = `${n} ${request}`;

  const go = async () => {
    arm.disarm();
    setAsking('');
    put({ need: null, error: '', busy: true });
    const signal = start();
    try {
      const { kind, request: body, secrets, fill, read } = await build(signal);
      const r = await answered<Burst>({ method: 'POST', signal, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ kind, request: body, times: n }) }, '', '/api/burst');
      if (r.need) put({ need: { ...r, request } });
      else put({ run: { request, answers: r.replies.map(read), sent: r.sent, secrets, fill, together: r.together, spreadMs: r.spreadMs, expected: wanted } });
    } catch (e) {
      put({ run: null, error: signal.aborted ? 'Stopped waiting. Those already sent may still have been carried out.' : String((e as Error).message ?? e) });
    }
    put({ busy: false });
  };
  const click = () => {
    if (why || busy) return;
    if (changes && looksProd(where)) return setAsking(key);
    if (changes && !arm.isArmed(key)) return arm.arm(key);
    void go();
  };

  const shown = useMemo(() => {
    if (!run) return null;
    // the checks as they are now: changed after a run, they judge the same answers anew
    const by = new Map<string, { came: Came; n: number; a: Answer; ms: number[] }>();
    const count = { won: 0, refused: 0, unknown: 0 };
    for (const a of run.answers) {
      const came = outcome(checks, a, run.fill);
      count[came]++;
      const k = `${came}\n${a.label}\n${a.body}`;
      const g = by.get(k) ?? { came, n: 0, a, ms: [] };
      g.n++;
      g.ms.push(a.ms);
      by.set(k, g);
    }
    const order: Came[] = ['won', 'unknown', 'refused'];
    return { ...count, groups: [...by.values()].sort((x, y) => order.indexOf(x.came) - order.indexOf(y.came) || y.n - x.n) };
  }, [run, checks]);
  const says = run && shown && run.expected !== null ? verdict(shown.won, run.expected, shown.unknown) : null;
  const used = checks.filter(isSet);

  return (
    <div className="at-once">
      {asking === key && (
        <ConfirmChange title={`Send it ${n} times together?`} where={where} prod confirm="Send them" onConfirm={() => void go()} onCancel={() => setAsking('')}>
          <p className="confirm-what">Each one may change something, and what they change is not undone.</p>
        </ConfirmChange>
      )}
      <div className="hint m-0">
        Sends this request many times at the same moment. Use it for what may happen only once, like claiming a reward or spending a balance. For your own services only.
      </div>
      <div className="inline once-nums">
        <label className="check">
          How many to send
          <input className="w-xs" inputMode="numeric" value={times} aria-invalid={badTimes} disabled={busy} onChange={(e) => put({ times: e.target.value, need: null })} />
        </label>
        <label className="check" title="How many of them may succeed: 1 for a reward claimed once. Leave it empty to only count">
          How many should succeed
          <input className="w-xs" inputMode="numeric" value={expect} aria-invalid={badExpect} disabled={busy} onChange={(e) => put({ expect: e.target.value })} />
        </label>
      </div>
      {/* on a line of its own: what it says grows when armed, and it must not move from under the pointer */}
      <div>
        {busy ? (
          <button type="button" className="btn-secondary" onClick={stop}>
            Cancel
          </button>
        ) : (
          <button type="button" className={`btn-primary ${arm.showsArmed(key) ? 'btn-danger btn-on btn-wrap' : ''}`} disabled={!!why} onClick={click} onBlur={arm.disarm} onMouseLeave={arm.disarm}>
            {arm.showsArmed(key) ? confirmLabel(`send it ${n} times`, where) : n ? `Send ${n} together` : 'Send together'}
          </button>
        )}
      </div>
      <div className={`hint m-0 ${why && !blocked ? 'text-bad' : ''}`}>
        {why ?? (used.length ? <>One succeeds when {used.map(checkText).join(' and ')}.</> : 'One succeeds when its status is a success. If your service answers 200 for a refusal too, say what a success looks like in Checks.')}
      </div>
      {error && (
        <div className="error m-0 break" role="alert">
          {error}
        </div>
      )}
      {need && <Needed n={need} done={() => void go()} fail={(e) => put({ error: e })} />}
      {busy && (
        <div className="status busy" role="status">
          <span>Sending {n} together…</span>
        </div>
      )}
      {run && shown && !need ? (
        <div className={busy ? 'stale' : undefined}>
          <div className={`status ${says ? says.tone : shown.unknown ? 'warn' : ''}`} role="status">
            <span>{says ? says.text : `${shown.won} of ${plural(run.answers.length, 'request')} succeeded${shown.unknown ? `, and ${shown.unknown} gave no clear answer` : ''}.`}</span>
          </div>
          <div className="hint">
            {run.sent < run.answers.length ? `${run.sent} of ${run.answers.length} went out` : `${plural(run.sent, 'request')} sent`} within {run.spreadMs < 10 ? run.spreadMs.toFixed(1) : Math.round(run.spreadMs)} ms; {run.together} were under way at the same moment.
            {run.together < run.sent / 2 && ' The service answered some before the others arrived, so this is a weaker test: send more.'}
          </div>
          <Section title="Answers">
            <table className="rtable once-replies">
              <tbody>
                {shown.groups.slice(0, LISTED).map((g, i) => (
                  <tr key={i}>
                    <td className="faint">{g.n} ×</td>
                    <td>
                      <span className={`badge ${g.came === 'won' ? 'badge-ok' : g.came === 'unknown' ? 'badge-warn' : ''}`}>{SAYS[g.came]}</span>
                    </td>
                    <td className="cell-wrap">
                      <b>{maskSecrets(g.a.label, run.secrets)}</b> <span className="faint">{Math.round(Math.min(...g.ms))}{g.n > 1 ? ` to ${Math.round(Math.max(...g.ms))}` : ''} ms</span>
                      {g.a.body && <pre>{maskSecrets(g.a.body, run.secrets).slice(0, 2000)}</pre>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            {shown.groups.length > LISTED && <div className="hint">{plural(shown.groups.length - LISTED, 'more different answer')} not listed.</div>}
          </Section>
        </div>
      ) : (
        !busy && !need && !error && <Empty compact title={state.run ? 'The request has changed since' : 'Not sent yet'} hint="You will see how many succeeded, and each different answer." />
      )}
    </div>
  );
}
