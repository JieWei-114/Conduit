import { useEffect, useRef, useState } from 'react';
import { RESET_FLAG } from '../../lib/storeStatus';
import { discardPending, LongField, PanelHead, Section } from '../../components/ui';
import { Backups } from './Backups';
import { formProblems } from './settingsForm';

interface Values {
  port: number | null;
  webhookPort: number | null;
  dataDir: string | null;
}

interface View {
  ok: boolean;
  error?: string;
  /** the chosen folder already has Conduit's files */
  hasFiles?: boolean;
  saved: Values;
  running: { port: number; webhookPort: number; dataDir: string };
  defaults: { port: number; dataDir: string };
  file: string;
  restartNeeded: boolean;
  canRestart: boolean;
  overridden?: { port: boolean; dataDir: boolean };
  notice?: string | null;
}

interface Form {
  port: string;
  webhookPort: string;
  dataDir: string;
}

const toForm = (v: Values): Form => ({
  port: v.port != null ? String(v.port) : '',
  webhookPort: v.webhookPort != null ? String(v.webhookPort) : '',
  dataDir: v.dataDir ?? '',
});

/** Conduit's server answers JSON; anything else (it is gone, say) becomes an error. */
async function call(path: string, init?: RequestInit): Promise<View> {
  let r: Response;
  try {
    r = await fetch(path, init);
  } catch (e) {
    return { ok: false, error: `Conduit's server did not answer (${(e as Error)?.message ?? e})` } as View;
  }
  const text = await r.text().catch(() => '');
  try {
    return JSON.parse(text) as View;
  } catch {
    return { ok: false, error: text.trim() || `the server answered ${r.status} ${r.statusText}`.trim() } as View;
  }
}

/** How long a restart may take before the page says it did not happen. */
const RESTART_WAIT_MS = 15_000;

