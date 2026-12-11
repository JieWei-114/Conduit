import { useEffect, useState } from 'react';
import { useArmedConfirm } from '../../hooks/useArmedConfirm';
import { CopyButton } from '../../components/AttemptLog';
import { call, isIdle, useMinute, when, type OpenSession } from './api';
import { plural } from '../../lib/text';
import { useLoad } from './ui';

type Client = 'claude-code' | 'codex' | 'cursor' | 'other';
const CLIENTS: { id: Client; label: string }[] = [
  { id: 'claude-code', label: 'Claude Code' },
  { id: 'codex', label: 'Codex' },
  { id: 'cursor', label: 'Cursor' },
  { id: 'other', label: 'Other' },
];

/** How to connect an assistant, whether one is connected, and what that means. */
export default function ConnectPage() {
  const [client, setClient] = useState<Client>('claude-code');
  // `command` and `read`: the development server's, reading the token from its file; the
  // desktop app keeps the token where only Conduit reads it
  const [info, setInfo] = useState<{ ok: boolean; command?: string | null; read?: string | null; url?: string; error?: string } | null>(null);
  const [adding, setAdding] = useState(false);
  const [added, setAdded] = useState<{ ok: boolean; error?: string } | null>(null);
  const renew = useArmedConfirm();
  const [renewed, setRenewed] = useState<{ ok: boolean; error?: string } | null>(null);
  const [token, setToken] = useState<{ token: string; url: string } | null>(null);
  const [shown, setShown] = useState(false);
  const [test, setTest] = useState<{ ok: boolean; error?: string } | null>(null);
  const status = useLoad(() => call<{ sessions: OpenSession[] }>('GET', '/overview/status'), ['sessions']);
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
        setAdded(null);
        await loadToken();
      }
    } catch (e) {
      setRenewed({ ok: false, error: (e as Error).message });
    }
  };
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
  const addToClaude = async () => {
    setAdding(true);
    setAdded(null);
    try {
      setAdded(await fetch('/api/mcp/claude-add', { method: 'POST' }).then((r) => r.json()));
    } catch (e) {
      setAdded({ ok: false, error: (e as Error).message });
    } finally {
      setAdding(false);
    }
  };
  const claudeCommand = (t: string) => `claude mcp add --transport http -s user conduit ${url} --header "Authorization: Bearer ${t}"`;
  const connected = status.value?.sessions ?? [];
  const minute = useMinute();

  const setup: Record<Client, { how: string; text: string; copy: string }> = {
    'claude-code': read
      ? {
          how: 'Run this once in a terminal. It reads the token from its file as it runs, so the token is in neither this page nor your shell history.',
          text: info?.command ?? '',
          copy: info?.command ?? '',
        }
      : {
          how: 'Add to Claude Code runs this for you, once, for every project: the token goes straight to Claude Code, in neither this page nor your shell history. By hand, the command holds the token, and your shell keeps it in its history.',
          text: claudeCommand(secret),
          copy: claudeCommand(token?.token ?? ''),
        },
    codex: {
      how: 'Add this to ~/.codex/config.toml, and give Codex the token in the CONDUIT_MCP_TOKEN environment variable (for example in your shell profile, as below).',
      text: `[mcp_servers.conduit]\nurl = "${url}"\nbearer_token_env_var = "CONDUIT_MCP_TOKEN"\n\n# in ~/.zshrc:\nexport CONDUIT_MCP_TOKEN="${read ? `$(${read})` : secret}"`,
      copy: `[mcp_servers.conduit]\nurl = "${url}"\nbearer_token_env_var = "CONDUIT_MCP_TOKEN"\n\n# in ~/.zshrc:\nexport CONDUIT_MCP_TOKEN="${read ? `$(${read})` : (token?.token ?? '')}"`,
    },
    cursor: {
      how: "Add this to Cursor's mcp.json (~/.cursor/mcp.json, or .cursor/mcp.json in a project). It holds the token: keep the file to yourself.",
      text: JSON.stringify({ mcpServers: { conduit: { url, headers: { Authorization: `Bearer ${secret}` } } } }, null, 2),
      copy: JSON.stringify({ mcpServers: { conduit: { url, headers: { Authorization: `Bearer ${token?.token ?? ''}` } } } }, null, 2),
    },
    other: {
      how: 'Any assistant that speaks MCP over HTTP (streamable HTTP): this address, with this header on every request.',
      text: `URL:     ${url}\nHeader:  Authorization: Bearer ${secret}`,
      copy: `URL: ${url}\nAuthorization: Bearer ${token?.token ?? ''}`,
    },
  };
  const s = setup[client];
  const holdsToken = client === 'cursor' || client === 'other' || (!read && (client === 'claude-code' || client === 'codex'));

  return (
    <div className="ai-page connect">
      <div className="ai-page-head">
        <div>
          <h2>Connect an AI assistant</h2>
          <div className="hint m-0">Once connected, it reads and prepares through Conduit, and works by your tasks, memory and rules here.</div>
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
                      {c.project} <span className="faint">· {c.client}</span>
                    </>
                  ) : (
                    c.client || 'An assistant'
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
          <div className="hint">No assistant is connected.</div>
        )}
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
          {CLIENTS.map((c) => (
            <button key={c.id} type="button" className={client === c.id ? 'on' : ''} aria-pressed={client === c.id} onClick={() => setClient(c.id)}>
              {c.label}
            </button>
          ))}
        </div>
        <div className="hint">{s.how}</div>
        {info && !info.ok ? (
          <div className="status bad">{info.error}</div>
        ) : (
          <div className="connect-setup">
            {client === 'claude-code' && !read && (
              <div className="inline">
                <button className="btn-primary btn-sm" disabled={adding || !token} onClick={() => void addToClaude()}>
                  {adding ? 'Adding…' : 'Add to Claude Code'}
                </button>
                {added && <span className={added.ok ? 'text-ok' : 'text-bad'}>{added.ok ? 'Added: open a new Claude Code session, and Conduit is there.' : added.error}</span>}
              </div>
            )}
            <pre className="cmd-preview break">{s.text || 'Loading…'}</pre>
            <div className="inline">
              <CopyButton text={s.copy} label={holdsToken ? 'Copy, with the token' : 'Copy'} />
              {holdsToken && (
                <button className="btn-ghost btn-sm" onClick={() => setShown((x) => !x)}>
                  {shown ? 'Hide the token' : 'Show the token'}
                </button>
              )}
            </div>
          </div>
        )}
        <div className="hint">
          Then open a new session (an assistant finds Conduit when a session starts). In Claude Code, <code>/mcp__conduit__start</code> begins with the briefing (your instructions, its memory, where work stands),
          and <code>/mcp__conduit__wrap-up</code> ends with the summary and a look back. Another assistant: ask it to call Conduit's <code>briefing</code> tool.
        </div>
      </section>

      <section className="rules-section" aria-label="The token">
        <h3>The token</h3>
        <div className="hint">An assistant connects with this token. A new one replaces it at once: every assistant set up with the old one is refused until it is set up again (Add to Claude Code again).</div>
        <div className="inline">
          <button
            className={`btn-secondary btn-sm btn-danger ${renew.showsArmed('t') ? 'btn-on' : ''}`}
            onClick={() => (renew.isArmed('t') ? void newToken() : renew.arm('t'))}
          >
            {renew.showsArmed('t') ? 'Click again: the old token stops working' : 'Make a new token'}
          </button>
          {renewed && <span className={renewed.ok ? 'text-ok' : 'text-bad'}>{renewed.ok ? 'A new token is in place: set your assistants up again.' : renewed.error}</span>}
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
