import { useEffect, useRef, useState } from 'react';
import { ConfirmButton } from '../../components/ConfirmButton';
import { LineChart } from '../../components/LineChart';
import { Empty, PanelHead, Section, usePersist } from '../../components/ui';
import { answered } from '../../ai/panel/api';
import { fmtBytes } from '../../lib/share';
import { activeEnv, NO_REQUEST_VARS, resolve, useEnvs } from '../../lib/vars';
import { against, changes, holdsSecret, ms, readRequests } from './requests';

const LS = 'conduit.load.v1';

interface Second {
  n: number;
  bad: number;
  p50: number;
  p95: number;
}
interface Run {
  id?: string;
  name: string;
  at: string;
  ended: string | null;
  users: number;
  rate: number;
  seconds: number;
  requests: string[];
  n: number;
  bad: number;
  unsent: number;
  perSecond: number;
  bytes: number;
  inFlight: number;
  p50: number;
  p90: number;
  p95: number;
  p99: number;
  most: number;
  how: [string, number][];
  each: Second[];
}
interface All {
  running: Run | null;
  runs: Run[];
  mine: string[];
  prod: boolean;
}
interface Need {
  need?: 'mine' | 'prod' | 'proof';
  host: string;
  path?: string;
  word?: string;
}
interface Setup {
  requests: string;
  users: number;
  rate: number;
  seconds: number;
  ramp: number;
  timeoutMs: number;
  stopErrors: number;
  stopMs: number;
}

const SIZES: { name: string; what: string; set: Pick<Setup, 'users' | 'rate' | 'seconds' | 'ramp'> }[] = [
  { name: 'A few', what: '5 at a time, 15 s', set: { users: 5, rate: 0, seconds: 15, ramp: 0 } },
  { name: 'A crowd', what: '50 at a time, 60 s', set: { users: 50, rate: 0, seconds: 60, ramp: 10 } },
  { name: 'A rush', what: '200 at a time, 2 min', set: { users: 200, rate: 0, seconds: 120, ramp: 30 } },
  { name: 'Steady', what: '100 a second, 60 s', set: { users: 200, rate: 100, seconds: 60, ramp: 10 } },
];
const START: Setup = { requests: '', ...SIZES[0].set, timeoutMs: 10_000, stopErrors: 20, stopMs: 5000 };

const api = <T,>(path: string, method = 'GET', body?: unknown) =>
  answered<T>({ method, headers: body === undefined ? undefined : { 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body) }, path, '/api/load');

function saved(): Setup {
  try {
    return { ...START, ...JSON.parse(localStorage.getItem(LS) ?? '{}') };
  } catch {
    return START;
  }
}

