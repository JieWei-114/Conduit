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
}
interface Report {
  of: string;
  note: string;
  found: Finding[];
}
type Kind = 'site' | 'folder' | 'packages';

const LEVELS = { high: 'Mend now', medium: 'Mend soon', low: 'Good to mend' } as const;
const TITLES: Record<Kind, string> = { site: 'The site', folder: 'The code', packages: 'What it depends on' };

const check = (kind: Kind, body: unknown) => answered<Report>({ method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }, `/${kind}`, '/api/safety');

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
      {reports[kind] && <Found title={TITLES[kind]} r={reports[kind]!} />}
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
        <div className="hint">Secrets written in it, settings files kept in git, and NestJS handlers without a guard. Read on this Mac; nothing leaves it.</div>
        {shown('folder')}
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

function Found({ title, r }: { title: string; r: Report }) {
  const [level, setLevel] = useState<Finding['level'] | null>(null);
  const has = (['high', 'medium', 'low'] as const).filter((l) => r.found.some((f) => f.level === l));
  const at = level && has.includes(level) ? level : has[0];
  return (
    <div className="safety-found" role="region" aria-label={title}>
      <div>
        <b>{r.found.length ? `${r.found.length} to look at` : 'Nothing found'}</b> in <code>{r.of}</code>. <span className="hint m-0">{r.note}</span>
      </div>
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
          .map((f, i) => (
            <li key={`${f.where} ${f.title} ${i}`}>
              <One f={f} of={r.of} />
            </li>
          ))}
      </ul>
    </div>
  );
}

function One({ f, of }: { f: Finding; of: string }) {
  const [task, setTask] = useState('');
  const [error, setError] = useState('');
  return (
    <details className="safety-one">
      <summary>
        <b>{f.title}</b> <code>{f.where}</code>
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
        {error && <span className="load-bad">{error}</span>}
      </div>
    </details>
  );
}
