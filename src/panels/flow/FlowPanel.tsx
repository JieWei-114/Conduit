import { useRef, useState } from 'react';
import { CopyButton } from '../../components/AttemptLog';
import { CheckRows } from '../../components/Checks';
import { ConfirmButton } from '../../components/ConfirmButton';
import { ConfirmChange } from '../../components/ConfirmChange';
import { Halves } from '../../components/Fold';
import { Icon } from '../../components/Icon';
import { looksProd } from '../../components/KubeTarget';
import { SaveAs } from '../../components/SaveAs';
import { Empty, PanelHead, Section, usePersist } from '../../components/ui';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { useFlash } from '../../hooks/useFlash';
import { checkText, gotText, isSet } from '../../lib/checks';
import { goTo } from '../../lib/nav';
import { plural } from '../../lib/text';
import { activeEnv, setEnvs, useEnvs, type Extract } from '../../lib/vars';
import { changesOf, connOf, KIND, mayRepeat, runFlow, savedNames, STEP, type Flow, type Step, type StepKind, type StepResult } from './run';

const LS_DRAFT = 'conduit.flow.v1';
const LS_FLOWS = 'conduit.flow.saved.v1';
const PANEL_OF: Record<StepKind, string> = { http: 'http', grpc: 'grpc', db: 'db' };

const PANEL_NAME: Record<StepKind, string> = { http: 'HTTP', grpc: 'gRPC', db: 'DB' };

const steps = (v: unknown): Step[] => (Array.isArray(v) ? v.filter((s) => s && s.kind in KIND).map((s) => ({ ...STEP, ...s })) : []);
function kept<T>(key: string, read: (v: any) => T): T {
  try {
    return read(JSON.parse(localStorage.getItem(key) ?? 'null'));
  } catch {
    return read(null);
  }
}