export default function LoadPanel() {
  const [set, setSet] = useState<Setup>(saved);
  const secret = holdsSecret(set.requests);
  // a credential written out is not written to the disk
  usePersist(LS, set, () => JSON.stringify(secret ? { ...set, requests: '' } : set));
  const [all, setAll] = useState<All | null>(null);
  const [error, setError] = useState('');
  const [need, setNeed] = useState<Need | null>(null);
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const env = activeEnv(useEnvs());
  const change = (c: Partial<Setup>) => (setSet((s) => ({ ...s, ...c })), setNeed(null));

  const read = () =>
    api<All>('').then(setAll, (e: Error) => setError(e.message));
  const running = all?.running ?? null;
  const was = useRef(false);
  useEffect(() => {
    void read();
  }, []);
  useEffect(() => {
    // the one that just ended is shown, whichever was open
    if (was.current && !running) setOpen(null);
    was.current = !!running;
    if (!running) return;
    const t = setInterval(read, 1000);
    return () => clearInterval(t);
  }, [!!running]);

  const start = async () => {
    setError('');
    setNeed(null);
    setBusy(true);
    try {
      const text = await resolve({ text: set.requests }, NO_REQUEST_VARS, env);
      const requests = readRequests(text.rendered.text);
      if ('error' in requests) throw new Error(requests.error);
      const { requests: _, ...how } = set;
      const r = await api<Need>('', 'POST', { ...how, requests, name: `${requests[0].method} ${requests[0].url.replace(/^https?:\/\//, '').split('?')[0]}${requests.length > 1 ? ` and ${requests.length - 1} more` : ''}` });
      if (r.need) setNeed(r);
      await read();
    } catch (e) {
      setError((e as Error).message);
    }
    setBusy(false);
  };
  const does = (path: string, method: string, body?: unknown) => api(path, method, body).then(read, (e: Error) => setError(e.message));
  const parsed = readRequests(set.requests);
  const writes = Array.isArray(parsed) && parsed.some(changes);
  const shown = running ?? all?.runs.find((r) => r.id === open) ?? all?.runs[0] ?? null;
  const before = shown && all?.runs.slice(running ? 0 : all.runs.indexOf(shown) + 1).find((r) => r.name === shown.name && r.users === shown.users && r.rate === shown.rate);
  const num = (key: Exclude<keyof Setup, 'requests'>, label: string, hint: string, max: number, min = 0) => (
    <label title={hint}>
      {label}
      <input type="number" min={min} max={max} value={set[key]} disabled={!!running} onChange={(e) => change({ [key]: Math.max(0, Number(e.target.value)) })} />
    </label>
  );

  return (
    <div className="panel load-panel">
      <PanelHead title="Load" tagline="How many requests your service takes, and how slow it gets. For your own services only." />
      <Section title="What to send">
        <textarea
          aria-label="Requests"
          rows={4}
          spellCheck={false}
          disabled={!!running}
          placeholder={'http://localhost:3000/health\nPOST http://localhost:3000/orders\n\nor a curl command, a blank line between two'}
          value={set.requests}
          onChange={(e) => change({ requests: e.target.value })}
        />
        {secret && <div className="hint">It holds a credential, so this text is not kept when Conduit closes. Write it as a variable, like {'{{token}}'}, to keep it.</div>}
        {writes && <div className="hint">One of these is no plain read: it is sent over and over, and changes whatever it changes each time.</div>}
      </Section>
      <Section title="How much">
        <div className="load-sizes" role="group" aria-label="Sizes">
          {SIZES.map((s) => {
            const on = (Object.keys(s.set) as (keyof typeof s.set)[]).every((k) => set[k] === s.set[k]);
            return (
              <button key={s.name} type="button" className={`btn-secondary ${on ? 'btn-on' : ''}`} aria-pressed={on} disabled={!!running} onClick={() => change(s.set)}>
                <b>{s.name}</b>
                <span>{s.what}</span>
              </button>
            );
          })}
        </div>
        <div className="load-numbers">
          {num('users', 'At the same time', 'Each sends its next request when the last is answered', 500, 1)}
          {num('rate', 'A second (0: any)', '0: as fast as they go. Otherwise so many a second whatever the answers take, as real visitors do not wait for each other', 5000)}
          {num('seconds', 'Seconds', 'How long, at most 600', 600, 1)}
          {num('ramp', 'Working up, seconds', 'From nothing to all of it in this time', 599)}
          {num('timeoutMs', 'Answer within, ms', 'Longer counts as failed', 60_000, 100)}
          {num('stopErrors', 'Stop over % failed', 'Of the last 5 seconds; 0: never', 100)}
          {num('stopMs', 'Stop over ms', 'When one in twenty takes longer for 5 seconds; 0: never', 600_000)}
        </div>
      </Section>
      <div className="skill-do load-start">
        {running ? (
          <button type="button" className="btn-primary" onClick={() => does('/stop', 'POST')}>
            Stop
          </button>
        ) : (
          <button type="button" className="btn-primary" disabled={busy || !set.requests.trim()} onClick={start}>
            {busy ? 'Starting…' : 'Start'}
          </button>
        )}
        {error && (
          <span role="alert" className="load-bad">
            {error}
          </span>
        )}
      </div>
      {need && <Needed n={need} done={() => (setNeed(null), void start())} fail={setError} />}
      {shown ? <Result r={shown} before={before ?? null} live={!!running} /> : <Empty icon="▤" title="No test yet">Write an address of yours above and press Start.</Empty>}
      {!running && (all?.runs.length ?? 0) > 1 && (
        <Section title="Earlier tests">
          <ul className="load-runs" aria-label="Earlier tests">
            {all!.runs.map((r) => (
              <li key={r.id}>
                <button type="button" aria-current={r === shown || undefined} onClick={() => setOpen(r.id ?? null)}>
                  <b>{r.name}</b>
                  <span>
                    {new Date(r.at).toLocaleString([], { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })}, {r.rate ? `${r.rate} a second` : `${r.users} at a time`}, 95% within {ms(r.p95)}, {r.bad.toLocaleString()} failed
                  </span>
                </button>
                <ConfirmButton action="delete" className="btn-ghost btn-sm btn-danger" onConfirm={() => does(`/runs/${r.id}`, 'DELETE')}>
                  Delete
                </ConfirmButton>
              </li>
            ))}
          </ul>
        </Section>
      )}
      {all && (all.prod || all.mine.length > 0) && (
        <Section title="Allowed">
          <div className="load-allowed">
            {all.prod && (
              <span>
                Names that say production{' '}
                <button type="button" className="btn-ghost btn-sm" onClick={() => does('/prod', 'POST', { on: false })}>
                  Refuse again
                </button>
              </span>
            )}
            {all.mine.map((h) => (
              <span key={h}>
                <code>{h}</code>{' '}
                <button type="button" className="btn-ghost btn-sm" aria-label={`Take ${h} off`} onClick={() => does('/mine', 'POST', { host: h, on: false })}>
                  Take off
                </button>
              </span>
            ))}
          </div>
        </Section>
      )}
    </div>
  );
}

