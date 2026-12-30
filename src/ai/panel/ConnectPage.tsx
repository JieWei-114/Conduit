import { useEffect, useRef, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { CopyButton } from '../../components/AttemptLog';
import { call, clientName, isIdle, useMinute, when, type OpenSession } from './api';
import { plural } from '../../lib/text';
import { PageTitle, ErrorLine, useLoad } from './ui';
import { LS_CLAUDE, readKept, tilde } from './claude';
import { CAPABILITIES, CLIENTS, RULES_FILE, clientsCall, startHint, stateWords, type ClientId, type ClientState, type ClientsValue, type Done, type RulesState } from './clients';

/** Claude Desktop starts its servers as commands, and takes no URL in its config file:
 *  Conduit's own program bridges stdio to Conduit's address (`conduit-app stdio`), with the
 *  address and the token in the server's environment. */
function desktopConfig(helper: string, url: string, token: string): string {
  return JSON.stringify({ mcpServers: { conduit: { command: helper, args: ['stdio'], env: { CONDUIT_MCP_URL: url, CONDUIT_MCP_TOKEN: `Bearer ${token}` } } } }, null, 2);
}

/** Claude Code's `conduit` entry to add by hand: the address and the token. Connect also adds
 *  its headers helper and its hooks. */
function claudeEntry(url: string, token: string): string {
  return JSON.stringify({ type: 'http', url, headers: { Authorization: `Bearer ${token}` } });
}

/** Where the page keeps the project folder last picked for a rules file (this window only). */
const LS_RULES_PROJECT = 'conduit.connect.rulesProject';

function readRulesProject(): string {
  try {
    return localStorage.getItem(LS_RULES_PROJECT) ?? '';
  } catch {
    return '';
  }
}

/** How to connect an assistant, whether one is connected, and what that means. */
export default function ConnectPage() {
  const [client, setClient] = useState<ClientId>('claude-code');
  // `command` and `read`: the development server's, reading the token from its file; the
  // desktop app keeps the token where only Conduit reads it
  const [info, setInfo] = useState<{ ok: boolean; command?: string | null; read?: string | null; url?: string; error?: string } | null>(null);
  const renew = useArmedConfirm();
  const [renewed, setRenewed] = useState<{ ok: boolean; error?: string } | null>(null);
  const [token, setToken] = useState<{ token: string; url: string } | null>(null);
  const [shown, setShown] = useState(false);
  const [test, setTest] = useState<{ ok: boolean; error?: string } | null>(null);
  const status = useLoad(() => call<{ sessions: OpenSession[] }>('GET', '/overview/status'), ['sessions']);
  const clients = useLoad(() => clientsCall<ClientsValue>('GET', ''), ['clients']);
  const loadToken = () =>
    fetch('/api/mcp/token')
      .then((r) => r.json())
      .then((d) => d.ok && setToken(d))
      .catch(() => undefined);
  const newToken = async () => {
    setRenewed(null);
    try {
      const r = await fetch('/api/mcp/token/new', { method: 'POST' }).then((x) => x.json());
      setRenewed(r);
      if (r.ok) {
        await loadToken();
        clients.reload();
      }
    } catch (e) {
      setRenewed({ ok: false, error: (e as Error).message });
    }
  };
  // the clients' files change outside Conduit too (by hand, by the client): read again when the
  // window comes back to the front
  const reload = useRef(clients.reload);
  reload.current = clients.reload;
  useEffect(() => {
    const again = () => document.visibilityState === 'visible' && void reload.current();
    window.addEventListener('focus', again);
    document.addEventListener('visibilitychange', again);
    return () => {
      window.removeEventListener('focus', again);
      document.removeEventListener('visibilitychange', again);
    };
  }, []);
  useEffect(() => {
    void fetch('/api/mcp/info')
      .then((r) => r.json())
      .then(setInfo)
      .catch((e) => setInfo({ ok: false, error: `could not reach Conduit's server (${e?.message ?? e})` }));
    void loadToken();
  }, []);
  const url = token?.url ?? info?.url ?? '';
  const secret = shown ? token?.token ?? '' : '•'.repeat(24);
  const read = info?.read ?? '';
  // a connection that made no call yet (a client's probe beside the one it works in, or one just
  // opened) is counted, not listed: listed, one assistant read as two
  const connected = (status.value?.sessions ?? []).filter((c) => c.calls > 0);
  const quiet = (status.value?.sessions ?? []).length - connected.length;
  const minute = useMinute();
  const home = clients.value?.home ?? null;
  const helper = clients.value?.helper ?? '';
  const states = clients.value?.clients ?? [];
  const current = states.find((c) => c.id === client) ?? null;
  const label = CLIENTS.find((c) => c.id === client)?.label ?? client;

  const claudeCommand = (t: string) => `claude mcp add-json -s user conduit '${claudeEntry(url, t)}'`;
  const byHand: Record<ClientId, { how: string; text: string; copy: string }> = {
    'claude-code': read
      ? { how: 'Run this once in a terminal: it reads the token from its file as it runs, so the token is in neither this page nor your shell history.', text: info?.command ?? '', copy: info?.command ?? '' }
      : { how: 'The command holds the token, and your shell keeps it in its history.', text: claudeCommand(secret), copy: claudeCommand(token?.token ?? '') },
    codex: {
      how: 'Add this to ~/.codex/config.toml. It holds the token: keep the file to yourself.',
      text: `[mcp_servers.conduit]\nurl = "${url}"\nhttp_headers = { Authorization = "Bearer ${secret}" }`,
      copy: `[mcp_servers.conduit]\nurl = "${url}"\nhttp_headers = { Authorization = "Bearer ${token?.token ?? ''}" }`,
    },
    cursor: {
      how: 'Add this to ~/.cursor/mcp.json (or .cursor/mcp.json in a project). It holds the token: keep the file to yourself.',
      text: JSON.stringify({ mcpServers: { conduit: { url, headers: { Authorization: `Bearer ${secret}` } } } }, null, 2),
      copy: JSON.stringify({ mcpServers: { conduit: { url, headers: { Authorization: `Bearer ${token?.token ?? ''}` } } } }, null, 2),
    },
    'claude-desktop': {
      how: "Add this to claude_desktop_config.json (Settings › Developer › Edit Config), then quit and reopen Claude Desktop. It runs Conduit's own program as the server; the token is in its env: keep the file to yourself.",
      text: desktopConfig(helper, url, secret),
      copy: desktopConfig(helper, url, token?.token ?? ''),
    },
    antigravity: {
      how: "Add this to ~/.gemini/config/mcp_config.json (Antigravity: ⋯ › MCP Servers). It holds the token: keep the file to yourself.",
      text: JSON.stringify({ mcpServers: { conduit: { url, headers: { Authorization: `Bearer ${secret}` } } } }, null, 2),
      copy: JSON.stringify({ mcpServers: { conduit: { url, headers: { Authorization: `Bearer ${token?.token ?? ''}` } } } }, null, 2),
    },
    other: {
      how: 'Any assistant that speaks MCP over HTTP (streamable HTTP): this address, with this header on every request.',
      text: `URL:     ${url}\nHeader:  Authorization: Bearer ${secret}`,
      copy: `URL: ${url}\nAuthorization: Bearer ${token?.token ?? ''}`,
    },
  };
  const manual = byHand[client];
  const holdsToken = !(client === 'claude-code' && read);
  const hint = startHint(client);

  return (
    <div className="ai-page connect">
      <div className="ai-page-head">
        <div>
          <PageTitle>Connect an AI assistant</PageTitle>
          <div className="hint m-0">Once connected, it reads and prepares through Conduit, and works by your tasks, notes and rules here.</div>
        </div>
      </div>

      <section className="rules-section" aria-label="Now">
        <h3>Now</h3>
        {connected.length ? (
          <ul className="grant-list">
            {connected.map((c) => (
              <li key={c.id}>
                <span className={`live-dot ${isIdle(c.lastAt, minute) ? 'idle' : ''}`} aria-hidden />
                <span className="grow">
                  {c.project ? (
                    <>
                      {c.project} <span className="faint">· {clientName(c.client)}</span>
                    </>
                  ) : (
                    clientName(c.client) || 'An assistant'
                  )}
                </span>
                {c.agent && <span className="faint">as {c.agent}</span>}
                <span className="faint">
                  since {when(c.startedAt)} · {plural(c.calls, 'call')}
                  {isIdle(c.lastAt, minute) ? ` · idle since ${when(c.lastAt)}` : ''}
                </span>
              </li>
            ))}
          </ul>
        ) : (
          !quiet && <div className="hint">No assistant is connected.</div>
        )}
        {quiet > 0 && <div className="hint">{connected.length ? 'Also ' : ''}{plural(quiet, 'connection')} open that made no call yet.</div>}
        <div className="inline">
          <button
            className="btn-secondary btn-sm"
            onClick={async () => {
              setTest(null);
              try {
                setTest(await fetch('/api/mcp/test', { method: 'POST' }).then((r) => r.json()));
              } catch (e) {
                setTest({ ok: false, error: (e as Error).message });
              }
            }}
          >
            Test the connection
          </button>
          {test && <span className={test.ok ? 'text-ok' : 'text-bad'}>{test.ok ? 'Conduit answers at its address, with its token.' : test.error}</span>}
        </div>
      </section>

      <section className="rules-section" aria-label="Set it up">
        <h3>Set it up</h3>
        <div className="seg seg-sm seg-wrap" role="group" aria-label="Assistant">
          {CLIENTS.map((c) => {
            const st = states.find((x) => x.id === c.id)?.state;
            return (
              <button
                key={c.id}
                type="button"
                className={client === c.id ? 'on' : ''}
                aria-pressed={client === c.id}
                onClick={() => {
                  setClient(c.id);
                  // what is there now, not what was read when the page opened
                  clients.reload();
                }}
              >
                {st && st !== 'off' && <span className={`client-dot ${st}`} aria-hidden />}
                {c.label}
              </button>
            );
          })}
        </div>
        <ErrorLine error={clients.error ?? ''} />
        {client !== 'other' && <ClientCard key={client} state={current} label={label} problem={clients.value?.problem ?? null} home={home} onDone={clients.reload} />}
        <details className="client-by-hand" open={client === 'other' || undefined}>
          <summary>{client === 'other' ? 'Set it up' : 'Or set it up by hand'}</summary>
          <div className="hint">{manual.how}</div>
          {info && !info.ok ? (
            <div className="status bad">{info.error}</div>
          ) : (
            <div className="connect-setup">
              <pre className="cmd-preview break">{manual.text || 'Loading…'}</pre>
              <div className="inline">
                <CopyButton text={manual.copy} label={holdsToken ? 'Copy, with the token' : 'Copy'} />
                {holdsToken && (
                  <button className="btn-ghost btn-sm" onClick={() => setShown((x) => !x)}>
                    {shown ? 'Hide the token' : 'Show the token'}
                  </button>
                )}
              </div>
            </div>
          )}
        </details>
        <div className="hint" data-testid="start-hint">
          Then open a new session: an assistant finds Conduit when a session starts.{' '}
          {hint.prompt ? (
            <>
              In {label}, <code>{hint.prompt}</code> begins with the briefing (your instructions, what Notes holds, where work stands), {hint.say}
            </>
          ) : (
            hint.say
          )}
        </div>
      </section>

      <section className="rules-section" aria-label="What it gets">
        <h3>What {label} gets</h3>
        <div className="md-table">
          <table className="cap-table">
            <thead>
              <tr>
                <th scope="col">What</th>
                <th scope="col">{label}</th>
                <th scope="col">Instead</th>
              </tr>
            </thead>
            <tbody>
              {CAPABILITIES[client].map((c) => (
                <tr key={c.row}>
                  <th scope="row">{c.row}</th>
                  <td>
                    <span className={`cap-mark ${c.has}`} aria-label={c.has === 'yes' ? 'Yes' : c.has === 'partly' ? 'Partly' : 'No'}>
                      {c.has === 'yes' ? '✓' : c.has === 'partly' ? '◐' : '✕'}
                    </span>{' '}
                    {c.how}
                  </td>
                  <td>
                    {c.instead ? (
                      <>
                        <span className="cap-label">Instead: </span>
                        {c.instead}
                      </>
                    ) : (
                      <span className="faint">—</span>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </section>

      <RulesSection client={client} label={label} />

      <section className="rules-section" aria-label="The token">
        <h3>The token</h3>
        <div className="hint">An assistant connects with this token. A new one replaces it at once: every assistant set up with the old one is refused until it is set up again (Connect it again above).</div>
        <div className="inline">
          <button
            className={`btn-secondary btn-sm btn-danger ${renew.showsArmed('t') ? 'btn-on' : ''}`}
            onBlur={renew.disarm}
            onClick={() => (renew.isArmed('t') ? void newToken() : renew.arm('t'))}
          >
            {renew.showsArmed('t') ? confirmLabel('make a new one: the old token stops working') : 'Make a new token'}
          </button>
          {renewed && <span className={renewed.ok ? 'text-ok' : 'text-bad'}>{renewed.ok ? 'A new token is in place: connect your assistants again.' : renewed.error}</span>}
        </div>
      </section>

      <section className="rules-section" aria-label="What it means">
        <h3>What it means</h3>
        <ul className="connect-notes">
          <li>What the assistant reads (a response, rows, log lines) is sent to its provider. Secrets are masked first, always.</li>
          <li>It reads only what you let it (AI can read, on each saved item; see Rules).</li>
          <li>Every change waits for you: a request you send, a change you confirm, a proposal you approve in the inbox.</li>
          <li>You can pause it at once, or switch any tool off, in Rules; every call it makes is in Activity.</li>
        </ul>
      </section>
    </div>
  );
}

/** One client: its state, what Connect writes where, Connect and Remove, and what they did. */
function ClientCard({ state, label, problem, home, onDone }: { state: ClientState | null; label: string; problem: string | null; home: string | null; onDone: () => void }) {
  const [busy, setBusy] = useState<'connect' | 'remove' | null>(null);
  const [done, setDone] = useState<{ what: 'connect' | 'remove'; value: Done['done'] } | null>(null);
  const [error, setError] = useState('');
  const remove = useArmedConfirm();
  if (!state) return <div className="hint">Loading…</div>;
  const words = stateWords(state.state);
  const run = async (what: 'connect' | 'remove') => {
    setBusy(what);
    setError('');
    setDone(null);
    try {
      const r = await clientsCall<Done>('POST', `/${what}`, { client: state.id });
      setDone({ what, value: r.done });
      onDone();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(null);
    }
  };
  return (
    <div className="client-card" aria-label={`${label} setup`}>
      <div className="client-head">
        <b>{label}</b>
        <span className={`badge ${words.tone ? `badge-${words.tone}` : ''}`} data-testid="client-state">
          {words.text}
        </span>
      </div>
      {state.changes.length > 0 && (
        <ul className="client-changes">
          {state.changes.map((c) => (
            <li key={c}>{c}</li>
          ))}
        </ul>
      )}
      <div className="hint m-0">
        {state.state === 'off' ? 'Connect writes' : 'Conduit keeps'}, for you in every project, only its own entries (the rest of each file is left as it is, and a copy of it is kept first):
      </div>
      <ul className="client-files">
        {state.files.map((f) => (
          <li key={f.path}>
            <code className="cc-path">{tilde(f.path, home)}</code> <span className="faint">· {f.what}</span>
          </li>
        ))}
      </ul>
      {state.id === 'codex' && <div className="hint m-0">Codex runs a new hook only once it is trusted: Connect trusts Conduit's three in config.toml, as Codex's /hooks review would.</div>}
      {state.id === 'claude-desktop' && <div className="hint m-0">Claude Desktop takes no address in this file, only a command: the entry runs Conduit's own program as the server (no Node.js needed). It runs no hooks.</div>}
      {problem && <div className="status bad">{problem}</div>}
      <div className="inline">
        <button className="btn-primary btn-sm" disabled={!!busy || !!problem} onClick={() => void run('connect')}>
          {busy === 'connect' ? 'Connecting…' : state.state === 'off' ? `Connect ${label}` : 'Connect again'}
        </button>
        {state.state !== 'off' && (
          <button
            className={`btn-secondary btn-sm btn-danger ${remove.showsArmed('r') ? 'btn-on' : ''}`}
            disabled={!!busy}
            onBlur={remove.disarm}
            onClick={() => (remove.isArmed('r') ? (remove.disarm(), void run('remove')) : remove.arm('r'))}
          >
            {busy === 'remove' ? 'Removing…' : remove.showsArmed('r') ? confirmLabel("remove Conduit's entries") : 'Remove'}
          </button>
        )}
      </div>
      <ErrorLine error={error} />
      {done && (
        <div className="client-done" role="status">
          <div className="text-ok">
            {done.what === 'connect'
              ? done.value.written.length
                ? `Connected: open a new ${label} session (or restart it), and Conduit is there.`
                : 'Already connected as Connect would write it: nothing changed.'
              : done.value.written.length
                ? `Removed Conduit's entries from ${label}.`
                : 'Nothing of Conduit was there to remove.'}
          </div>
          {done.value.written.map((w) => (
            <div key={w.path} className="hint m-0">
              {w.created ? 'Made' : 'Changed'} <code className="cc-path">{tilde(w.path, home)}</code>
              {w.backup && (
                <>
                  ; a copy of what it held is in <code className="cc-path" title={w.backup}>{tilde(w.backup.replace(/\/[^/]*$/, ''), home)}</code>
                </>
              )}
            </div>
          ))}
          {done.value.notes.map((n) => (
            <div key={n} className="hint m-0">
              {n}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

/** The rules file of a client in a project: what Add writes, shown before, and Add or Remove. */
function RulesSection({ client, label }: { client: ClientId; label: string }) {
  const file = RULES_FILE[client];
  const [project, setProject] = useState(readRulesProject);
  const [asked, setAsked] = useState(project);
  const [state, setState] = useState<RulesState | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState('');
  const known = readKept((() => {
    try {
      return localStorage.getItem(LS_CLAUDE);
    } catch {
      return null;
    }
  })()).projects;
  useEffect(() => {
    setState(null);
    setError('');
    setSaid('');
    if (!file || !asked.trim()) return;
    let live = true;
    clientsCall<RulesState>('GET', `/rules?client=${client}&project=${encodeURIComponent(asked)}`)
      .then((s) => live && setState(s))
      .catch((e) => live && setError((e as Error).message));
    return () => {
      live = false;
    };
  }, [client, asked, file]);
  if (!file) {
    return (
      <section className="rules-section" aria-label="Rules file">
        <h3>Rules file</h3>
        <div className="hint">
          {label} reads no rules file from a project. In a Claude Project, add this line to the project's instructions:
        </div>
        <pre className="cmd-preview break">Conduit (MCP server conduit) is connected: call its briefing tool before anything else in a new chat, and again with again: true after your context is compacted.</pre>
        <CopyButton text="Conduit (MCP server conduit) is connected: call its briefing tool before anything else in a new chat, and again with again: true after your context is compacted." />
      </section>
    );
  }
  const write = async (add: boolean) => {
    setBusy(true);
    setError('');
    setSaid('');
    try {
      const r = await clientsCall<{ written: { path: string; backup: string | null } | null; state: RulesState }>('POST', '/rules', { client, project: asked, add });
      setState(r.state);
      setSaid(add ? (r.written ? 'Added.' : 'It was there already: nothing added.') : r.written ? (r.state.exists ? 'Removed the block.' : 'Removed the file: only the block was in it.') : 'It was not there.');
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const pick = (p: string) => {
    setAsked(p.trim());
    try {
      localStorage.setItem(LS_RULES_PROJECT, p.trim());
    } catch {
      /* kept for this visit only */
    }
  };
  return (
    <section className="rules-section" aria-label="Rules file">
      <h3>Rules file</h3>
      <div className="hint">
        A fallback for what {label}'s hooks cannot do: one short block in a project's <code>{file}</code> that tells it to call Conduit's briefing first. Written only when you click, between Conduit's markers, never twice; Remove takes out only the block.
      </div>
      <form
        className="inline rules-project"
        onSubmit={(e) => {
          e.preventDefault();
          pick(project);
        }}
      >
        <input aria-label="Project folder" list="connect-known-projects" placeholder="A project folder: /path/to/project or ~/…" value={project} onChange={(e) => setProject(e.target.value)} />
        <datalist id="connect-known-projects">
          {known.map((p) => (
            <option key={p} value={p} />
          ))}
        </datalist>
        <button className="btn-secondary btn-sm" disabled={!project.trim()}>
          Show
        </button>
      </form>
      <ErrorLine error={error} />
      {state && (
        <div className="connect-setup">
          <div className="hint m-0">
            <code className="cc-path">{state.path}</code> · {state.has ? 'has the block' : state.exists ? 'has no block yet' : 'not there yet'}
          </div>
          {state.problem && <div className="status bad">{state.problem}</div>}
          {!state.has && !state.problem && (
            <>
              <div className="hint m-0">{state.creates ? 'Add makes the file with:' : 'Add puts this at its end:'}</div>
              <pre className="cmd-preview break" data-testid="rules-preview">
                {state.adds}
              </pre>
            </>
          )}
          <div className="inline">
            {!state.has && (
              <button className="btn-primary btn-sm" disabled={busy || !!state.problem} onClick={() => void write(true)}>
                Add to {file}
              </button>
            )}
            {state.has && (
              <button className="btn-secondary btn-sm" disabled={busy || !!state.problem} onClick={() => void write(false)}>
                Remove from {file}
              </button>
            )}
            {said && <span className="text-ok">{said}</span>}
          </div>
        </div>
      )}
    </section>
  );
}