export default function FlowPanel() {
  const [flows, setFlows] = useState<Flow[]>(() => kept(LS_FLOWS, (v) => (Array.isArray(v) ? v.filter((f) => typeof f?.name === 'string').map((f) => ({ name: f.name, steps: steps(f.steps) })) : [])));
  const [draft, setDraft] = useState<Flow>(() => kept(LS_DRAFT, (v) => ({ name: typeof v?.name === 'string' ? v.name : '', steps: steps(v?.steps) })));
  usePersist(LS_DRAFT, draft, () => JSON.stringify(draft));
  const keep = (next: Flow[]) => {
    setFlows(next);
    localStorage.setItem(LS_FLOWS, JSON.stringify(next));
  };
  const [results, setResults] = useState<{ steps: Step[]; of: Record<number, StepResult>; at: number; ended: 'ok' | 'bad' | null } | null>(null);
  const ctl = useRef<AbortController | null>(null);
  const [asking, setAsking] = useState(false);
  const arm = useArmedConfirm();
  const envs = useEnvs();
  const env = activeEnv(envs);
  const [flashMsg, flash, flashBad] = useFlash();
  const busy = !!results && !results.ended;

  const put = (i: number, next: Partial<Step>) => setDraft((d) => ({ ...d, steps: d.steps.map((s, j) => (j === i ? { ...s, ...next } : s)) }));
  const move = (i: number, by: number) =>
    setDraft((d) => {
      const all = [...d.steps];
      const [s] = all.splice(i, 1);
      all.splice(i + by, 0, s);
      return { ...d, steps: all };
    });
  const add = (kind: StepKind) => setDraft((d) => ({ ...d, steps: [...d.steps, { ...STEP, kind }] }));

  const empty = draft.steps.findIndex((s) => !savedNames(s.kind).includes(s.name));
  const why = !draft.steps.length ? 'Add a step first.' : empty >= 0 ? `Pick what step ${empty + 1} runs.` : null;
  const changes = changesOf(draft.steps, env);
  const hosts = [...new Set(changes.map((c) => c.where))];
  const key = JSON.stringify([draft.steps, envs.active]);

  const run = async () => {
    arm.disarm();
    setAsking(false);
    const all = draft.steps;
    const c = new AbortController();
    ctl.current = c;
    setResults({ steps: all, of: {}, at: 0, ended: null });
    const ok = await runFlow(all, env, (i, r) => setResults((x) => x && { ...x, of: { ...x.of, [i]: r }, at: r.state === 'ok' ? i + 1 : i }), c.signal);
    setResults((x) => x && { ...x, ended: ok ? 'ok' : 'bad' });
  };
  const click = () => {
    if (why || busy) return;
    if (changes.length && [envs.active, ...hosts].some(looksProd)) return setAsking(true);
    if (changes.length && !arm.isArmed(key)) return arm.arm(key);
    void run();
  };
  const done = results ? results.steps.filter((_, i) => results.of[i]?.state === 'ok').length : 0;

  return (
    <div className="grpc-wrap">
      {asking && (
        <ConfirmChange title="Run this flow?" where={[envs.active, ...hosts].filter(Boolean).join(' · ')} prod confirm="Run it" onConfirm={() => void run()} onCancel={() => setAsking(false)}>
          <p className="confirm-what">These steps may change something, and that is not undone: {changes.map((c) => c.name).join(', ')}.</p>
        </ConfirmChange>
      )}
      <Halves>
        <div className="left">
          <PanelHead title="Flow" tagline="Run saved requests one after another: log in, take the token, claim, then look in the database." />
          <div className="saved-bar">
            <select
              aria-label="Saved flows"
              value={flows.some((f) => f.name === draft.name) ? draft.name : ''}
              disabled={busy}
              onChange={(e) => {
                const f = flows.find((x) => x.name === e.target.value);
                setDraft(f ? { name: f.name, steps: f.steps } : { name: '', steps: [] });
                setResults(null);
              }}
            >
              <option value="">{flows.length ? 'New flow' : 'No saved flows yet'}</option>
              {flows.map((f) => (
                <option key={f.name}>{f.name}</option>
              ))}
            </select>
            <SaveAs
              existing={flows.map((f) => f.name)}
              current={draft.name}
              suggested={draft.name}
              canSave={() => (draft.steps.length ? null : 'Add a step first')}
              onSave={(name) => {
                keep([...flows.filter((f) => f.name !== name), { name, steps: draft.steps }]);
                setDraft((d) => ({ ...d, name }));
                return `Saved "${name}"`;
              }}
              onMessage={flash}
            />
            <ConfirmButton
              action="delete"
              disabled={!flows.some((f) => f.name === draft.name)}
              onConfirm={() => {
                keep(flows.filter((f) => f.name !== draft.name));
                setDraft({ name: '', steps: [] });
              }}
            >
              Delete
            </ConfirmButton>
          </div>
          {flashMsg && (
            <div className={`toast ${flashBad ? 'toast-bad' : ''}`} role={flashBad ? 'alert' : 'status'}>
              {flashMsg}
            </div>
          )}
          {envs.envs.length > 0 && (
            <label className="check mt-2">
              Environment
              <select className="env-select" value={envs.active} disabled={busy} onChange={(e) => setEnvs({ ...envs, active: e.target.value })}>
                <option value="">No environment</option>
                {envs.envs.map((e) => (
                  <option key={e.name}>{e.name}</option>
                ))}
              </select>
            </label>
          )}

          <Section title="Steps" hint={draft.steps.length ? undefined : 'Each step runs something you saved in its own panel. The run stops at the first step that fails.'}>
            <ol className="flow-steps">
              {draft.steps.map((s, i) => (
                <StepRow key={i} i={i} s={s} last={i === draft.steps.length - 1} disabled={busy} put={(x) => put(i, x)} move={(by) => move(i, by)} remove={() => setDraft((d) => ({ ...d, steps: d.steps.filter((_, j) => j !== i) }))} />
              ))}
            </ol>
            <div className="inline mt-3">
              {(Object.keys(KIND) as StepKind[]).map((k) => (
                <button key={k} type="button" className="btn-secondary btn-sm" disabled={busy} onClick={() => add(k)}>
                  + {KIND[k]}
                </button>
              ))}
            </div>
          </Section>

          <div className="action-bar">
            {busy ? (
              <button className="btn-secondary" onClick={() => ctl.current?.abort()}>
                Stop
              </button>
            ) : (
              <button className={`btn-primary ${arm.showsArmed(key) ? 'btn-danger btn-on btn-wrap' : ''}`} disabled={!!why} onClick={click} onBlur={arm.disarm} onMouseLeave={arm.disarm}>
                {arm.showsArmed(key) ? confirmLabel('run it', hosts.join(', ')) : 'Run'}
              </button>
            )}
            <span className="hint">{why ?? (changes.length ? `${plural(changes.length, 'step')} may change something: Run asks once more.` : 'Every step only reads.')}</span>
          </div>
        </div>
        <div className="right">
          {results ? (
            <>
              <div className={`status ${results.ended ?? 'busy'}`} role="status">
                <span>{results.ended === 'ok' ? `All ${plural(results.steps.length, 'step')} passed` : results.ended === 'bad' ? `Stopped at step ${results.at + 1}, after ${plural(done, 'step')} passed` : `Running step ${Math.min(results.at + 1, results.steps.length)} of ${results.steps.length}…`}</span>
              </div>
              <ol className="flow-results">
                {results.steps.map((s, i) => (
                  <ResultRow key={i} i={i} s={s} r={results.of[i]} running={busy && i === results.at} />
                ))}
              </ol>
            </>
          ) : (
            <Empty title={draft.steps.length ? 'Ready to run' : 'Run several requests in order'} hint={draft.steps.length ? 'Press Run: each step’s answer and its checks appear here.' : undefined}>
              {!draft.steps.length && (
                <ol className="how-to">
                  <li>
                    <b>Save the requests you need</b>
                    <span>
                      in{' '}
                      {(['http', 'grpc', 'db'] as const).map((k, i) => (
                        <span key={k}>
                          {i > 0 && (i === 2 ? ' or ' : ', ')}
                          <button type="button" className="btn-link" onClick={() => goTo(PANEL_OF[k])}>
                            {PANEL_NAME[k]}
                          </button>
                        </span>
                      ))}
                      : for example a login, then a claim.
                    </span>
                  </li>
                  <li>
                    <b>Add them as steps, in order</b>
                    <span>
                      A step can pass a value on, like the login’s token, and later ones use it as <code>{'{{token}}'}</code>.
                    </span>
                  </li>
                  <li>
                    <b>Press Run</b>
                    <span>They run one after another, and stop at the first that fails.</span>
                  </li>
                </ol>
              )}
            </Empty>
          )}
        </div>
      </Halves>
    </div>
  );
}

