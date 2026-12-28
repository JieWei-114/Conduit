import { useState } from 'react';
import { PanelHead, Section, usePersist } from '../../components/ui';
import { CopyButton } from '../../components/AttemptLog';
import { answered, call } from '../../ai/panel/api';

const LS = 'conduit.safety.v1';

interface Finding {
  level: 'high' | 'medium' | 'low';
  title: string;
  where: string;
  why: string;
  fix: string;
  /** Stays the same from one check to the next. */
  id: string;
  /** Not there at the last check. */
  new: boolean;
}
interface Report {
  of: string;
  note: string;
  found: Finding[];
  /** Those the user looked at and set aside. */
  aside: Finding[];
  /** What the last check found and this one did not. */
  mended: string[];
  /** When the last check was; null: this is the first. */
  since: string | null;
}
type Kind = 'site' | 'folder' | 'history' | 'packages';

const LEVELS = { high: 'Mend now', medium: 'Mend soon', low: 'Good to mend' } as const;
const TITLES: Record<Kind, string> = { site: 'The site', folder: 'The code', history: 'Its history', packages: 'What it depends on' };

const post = <T,>(path: string, body: unknown) => answered<T>({ method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }, path, '/api/safety');
const check = (kind: Kind, body: unknown) => post<Report>(`/${kind}`, body);

/** A finding as a task or a message says it. */
export const asText = (f: Finding, of: string) => `${f.title}\n\nWhere: ${f.where}\nIn: ${of}\n\n${f.why}\n\nHow to mend it: ${f.fix}`;

function saved(): { url: string; path: string } {
  try {
    return { url: '', path: '', ...JSON.parse(localStorage.getItem(LS) ?? '{}') };
  } catch {
    return { url: '', path: '' };
  }
}

/** Weak spots in the user's own sites and code, each with how to mend it. It looks, and never attacks. */
export default function SafetyPanel() {
  const [at, setAt] = useState(saved);
  usePersist(LS, at, () => JSON.stringify(at));
  const [reports, setReports] = useState<Partial<Record<Kind, Report>>>({});
  const [errors, setErrors] = useState<Partial<Record<Kind, string>>>({});
  const [busy, setBusy] = useState<Kind | null>(null);
  const run = async (kind: Kind) => {
    setBusy(kind);
    setErrors((e) => ({ ...e, [kind]: '' }));
    try {
      const r = await check(kind, kind === 'site' ? { url: at.url } : { path: at.path });
      setReports((all) => ({ ...all, [kind]: r }));
    } catch (e) {
      setReports((all) => ({ ...all, [kind]: undefined }));
      setErrors((x) => ({ ...x, [kind]: (e as Error).message }));
    }
    setBusy(null);
  };
  const shown = (kind: Kind) => (
    <>
      {errors[kind] && (
        <div role="alert" className="load-bad">
          {errors[kind]}
        </div>
      )}
      {reports[kind] && <Found kind={kind} r={reports[kind]!} change={(r) => setReports((all) => ({ ...all, [kind]: r }))} />}
    </>
  );
  return (
    <div className="panel safety-panel">
      <PanelHead title="Safety" tagline="Weak spots in your own sites and code, and how to mend each. It looks, and never attacks: a clean result is a good sign, not a proof." />
      <Section title="A site or an API of yours">
        <form className="ask-bar" onSubmit={(e) => (e.preventDefault(), void run('site'))}>
          <input aria-label="Address" placeholder="https://example.com" spellCheck={false} value={at.url} onChange={(e) => setAt({ ...at, url: e.target.value })} />
          <button className="btn-primary" disabled={!at.url.trim() || !!busy}>
            {busy === 'site' ? 'Checking…' : 'Check'}
          </button>
        </form>
        <div className="hint">Its certificate, encryption, cookies, and what its headers leave open. Three plain requests, as a browser sends.</div>
        {shown('site')}
      </Section>
      <Section title="A folder of code">
        <form className="ask-bar" onSubmit={(e) => (e.preventDefault(), void run('folder'))}>
          <input aria-label="Folder" placeholder="~/projects/my-app" spellCheck={false} value={at.path} onChange={(e) => setAt({ ...at, path: e.target.value })} />
          <button className="btn-primary" disabled={!at.path.trim() || !!busy}>
            {busy === 'folder' ? 'Reading…' : 'Check the code'}
          </button>
        </form>
        <div className="hint">Secrets written in it, code that lets a caller do too much, handlers without a guard, and what its Docker, Kubernetes and GitHub Actions files leave open. Read on this Mac; nothing leaves it.</div>
        {shown('folder')}
        <div className="skill-do safety-packages">
          <button type="button" className="btn-secondary" disabled={!at.path.trim() || !!busy} onClick={() => run('history')}>
            {busy === 'history' ? 'Reading…' : 'Check its history'}
          </button>
          <span className="hint m-0">Secrets that were taken out of the code, but are still in git. Do this before you make a repository public.</span>
        </div>
        {shown('history')}
        <div className="skill-do safety-packages">
          <button type="button" className="btn-secondary" disabled={!at.path.trim() || !!busy} onClick={() => run('packages')}>
            {busy === 'packages' ? 'Asking…' : 'Check what it depends on'}
          </button>
          <span className="hint m-0">Known weaknesses of its npm and Rust packages. The names and versions of the public ones go to osv.dev, the open list Google runs; those your npm and pnpm settings get from another registry are left out.</span>
        </div>
        {shown('packages')}
      </Section>
    </div>
  );
}