/** What stands in the way, and how to go on. */
function Needed({ n, done, fail }: { n: Need; done: () => void; fail: (e: string) => void }) {
  const go = (path: string, body: unknown) => api(path, 'POST', body).then(done, (e: Error) => fail(e.message));
  return (
    <div className="load-need" role="region" aria-label="Before it starts">
      {n.need === 'mine' && (
        <>
          <b>Is {n.host} yours to test?</b>
          <div>It is on a private network. A test can slow it down for everyone who uses it: be sure it is your team’s, and that they know.</div>
          <div>
            <ConfirmButton action="confirm" className="btn-secondary" onConfirm={() => go('/mine', { host: n.host, on: true })}>
              It is ours: start
            </ConfirmButton>
          </div>
        </>
      )}
      {n.need === 'prod' && (
        <>
          <b>{n.host} looks like production</b>
          <div>Real users would feel it. Test a copy of it when there is one.</div>
          <div>
            <ConfirmButton action="allow production" className="btn-secondary btn-danger" onConfirm={() => go('/prod', { on: true })}>
              Allow production, and start
            </ConfirmButton>
          </div>
        </>
      )}
      {n.need === 'proof' && (
        <>
          <b>Show that {n.host} is yours</b>
          <div>It is on the internet. Put this word, alone, at this address of the site; it is looked for at each start. Only its owner can do that.</div>
          <div>
            <code>{n.path}</code>
          </div>
          <div>
            <code>{n.word}</code>
          </div>
          <div>
            <button type="button" className="btn-secondary" onClick={done}>
              It is there: start
            </button>
          </div>
        </>
      )}
    </div>
  );
}

function Result({ r, before, live }: { r: Run; before: Run | null; live: boolean }) {
  const failed = r.n ? (r.bad / r.n) * 100 : 0;
  const t0 = new Date(r.at).getTime();
  const line = (label: string, of: (s: Second) => number) => ({ label, points: r.each.map((s, i) => ({ t: t0 + (i + 1) * 1000, v: of(s) })) });
  const than = before && !live ? against(r.p95, before.p95) : '';
  const cells: [string, string, string?][] = [
    ['Answered', r.n.toLocaleString(), live ? `${r.inFlight} under way` : fmtBytes(r.bytes)],
    ['A second', r.perSecond.toFixed(r.perSecond < 100 ? 1 : 0), r.unsent ? `${r.unsent.toLocaleString()} not sent: all were busy` : undefined],
    ['Failed', `${failed ? (failed < 0.1 ? 'under 0.1' : failed.toFixed(1)) : 0}%`, r.bad ? `${r.bad.toLocaleString()} requests` : undefined],
    ['Half within', ms(r.p50)],
    ['95% within', ms(r.p95), than && `${than === 'about the same' ? than : `${than} than`} ${than === 'about the same' ? 'as ' : ''}the last like it`],
    ['99% within', ms(r.p99), `the slowest ${ms(r.most)}`],
  ];
  return (
    <Section title={r.name}>
      <div role="status" className="load-state">
        {live ? `Running: ${r.each.length} of ${r.seconds} s` : r.ended}
      </div>
      <dl className="load-cells">
        {cells.map(([k, v, more]) => (
          <div key={k} className={k === 'Failed' && r.bad ? 'bad' : ''}>
            <dt>{k}</dt>
            <dd>{v}</dd>
            {more && <span>{more}</span>}
          </div>
        ))}
      </dl>
      {r.each.length > 1 && (
        <div className="load-charts">
          <div>
            <h4>Time for an answer, ms</h4>
            <LineChart title="Time for an answer, ms" floor={0} from={0} lines={[line('half within', (s) => s.p50), line('95% within', (s) => s.p95)]} />
          </div>
          <div>
            <h4>Answers a second</h4>
            <LineChart title="Answers a second" floor={0} from={0} lines={[line('answered', (s) => s.n), ...(r.bad ? [line('failed', (s) => s.bad)] : [])]} />
          </div>
        </div>
      )}
      {r.how.length > 0 && (
        <div className="load-how">
          {r.how.map(([how, n]) => (
            <span key={how} className={/^[123]/.test(how) ? '' : 'load-bad'}>
              {how}: {n.toLocaleString()}
            </span>
          ))}
        </div>
      )}
    </Section>
  );
}
