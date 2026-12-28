import { useEffect, useState } from 'react';
import { PanelHead, Section, usePersist } from '../../components/ui';
import { CopyButton } from '../../components/AttemptLog';
import { answered, call } from '../../ai/panel/api';
import { Checklist, type Listed } from './Checklist';

const LS = 'conduit.safety.v1';

interface Finding {
  /** The check it belongs to. */
  check: string;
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
export interface Report {
  of: string;
  note: string;
  /** `looked`: how much there was to look at; `hidden`: found, but too many to be sent. */
  checks: { id: string; looked: number; unread: number; hidden: number }[];
  found: Finding[];
  /** Those the user looked at and set aside. */
  aside: Finding[];
  /** What the last check found and this one did not. */
  mended: string[];
  /** When the last check was; null: this is the first. */
  since: string | null;
}
export type Kind = 'site' | 'folder' | 'history' | 'packages' | 'scan';

const LEVELS = { high: 'Mend now', medium: 'Mend soon', low: 'Good to mend' } as const;
const TITLES: Record<Kind, string> = { site: 'The site', folder: 'The code', history: 'Its history', packages: 'What it depends on', scan: 'Active scan' };

const post = <T,>(path: string, body: unknown) => answered<T>({ method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }, path, '/api/safety');
const check = (kind: Kind, body: unknown) => post<Report>(`/${kind}`, body);

/** A finding as a task or a message says it. */
export const asText = (f: Finding, of: string) => `${f.title}\n\nWhere: ${f.where}\nIn: ${of}\n\n${f.why}\n\nHow to mend it: ${f.fix}`;

function saved(): { url: string; path: string; report: string } {
  try {
    return { url: '', path: '', report: '', ...JSON.parse(localStorage.getItem(LS) ?? '{}') };
  } catch {
    return { url: '', path: '', report: '' };
  }
}

/** Weak spots in the user's own sites and code, each with how to mend it. It looks, and never attacks. */
export default function SafetyPanel() {
  const [at, setAt] = useState(saved);
  usePersist(LS, at, () => JSON.stringify(at));
  const [reports, setReports] = useState<Partial<Record<Kind, Report>>>({});
  const [errors, setErrors] = useState<Partial<Record<Kind, string>>>({});
  const [busy, setBusy] = useState<Kind | null>(null);
  const [all, setAll] = useState<Listed | null>(null);
  const [listError, setListError] = useState('');
  useEffect(() => {
    answered<Listed>({}, '/checks', '/api/safety').then(setAll, (e: Error) => setListError(e.message));
  }, []);
  /** The one check whose findings are shown. */
  const [only, setOnly] = useState<{ kind: Kind; check: string } | null>(null);
  useEffect(() => {
    if (only) document.getElementById(`safety-${only.kind}`)?.scrollIntoView({ block: 'nearest' });
  }, [only]);
  const run = async (kind: Kind) => {
    setBusy(kind);
    setOnly(null);
    setErrors((e) => ({ ...e, [kind]: '' }));
    try {
      const r = await check(kind, kind === 'site' ? { url: at.url } : { path: kind === 'scan' ? at.report : at.path });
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
      {reports[kind] && (
        <Found
          kind={kind}
          r={reports[kind]!}
          change={(r) => setReports((all) => ({ ...all, [kind]: r }))}
          only={only?.kind === kind ? { check: only.check, name: all?.checks.find((c) => c.id === only.check)?.name ?? '' } : null}
          clear={() => setOnly(null)}
        />
      )}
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
        <div className="hint">Its certificate, encryption, cookies, what its headers leave open, scripts from elsewhere, and whether files like .env are served. At most 13 plain requests, which only read.</div>
        {shown('site')}
      </Section>
      <Section title="A folder of code">
        <form className="ask-bar" onSubmit={(e) => (e.preventDefault(), void run('folder'))}>
          <input aria-label="Folder" placeholder="~/projects/my-app" spellCheck={false} value={at.path} onChange={(e) => setAt({ ...at, path: e.target.value })} />
          <button className="btn-primary" disabled={!at.path.trim() || !!busy}>
            {busy === 'folder' ? 'Reading…' : 'Check the code'}
          </button>
        </form>
        <div className="hint">Secrets written in it, code that lets a caller do too much, handlers without a guard, and what its Docker, Kubernetes, Terraform and GitHub Actions files leave open. Read on this Mac; nothing leaves it.</div>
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
          <span className="hint m-0">Known weaknesses of its npm, Python, Go, PHP, Ruby and Rust packages. The names and versions of the public ones go to osv.dev, the open list Google runs; those your settings get from another registry are left out.</span>
        </div>
        {shown('packages')}
      </Section>
      <Section title="Active scan (OWASP ZAP)">
        <form className="ask-bar" onSubmit={(e) => (e.preventDefault(), void run('scan'))}>
          <input aria-label="ZAP report" placeholder="~/report.json" spellCheck={false} value={at.report} onChange={(e) => setAt({ ...at, report: e.target.value })} />
          <button className="btn-primary" disabled={!at.report.trim() || !!busy}>
            {busy === 'scan' ? 'Reading…' : 'Import ZAP report'}
          </button>
        </form>
        <div className="hint">
          ZAP, an open-source scanner, tests a running service: use it on your own only. This command visits its pages and reads the answers, and sends no attack. Run it, then bring its report here:
          <br />
          <code>docker run --rm -v "$PWD:/zap/wrk" zaproxy/zap-stable zap-baseline.py -t http://host.docker.internal:PORT -J report.json</code>
        </div>
        {shown('scan')}
      </Section>
      <Section title="Checklist">
        <div className="hint">What passed, what to look at, and what nothing here checks. A pass means nothing was found, not that nothing is there.</div>
        {listError && (
          <div role="alert" className="load-bad">
            {listError}
          </div>
        )}
        {all && <Checklist all={all} reports={reports} open={(kind, check) => setOnly({ kind, check })} />}
      </Section>
    </div>
  );
}

const day = (at: string) => new Date(at).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });

function Found({ kind, r, change, only, clear }: { kind: Kind; r: Report; change: (r: Report) => void; only: { check: string; name: string } | null; clear: () => void }) {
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
  const picked = only && r.found.some((f) => f.check === only.check) ? only : null;
  const at = level && has.includes(level) ? level : has[0];
  return (
    <div className="safety-found" id={`safety-${kind}`} role="region" aria-label={TITLES[kind]}>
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
            <button key={l} type="button" className={`btn-sm ${!picked && l === at ? 'btn-secondary btn-on' : 'btn-ghost'}`} aria-pressed={!picked && l === at} onClick={() => (setLevel(l), clear())}>
              {LEVELS[l]} ({r.found.filter((f) => f.level === l).length})
            </button>
          ))}
        </div>
      )}
      {picked && (
        <div className="hint m-0">
          Only what belongs to “{picked.name}”.{' '}
          <button type="button" className="btn-ghost btn-sm" onClick={clear}>
            Show all
          </button>
        </div>
      )}
      <ul>
        {r.found
          .filter((f) => (picked ? f.check === picked.check : f.level === at))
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