const day = (at: string) => new Date(at).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });

function Found({ kind, r, change }: { kind: Kind; r: Report; change: (r: Report) => void }) {
  const [error, setError] = useState('');
  const setAside = (f: Finding, on: boolean) =>
    post('/aside', { kind, of: r.of, id: f.id, on }).then(
      () => {
        setError('');
        const without = (all: Finding[]) => all.filter((x) => x.id !== f.id);
        change({ ...r, found: on ? without(r.found) : [...r.found, f], aside: on ? [...r.aside, f] : without(r.aside) });
      },
      (e: Error) => setError(e.message),
    );
  const fresh = r.found.filter((f) => f.new).length;
  const [level, setLevel] = useState<Finding['level'] | null>(null);
  const has = (['high', 'medium', 'low'] as const).filter((l) => r.found.some((f) => f.level === l));
  const at = level && has.includes(level) ? level : has[0];
  return (
    <div className="safety-found" role="region" aria-label={TITLES[kind]}>
      <div>
        <b>{r.found.length ? `${r.found.length} to look at` : 'Nothing found'}</b> in <code>{r.of}</code>. <span className="hint m-0">{r.note}</span>
      </div>
      {r.since && (
        <div className="hint m-0">
          Since the check of {day(r.since)}: {fresh} new, {r.mended.length} gone.
        </div>
      )}
      {r.mended.length > 0 && (
        <details className="safety-one">
          <summary>No longer found ({r.mended.length})</summary>
          <ul className="safety-gone">
            {r.mended.map((m, i) => (
              <li key={i}>{m}</li>
            ))}
          </ul>
        </details>
      )}
      {has.length > 0 && (
        <div className="safety-levels" role="group" aria-label="How urgent">
          {has.map((l) => (
            <button key={l} type="button" className={`btn-sm ${l === at ? 'btn-secondary btn-on' : 'btn-ghost'}`} aria-pressed={l === at} onClick={() => setLevel(l)}>
              {LEVELS[l]} ({r.found.filter((f) => f.level === l).length})
            </button>
          ))}
        </div>
      )}
      <ul>
        {r.found
          .filter((f) => f.level === at)
          .map((f) => (
            <li key={f.id}>
              <One f={f} of={r.of} aside={() => void setAside(f, true)} />
            </li>
          ))}
      </ul>
      {r.aside.length > 0 && (
        <details className="safety-one">
          <summary>Set aside ({r.aside.length})</summary>
          <ul>
            {r.aside.map((f) => (
              <li key={f.id} className="skill-do">
                <span>
                  <b>{f.title}</b> <code>{f.where}</code>
                </span>
                <button type="button" className="btn-ghost btn-sm" onClick={() => void setAside(f, false)}>
                  Bring back
                </button>
              </li>
            ))}
          </ul>
        </details>
      )}
      {error && (
        <div role="alert" className="load-bad">
          {error}
        </div>
      )}
    </div>
  );
}

function One({ f, of, aside }: { f: Finding; of: string; aside: () => void }) {
  const [task, setTask] = useState('');
  const [error, setError] = useState('');
  return (
    <details className="safety-one">
      <summary>
        <b>{f.title}</b> {f.new && <span className="safety-new">New</span>} <code>{f.where}</code>
      </summary>
      <p>{f.why}</p>
      <p>
        <b>How to mend it.</b> {f.fix}
      </p>
      <div className="skill-do">
        {task ? (
          <span role="status">Task {task} is in the AI panel.</span>
        ) : (
          <button
            type="button"
            className="btn-secondary btn-sm"
            onClick={() =>
              call<{ short?: string; ref?: string }>('POST', '/tasks', { title: f.title, details: asText(f, of), priority: f.level === 'high' ? 1 : f.level === 'medium' ? 2 : 3 }).then(
                (t) => setTask(t.ref ?? t.short ?? ''),
                (e: Error) => setError(e.message),
              )
            }
          >
            Make it a task
          </button>
        )}
        <CopyButton text={asText(f, of)} />
        <button type="button" className="btn-ghost btn-sm" title="You looked at it and it is all right: it is not counted any more" onClick={aside}>
          Set aside
        </button>
        {error && <span className="load-bad">{error}</span>}
      </div>
    </details>
  );
}