/** Where Conduit listens and keeps its files. Saved now, applied when Conduit restarts. */
export default function SettingsPanel({ onClose, backTo }: { onClose: () => void; backTo: string }) {
  const [view, setView] = useState<View | null>(null);
  const [form, setForm] = useState<Form>({ port: '', webhookPort: '', dataDir: '' });
  const [error, setError] = useState('');
  const [hasFiles, setHasFiles] = useState(false);
  const [busy, setBusy] = useState<'' | 'save' | 'restart'>('');
  // the restart's "did not happen" timer: gone with the page, so it never sets state after
  const restartTimer = useRef<ReturnType<typeof setTimeout>>();
  useEffect(() => () => clearTimeout(restartTimer.current), []);

  const show = (v: View) => {
    setHasFiles(!!v.hasFiles);
    if (!v.ok) return setError(v.error ?? 'unknown error');
    setError('');
    setView(v);
    setForm(toForm(v.saved));
  };

  const reload = () => {
    setError('');
    call('/api/settings').then(show);
  };
  useEffect(reload, []);

  const dirty = !!view && JSON.stringify(form) !== JSON.stringify(toForm(view.saved));

  const save = async (useExisting = false) => {
    setBusy('save');
    const v = await call('/api/settings', {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ ...form, useExisting }),
    });
    setBusy('');
    show(v);
  };

  const restart = async () => {
    setBusy('restart');
    // the page's own data is saved first: the restart does not wait for it
    const flush = (window as unknown as { __conduitFlush?: () => Promise<void> }).__conduitFlush;
    await flush?.().catch(() => undefined);
    const v = await call('/api/settings/restart', { method: 'POST' });
    if (!v.ok) {
      setBusy('');
      setError(v.error ?? 'unknown error');
      return;
    }
    // on success this window closes and Conduit opens again; if it is still here, say so
    clearTimeout(restartTimer.current);
    restartTimer.current = setTimeout(() => {
      setBusy('');
      setError('Conduit did not restart. Quit it and open it again to apply the settings.');
    }, RESTART_WAIT_MS);
  };

  const set = (k: keyof Form) => (e: React.ChangeEvent<HTMLInputElement>) => setForm((f) => ({ ...f, [k]: e.target.value }));
  // checked as typed, the way the server checks them: Save waits until every field is right
  const problems = formProblems(form, view?.defaults.port ?? 7788);
  const invalid = !!(problems.port || problems.webhookPort || problems.dataDir);
  const canSave = dirty && !busy && !invalid;
  const onEnter = (e: React.KeyboardEvent) => e.key === 'Enter' && canSave && save();
  // Esc goes back to the panel Settings was opened over, unless a field is being typed in
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // a dialog open on top (⌘K, a confirmation) takes its own Esc
      if (e.key !== 'Escape' || e.defaultPrevented || document.querySelector('[role="dialog"]')) return;
      const el = document.activeElement;
      if (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) return el.blur();
      onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);
  // the receiver port shown as the default follows a valid port only (never 69999 for 69998)
  const portShown = (!problems.port && Number(form.port)) || view?.defaults.port || 7788;
  // as the server picks it: the next port, or the one before at the very top
  const webhookShown = portShown >= 65535 ? portShown - 1 : portShown + 1;

  return (
    <div className="settings">
      <div className="settings-inner">
        <PanelHead
          title="Settings"
          tagline="Where Conduit listens and keeps its files. Changes apply when Conduit restarts."
          actions={
            <button type="button" className="btn-secondary btn-sm" title={`Back to ${backTo} (Esc)`} onClick={onClose}>
              ← Back to {backTo}
            </button>
          }
        />
        {!view && !error && <div className="hint">Loading…</div>}
        {view?.notice && <div className="status warn">{view.notice}</div>}
        {(view?.overridden?.port || view?.overridden?.dataDir) && (
          <div className="status warn">
            This run was started with {[view.overridden.port && '--port', view.overridden.dataDir && '--data'].filter(Boolean).join(' and ')}
            , which {view.overridden.port && view.overridden.dataDir ? 'win' : 'wins'} over the saved{' '}
            {[view.overridden.port && 'port', view.overridden.dataDir && 'data folder'].filter(Boolean).join(' and ')}.
            Saved values apply to a run started without {view.overridden.port && view.overridden.dataDir ? 'them' : 'it'}.
          </div>
        )}
        {view && (
          <>
            <Section title="Ports" hint="Both listen on this machine only.">
              <div className="row">
                <div>
                  <label className="field-first" htmlFor="set-port">
                    Port
                  </label>
                  <input
                    id="set-port"
                    inputMode="numeric"
                    aria-invalid={!!problems.port}
                    value={form.port}
                    placeholder={String(view.defaults.port)}
                    onChange={set('port')}
                    onKeyDown={onEnter}
                  />
                </div>
                <div>
                  <label className="field-first" htmlFor="set-webhook-port">
                    Webhook receiver port
                  </label>
                  <input
                    id="set-webhook-port"
                    inputMode="numeric"
                    aria-invalid={!!problems.webhookPort}
                    value={form.webhookPort}
                    placeholder={String(webhookShown)}
                    onChange={set('webhookPort')}
                    onKeyDown={onEnter}
                  />
                </div>
              </div>
              {(problems.port || problems.webhookPort) && (
                <div className="hint text-bad" role="alert">
                  {[problems.port, problems.webhookPort].filter(Boolean).join(' ')}
                </div>
              )}
              <div className="hint">
                The window and its API use the port. Webhook callers, or a tunnel, use the receiver port; empty means the
                port after the first. Running now on {view.running.port} and {view.running.webhookPort}.
              </div>
            </Section>
            <Section title="Data folder" hint="Saved connections and requests, and the AI panel's tasks, notes and sessions, are kept here; their secrets and the AI token are in the Keychain.">
              <LongField
                aria-label="Data folder"
                value={form.dataDir}
                spellCheck={false}
                placeholder={view.defaults.dataDir}
                aria-invalid={!!problems.dataDir}
                onChange={(v) => setForm((f) => ({ ...f, dataDir: v }))}
                onEnter={() => canSave && save()}
              />
              {problems.dataDir && (
                <div className="hint text-bad" role="alert">
                  {problems.dataDir}
                </div>
              )}
              <div className="hint">
                A full path, or one starting with ~; empty means the default. On restart the files move to the new
                folder. If it already has Conduit's files, nothing is overwritten: you can use the files there instead.
                In use now:{' '}
                <code>{view.running.dataDir}</code>
              </div>
            </Section>
            <OpenAtLogin />
            <div className="inline mt-2">
              <button
                type="button"
                className="btn-primary"
                disabled={!canSave}
                title={invalid ? 'Correct the fields marked in red first' : undefined}
                onClick={() => save()}
              >
                {busy === 'save' ? 'Saving…' : 'Save'}
              </button>
              {dirty && (
                <button type="button" className="btn-ghost" disabled={!!busy} onClick={() => setForm(toForm(view.saved))}>
                  Discard changes
                </button>
              )}
            </div>
            {view.restartNeeded && !dirty && (
              <div className="status warn mt-3">
                <span>Saved. Conduit uses these after a restart.</span>
                {view.canRestart ? (
                  <button
                    type="button"
                    className="btn-secondary btn-sm"
                    style={{ marginLeft: 'auto' }}
                    disabled={!!busy}
                    onClick={restart}
                  >
                    {busy === 'restart' ? 'Restarting…' : 'Restart now'}
                  </button>
                ) : (
                  <span>Stop the development server and start it again.</span>
                )}
              </div>
            )}
          </>
        )}
        {error && (
          <div className="status bad mt-3">
            <span>{error}</span>
            {hasFiles && (
              <button type="button" className="btn-secondary btn-sm" style={{ marginLeft: 'auto' }} disabled={!!busy} onClick={() => save(true)}>
                Use the files there
              </button>
            )}
            {!view && (
              <button type="button" className="btn-secondary btn-sm" style={{ marginLeft: 'auto' }} onClick={reload}>
                Try again
              </button>
            )}
          </div>
        )}
        {view && (
          <div className="hint mt-4">
            These settings are kept in <code>{view.file}</code>.
          </div>
        )}
        <Backups />
        <DangerZone />
      </div>
    </div>
  );
}