function StepRow({ i, s, last, disabled, put, move, remove }: { i: number; s: Step; last: boolean; disabled: boolean; put: (x: Partial<Step>) => void; move: (by: number) => void; remove: () => void }) {
  const names = savedNames(s.kind);
  const set = s.checks.filter(isSet);
  const [open, setOpen] = useState(false);
  const missing = s.name && !names.includes(s.name);
  const repeat = mayRepeat(s);
  const take = (j: number, x: Partial<Extract>) => put({ take: s.take.map((t, k) => (k === j ? { ...t, ...x } : t)) });
  const said = [...s.take.filter((t) => t.name.trim()).map((t) => `passes on ${t.name.trim()}`), ...set.map(checkText), ...(repeat && Number(s.waitS) > 0 ? [`waits up to ${s.waitS} s`] : [])];
  return (
    <li>
      <fieldset disabled={disabled}>
        <div className="flow-head">
          <b className="flow-n">{i + 1}</b>
          <span className="flow-kind">{KIND[s.kind]}</span>
          <span className="spacer" />
          <button type="button" className="btn-ghost btn-icon" aria-label={`Move step ${i + 1} up`} title="Move up" disabled={i === 0} onClick={() => move(-1)}>
            ↑
          </button>
          <button type="button" className="btn-ghost btn-icon" aria-label={`Move step ${i + 1} down`} title="Move down" disabled={last} onClick={() => move(1)}>
            ↓
          </button>
          <button type="button" className="btn-ghost btn-icon btn-danger" aria-label={`Remove step ${i + 1}`} title="Remove this step" onClick={remove}>
            ✕
          </button>
        </div>
        <select className="flow-pick" aria-label={`What step ${i + 1} runs`} value={missing ? '' : s.name} onChange={(e) => put({ name: e.target.value })}>
          <option value="">{names.length ? 'Pick a saved one…' : 'None saved yet'}</option>
          {names.map((n) => (
            <option key={n}>{n}</option>
          ))}
        </select>
        {missing && <div className="hint text-bad">"{s.name}" is no longer among the saved ones: pick another.</div>}
        {!names.length && (
          <div className="hint">
            Save one first in{' '}
            <button type="button" className="btn-link" onClick={() => goTo(PANEL_OF[s.kind])}>
              {PANEL_NAME[s.kind]}
            </button>
            .
          </div>
        )}
        {s.kind === 'db' && s.name && !missing && <div className="hint">{connOf(s.name) ? `Reads from ${connOf(s.name)}. A flow never writes to a database.` : 'It has no saved connection: open it in DB, pick one and save it again.'}</div>}
        <button type="button" className="flow-more" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
          <span className={`caret ${open ? 'open' : ''}`} aria-hidden>
            ▶
          </span>
          {said.length ? said.join(' · ') : 'Pass values on, add checks'}
        </button>
        {open && (
          <div className="flow-body">
            <div className="flow-sub">Pass on to later steps</div>
            <div className="hint mb-2">
              Pick a value out of the answer and name it. Later steps use it as <code>{'{{name}}'}</code>.
            </div>
            <div className="check-rows">
            {s.take.map((t, j) => (
              <div key={j} className={`check-row take-row ${s.kind === 'db' ? 'no-from' : ''}`} role="group" aria-label={`Value ${j + 1}`}>
                <input className="mono t-name" aria-label="Name" placeholder="token" spellCheck={false} value={t.name} onChange={(e) => take(j, { name: e.target.value })} />
                {s.kind !== 'db' && (
                  <select className="t-from" aria-label="Read from" value={t.from} onChange={(e) => take(j, { from: e.target.value as Extract['from'] })}>
                    <option value="json">JSON field</option>
                    <option value="header">Header</option>
                  </select>
                )}
                <input className="mono t-path" aria-label={t.from === 'json' ? 'JSON path' : 'Header name'} placeholder={s.kind === 'db' ? '[0].id' : t.from === 'json' ? 'data.token' : 'x-token'} spellCheck={false} value={t.path} onChange={(e) => take(j, { path: e.target.value })} />
                <label className="check t-secret">
                  <input type="checkbox" checked={!!t.secret} onChange={(e) => take(j, { secret: e.target.checked })} />
                  Secret
                </label>
                <button type="button" className="btn-ghost btn-icon btn-danger c-x" aria-label={`Remove value ${j + 1}`} title="Remove this value" onClick={() => put({ take: s.take.filter((_, k) => k !== j) })}>
                  ✕
                </button>
              </div>
            ))}
            <button type="button" className="btn-secondary btn-sm" onClick={() => put({ take: [...s.take, { name: '', from: 'json', path: '' }] })}>
              + Pass on a value
            </button>
            </div>
            <div className="flow-sub">Checks</div>
            <CheckRows value={s.checks} onChange={(checks) => put({ checks })} kinds={s.kind === 'db' ? ['rows', 'json', 'time'] : ['status', 'json', 'text', 'header', 'time']} />
            {repeat && (
              <div className="flow-wait">
                <label className="check" title="For what takes a moment to appear: asked again every second until the checks pass">
                  Keep asking until they pass, for up to
                  <input className="w-xs" inputMode="numeric" placeholder="0" value={s.waitS} onChange={(e) => put({ waitS: e.target.value.replace(/\D/g, '').slice(0, 3) })} />
                  <span className="faint">seconds</span>
                </label>
              </div>
            )}
          </div>
        )}
      </fieldset>
    </li>
  );
}