/** The word typed to confirm Reset data. */
const RESET_WORD = 'reset';

/** Reset data: every saved connection, request, form and secret erased. Typed to confirm, as it
 *  cannot be undone; the window then reloads, which ends what runs in it (commands, follows,
 *  streams) before the wipe, so none of it writes after (see `RESET_FLAG`). */
function DangerZone() {
  const [typed, setTyped] = useState('');
  const [busy, setBusy] = useState(false);
  const ready = typed.trim().toLowerCase() === RESET_WORD;
  const erase = async () => {
    setBusy(true);
    // nothing waiting to be saved goes out after this
    await discardPending();
    try {
      sessionStorage.setItem(RESET_FLAG, '1');
    } catch {
      // no session storage: wiped from here, as before, then reloaded
      localStorage.clear();
      await fetch('/api/store', { method: 'DELETE' }).catch(() => undefined);
    }
    location.reload();
  };
  return (
    <section id="danger-zone" className="danger-zone mt-4" aria-labelledby="danger-zone-title">
      <h2 id="danger-zone-title" className="danger-zone-title">
        Danger zone
      </h2>
      <div className="danger-zone-row">
        <div className="grow">
          <b>Reset data</b>
          <div className="hint m-0">
            Erases every saved connection, request, form and environment, and their secrets in the Keychain. The AI panel's
            tasks, notes and sessions are kept. It cannot be undone, and no backup holds what it erases: what runs in this window (commands, follows, streams)
            stops first, then Conduit reloads empty.
          </div>
        </div>
      </div>
      <label htmlFor="reset-confirm">
        Type <b>{RESET_WORD}</b> to confirm
      </label>
      <div className="inline">
        <input
          id="reset-confirm"
          className="grow"
          value={typed}
          spellCheck={false}
          autoComplete="off"
          disabled={busy}
          onChange={(e) => setTyped(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && ready && !busy && void erase()}
        />
        <button type="button" className="btn-primary btn-danger-solid" disabled={!ready || busy} onClick={() => void erase()}>
          {busy ? 'Erasing…' : 'Erase all saved data'}
        </button>
      </div>
    </section>
  );
}

/** Conduit opened when the user logs in, so an assistant can always reach the tasks and notes
 *  it picks up from (offered only when this is the installed app). */
function OpenAtLogin() {
  const [state, setState] = useState<{ available: boolean; on?: boolean } | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    fetch('/api/settings/login')
      .then((r) => r.json())
      .then(setState, () => setState({ available: false }));
  }, []);
  if (!state?.available) return null;
  const toggle = async (on: boolean) => {
    setState((s) => (s ? { ...s, on } : s));
    try {
      const r = await (await fetch('/api/settings/login', { method: 'PUT', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ on }) })).json();
      if (!r.ok) throw new Error(r.error);
      setError('');
    } catch (e) {
      setState((s) => (s ? { ...s, on: !on } : s));
      setError((e as Error).message);
    }
  };
  return (
    <Section title="Start" hint="An AI assistant reaches your tasks, notes and handoffs only while Conduit runs.">
      <label className="check">
        <input type="checkbox" checked={!!state.on} onChange={(e) => void toggle(e.target.checked)} />
        Open Conduit when you log in
      </label>
      {error && <div className="status bad">{error}</div>}
    </Section>
  );
}