function ResultRow({ i, s, r, running }: { i: number; s: Step; r?: StepResult; running: boolean }) {
  const [open, setOpen] = useState(false);
  const state = running ? 'busy' : (r?.state ?? 'left');
  const shown = open || r?.state === 'bad';
  return (
    <li className={`flow-result flow-${state}`}>
      <div className="flow-head">
        <span className="flow-mark" aria-hidden>
          {state === 'ok' ? <Icon name="yes" /> : state === 'bad' ? <Icon name="no" /> : i + 1}
        </span>
        <b className="break">{s.name}</b>
        <span className="faint">
          {state === 'left' ? 'not run' : r?.answer ? `${r.answer.label.slice(0, 160)} · ${Math.round(r.answer.ms)} ms` : running ? 'running…' : ''}
          {r && r.tries > 1 ? ` · asked ${r.tries} times` : ''}
        </span>
      </div>
      {r?.error && <div className="text-bad break">{r.error}</div>}
      {!!r?.judged.length && (
        <ul className="checks-list">
          {r.judged.map((j, k) => (
            <li key={k} className={j.ok ? 'text-ok' : 'text-bad'}>
              <Icon name={j.ok ? 'yes' : 'no'} />
              <span>
                <span className="mono">{checkText(j.check)}</span>
                {!j.ok && <span className="faint">{gotText(j)}</span>}
              </span>
            </li>
          ))}
        </ul>
      )}
      {!!r?.took.length && (
        <div className="hint">
          Passed on{' '}
          {r.took.map(([n, v], k) => (
            <span key={n}>
              {k > 0 && ', '}
              <code>{n}</code> {v.slice(0, 80)}
            </span>
          ))}
        </div>
      )}
      {r?.answer?.body && (
        <>
          <div className="inline">
            <button type="button" className="btn-ghost btn-sm" aria-expanded={shown} onClick={() => setOpen((o) => !o)}>
              {shown ? 'Hide the answer' : 'Show the answer'}
            </button>
            {shown && <CopyButton label="Copy" title="Copy the answer" text={r.answer.body} />}
          </div>
          {shown && <pre className="flow-answer">{r.answer.body}</pre>}
        </>
      )}
    </li>
  );
}
