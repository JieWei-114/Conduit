import { useEffect, useState } from 'react';
import { plural } from '../../lib/text';
import { PageTitle, Blank, ErrorLine, useDraft, useLoad } from './ui';
import {
  LS_CLAUDE,
  claudeCall,
  descriptionOf,
  isAsk,
  readKept,
  tilde,
  type Ask,
  type CheckAnswer,
  type Inventory,
  type Kept,
  type Plugin,
  type Scope,
  type Server,
  type Written,
} from './claude';

const STATE: Record<Server['state'], { label: string; cls: string }> = {
  on: { label: 'On', cls: 'ok' },
  off: { label: 'Off', cls: '' },
  pending: { label: 'Waiting for approval', cls: 'warn' },
  untrusted: { label: 'Folder not trusted', cls: 'warn' },
  blocked: { label: 'Blocked', cls: 'bad' },
  replaced: { label: 'Not used', cls: '' },
  'plugin-off': { label: 'Plugin off', cls: '' },
};

const ORIGIN: Record<Server['origin'], { label: string; title: string }> = {
  local: { label: 'Local', title: 'Defined for this project only, in ~/.claude.json' },
  project: { label: 'Project', title: "Defined in the project's .mcp.json, shared with the team" },
  user: { label: 'User', title: 'Defined for every project, in ~/.claude.json' },
  plugin: { label: 'Plugin', title: 'Comes with a plugin' },
  managed: { label: 'Managed', title: "Your organization's" },
};

const SCOPES: { id: Scope; label: string; title: string }[] = [
  { id: 'local', label: 'Local', title: 'Just you, this project: .claude/settings.local.json' },
  { id: 'project', label: 'Project (shared)', title: 'Everyone on the project: .claude/settings.json, which the team shares' },
  { id: 'user', label: 'User', title: 'Just you, every project: ~/.claude/settings.json' },
];

/** A check's state on the page: running, its answer, or why it was not made. */
type Check = 'running' | CheckAnswer | { refused: string };

const RESTART_MCP = 'Takes effect when Claude Code restarts (or /mcp in a running session).';
const RESTART_PLUGIN = 'Takes effect when Claude Code restarts.';

/** What the page keeps (project folders, descriptions), saved with the window's data. */
function useKept(): [Kept, (f: (k: Kept) => Kept) => void] {
  const [kept, setKept] = useState(() => readKept(localStorage.getItem(LS_CLAUDE)));
  const update = (f: (k: Kept) => Kept) =>
    setKept((k) => {
      const next = f(k);
      try {
        localStorage.setItem(LS_CLAUDE, JSON.stringify(next));
      } catch {
        /* kept for this visit only */
      }
      return next;
    });
  return [kept, update];
}

/** Claude Code's MCP servers and plugins in a project: where each comes from, whether it is on
 *  and why, whether it answers, and a switch that writes the one key in the right file. */
export default function ClaudePage() {
  const [kept, setKept] = useKept();
  const project = kept.project;
  const inv = useLoad(() => claudeCall<Inventory>('GET', `/inventory${project ? `?project=${encodeURIComponent(project)}` : ''}`), ['claude'], [project]);
  const v = inv.value?.project === project || (!project && inv.value && !inv.value.project) ? inv.value : null;
  const [scope, setScope] = useState<Scope>('local');
  const [busy, setBusy] = useState<string | null>(null);
  const [flash, setFlash] = useState<{ ok: boolean; text: string; written?: Written[]; warning?: string | null; restart?: string } | null>(null);
  const [checks, setChecks] = useState<Record<string, Check>>({});
  const home = v?.home ?? null;
  // a folder kept as it was typed (a link, `..`) is kept as the real path Claude Code sees instead
  const real = inv.value?.asked === project ? inv.value?.project : null;
  useEffect(() => {
    if (!project || !real || real === project) return;
    setKept((k) => ({ ...k, projects: [...new Set(k.projects.map((p) => (p === project ? real : p)))], project: real }));
  }, [project, real]);
  // what was said about one project is not about the next
  const [shownFor, setShownFor] = useState(project);
  if (shownFor !== project) {
    setShownFor(project);
    setFlash(null);
    setChecks({});
  }

  const flip = async (kind: 'server' | 'plugin', key: string, label: string, on: boolean) => {
    setBusy(key);
    setFlash(null);
    try {
      const r = await claudeCall<{ written: Written[]; warning: string | null }>('POST', '/toggle', { project, kind, key, on, scope });
      setFlash({
        ok: true,
        text: r.written.length ? `${label} turned ${on ? 'on' : 'off'}.` : `${label} is already ${on ? 'on' : 'off'} there: nothing was written.`,
        written: r.written,
        warning: r.warning,
        restart: kind === 'plugin' ? RESTART_PLUGIN : RESTART_MCP,
      });
      await inv.reload();
    } catch (e) {
      setFlash({ ok: false, text: (e as Error).message });
    } finally {
      setBusy(null);
    }
  };

  // `confirm`: the fingerprint of what the user was shown and said yes to
  const check = async (s: Server, confirm?: string) => {
    setChecks((c) => ({ ...c, [s.key]: 'running' }));
    try {
      const r = await claudeCall<CheckAnswer>('POST', '/check', { project, key: s.key, confirm });
      setChecks((c) => ({ ...c, [s.key]: r }));
      if (!isAsk(r) && r.description) setKept((k) => ({ ...k, found: { ...k.found, [s.key]: r.description! } }));
    } catch (e) {
      setChecks((c) => ({ ...c, [s.key]: { refused: (e as Error).message } }));
    }
  };
  const forget = (s: Server) =>
    setChecks((c) => {
      const { [s.key]: _, ...rest } = c;
      return rest;
    });

  // every server Claude Code would start or reach itself; one a project defines asks first, the
  // first time, and anything else waits for its own click
  const checkAll = async () => {
    const todo = (v?.servers ?? []).filter((s) => s.on);
    const queue = [...todo];
    const worker = async () => {
      for (let s = queue.shift(); s; s = queue.shift()) await check(s);
    };
    await Promise.all([worker(), worker(), worker()]);
  };

  const servers = v?.servers ?? [];
  const counts = { on: servers.filter((s) => s.on).length, pending: servers.filter((s) => s.state === 'pending').length };

  return (
    <div className="ai-page cc-page">
      <div className="ai-page-head">
        <div>
          <PageTitle>Claude Code: MCP servers and plugins</PageTitle>
          <div className="hint m-0">
            What Claude Code loads in a project, read from every file it reads, and why each one is on or off. A switch writes one key in one file, keeping a copy of the file first.{' '}
            <b>{RESTART_MCP}</b>
          </div>
        </div>
      </div>

      <ProjectBar kept={kept} setKept={setKept} known={v?.knownProjects ?? inv.value?.knownProjects ?? []} home={home} />
      {v?.trusted === false && (
        <div className="status warn" role="status">
          <span>
            Claude Code does not trust this folder yet: it asks when a session starts there, and starts nothing from the project's .mcp.json until you say yes. Conduit does not check those servers
            before that either.
          </span>
        </div>
      )}
      {v?.key && v.project && v.key !== v.project && (
        <div className="hint m-0">
          Claude Code keeps this folder's choices under its repository's root, <code className="cc-path">{tilde(v.key, home)}</code>: switches for this project are written there.
        </div>
      )}

      <ErrorLine error={inv.error} />

      <details className="cc-rules">
        <summary>Which setting wins</summary>
        <ul className="connect-notes">
          <li>
            A server defined twice under one name: <b>local</b> (this project, in ~/.claude.json) wins over <b>project</b> (.mcp.json), which wins over <b>user</b> (~/.claude.json). A plugin's
            server or a claude.ai connector with the same endpoint as one already on is left out.
          </li>
          <li>
            Settings files, most precedent first: <b>managed</b> (your organization) › <b>.claude/settings.local.json</b> › <b>.claude/settings.json</b> › <b>~/.claude/settings.json</b>. For a plugin,
            the first of these that names it decides; named in none, it is off.
          </li>
          <li>
            A .mcp.json server is off when any <code>disabledMcpjsonServers</code> lists it (a disable wins over an enable); on when <code>enableAllProjectMcpServers</code> is true or an{' '}
            <code>enabledMcpjsonServers</code> lists it; otherwise Claude Code asks when a session starts.
          </li>
          <li>
            /mcp's choices for a project are kept in ~/.claude.json (projects › the folder › <code>disabledMcpServers</code>) and switch off any server there: user, local, .mcp.json, a plugin's, or a
            connector. User, local and plugin servers are switched off here the same way, for the picked project only.
          </li>
        </ul>
      </details>

      <section className="rules-section" aria-label="Where switches are written">
        <h3>Where switches are written</h3>
        <div className="seg seg-sm seg-wrap" role="group" aria-label="Write to">
          {SCOPES.map((s) => (
            <button key={s.id} type="button" className={scope === s.id ? 'on' : ''} aria-pressed={scope === s.id} title={s.title} onClick={() => setScope(s.id)}>
              {s.label}
            </button>
          ))}
        </div>
        <div className="hint m-0">
          .mcp.json servers and plugins:{' '}
          {scope === 'user' ? (
            <code>{tilde(v?.targets.user, home) || '~/.claude/settings.json'}</code>
          ) : project ? (
            <code>{tilde(v?.targets[scope], home)}</code>
          ) : (
            <span>pick a project for this scope</span>
          )}
          {scope === 'project' && <span className="text-warn"> · shared with the team: everyone who uses the project gets this change once it is committed</span>}
          . User, local and plugin servers: <code>{tilde(v?.targets.global, home) || '~/.claude.json'}</code>, for the picked project only, as /mcp does.
        </div>
        {flash && (
          <div className={`status ${flash.ok ? 'ok' : 'bad'}`} role="status">
            <span>
              {flash.text}
              {flash.written?.map((w) => (
                <span key={w.path} className="cc-written">
                  {' '}
                  {w.created ? 'Made' : 'Changed'} <code>{tilde(w.path, home)}</code>
                  {w.backup && (
                    <>
                      {' '}
                      (copy kept: <code>{tilde(w.backup, home)}</code>)
                    </>
                  )}
                  .
                </span>
              ))}
              {flash.ok && flash.written?.length ? <b> {flash.restart}</b> : null}
              {flash.warning && <span className="text-warn"> {flash.warning}</span>}
            </span>
          </div>
        )}
      </section>

      <section className="rules-section" aria-label="MCP servers">
        <div className="cc-section-head">
          <h3>MCP servers</h3>
          {v && (
            <span className="faint">
              {counts.on} on of {servers.length}
              {counts.pending ? ` · ${counts.pending} waiting for approval` : ''}
            </span>
          )}
          <span className="spacer" />
          <button
            type="button"
            className="btn-secondary btn-sm"
            disabled={!counts.on}
            title="Check every server that is on: each answers the MCP handshake, or says why not. One a project's .mcp.json defines shows what it runs and asks first, the first time."
            onClick={() => void checkAll()}
          >
            Check all
          </button>
        </div>
        {v && v.enableAllIn && (
          <div className="hint m-0">
            Every .mcp.json server is approved: <code>enableAllProjectMcpServers</code> in <code>{tilde(v.enableAllIn, home)}</code>.
          </div>
        )}
        {!v && !inv.error && <div className="hint">Reading Claude Code's files…</div>}
        {v && !servers.length && <Blank title="No MCP servers">None is defined in the files below{project ? ' for this project' : ''}.</Blank>}
        <ul className="cc-list">
          {servers.map((s) => (
            <ServerRow
              key={s.key}
              s={s}
              home={home}
              project={project}
              busy={busy === s.key}
              reach={checks[s.key]}
              kept={kept}
              setKept={setKept}
              onFlip={(on) => void flip('server', s.key, s.name, on)}
              onCheck={(confirm) => void check(s, confirm)}
              onCancel={() => forget(s)}
            />
          ))}
        </ul>
      </section>

      <section className="rules-section" aria-label="Plugins">
        <div className="cc-section-head">
          <h3>Plugins</h3>
          {v && <span className="faint">{v.plugins.filter((p) => p.on).length} on of {v.plugins.length}</span>}
        </div>
        {v && !v.plugins.length && <Blank title="No plugins">None is installed, and no settings file names one.</Blank>}
        <ul className="cc-list">
          {(v?.plugins ?? []).map((p) => (
            <PluginRow key={p.id} p={p} home={home} project={project} scope={scope} busy={busy === p.id} kept={kept} setKept={setKept} onFlip={(on) => void flip('plugin', p.id, p.id, on)} />
          ))}
        </ul>
      </section>

      <section className="rules-section" aria-label="claude.ai connectors">
        <h3>claude.ai connectors</h3>
        <div className="hint m-0">
          Connectors belong to your Claude account, not to a file on this machine: add, remove or switch them off on claude.ai, in <b>Settings › Connectors</b> (
          <code>claude.ai/customize/connectors</code>). In a running session, <code>/mcp</code> switches one off for a single project.
        </div>
        {v?.connectors.offHere.length ? (
          <div className="hint m-0">
            Off in this project (set with /mcp): {v.connectors.offHere.map((n) => <span key={n} className="badge cc-chip">{n}</span>)}
          </div>
        ) : null}
        {v?.connectors.allOffIn && (
          <div className="hint m-0">
            All of them are kept out of Claude Code: <code>disableClaudeAiConnectors</code> is true in <code>{tilde(v.connectors.allOffIn, home)}</code>.
          </div>
        )}
      </section>

      <section className="rules-section" aria-label="Files read">
        <h3>Files read</h3>
        <ul className="grant-list">
          {(v?.files ?? []).map((f) => (
            <li key={f.id}>
              <span className="grow">
                <b>{f.label}</b> <code className="cc-path">{tilde(f.path, home)}</code>
                {f.shared && <span className="badge cc-chip" title="Committed with the project: the team shares it">shared</span>}
              </span>
              {f.error ? (
                <span className="text-bad cc-file-error">{f.error}: left out until it is fixed</span>
              ) : f.exists ? (
                <span className="text-ok">read</span>
              ) : (
                <span className="faint">not there</span>
              )}
              {f.id === 'localSettings' && v?.localIgnored === false && (
                <span className="text-warn cc-file-error">git does not ignore it: add .claude/settings.local.json to .gitignore so your choices stay yours</span>
              )}
            </li>
          ))}
        </ul>
        <div className="hint m-0">
          Values in env and headers are never shown here, only their names; credentials in a command or a URL are masked, except when a check asks first: then the command or address is shown
          exactly as its file writes it, so you see what runs.
        </div>
      </section>
    </div>
  );
}

function ProjectBar({ kept, setKept, known, home }: { kept: Kept; setKept: (f: (k: Kept) => Kept) => void; known: string[]; home: string | null }) {
  const [adding, setAdding] = useState('');
  const [error, setError] = useState('');
  const pick = (p: string | null) => setKept((k) => ({ ...k, project: p }));
  const add = async () => {
    setError('');
    const given = adding.trim();
    if (!given) return;
    try {
      // the server says whether it is a folder, and writes it as Claude Code keys it
      const inv = await claudeCall<Inventory>('GET', `/inventory?project=${encodeURIComponent(given)}`);
      const p = inv.project!;
      setKept((k) => ({ ...k, projects: k.projects.includes(p) ? k.projects : [...k.projects, p], project: p }));
      setAdding('');
    } catch (e) {
      setError((e as Error).message);
    }
  };
  const offered = known.filter((k) => !kept.projects.includes(k));
  return (
    <section className="rules-section" aria-label="Project">
      <h3>Project</h3>
      <div className="cc-project">
        <select aria-label="Project" value={kept.project ?? ''} onChange={(e) => pick(e.target.value || null)}>
          <option value="">No project: user scope only</option>
          {kept.projects.map((p) => (
            <option key={p} value={p}>
              {tilde(p, home)}
            </option>
          ))}
        </select>
        {kept.project && (
          <button
            type="button"
            className="btn-ghost btn-sm"
            title="Take it off this list (its files are not touched)"
            onClick={() => setKept((k) => ({ ...k, projects: k.projects.filter((p) => p !== k.project), project: null }))}
          >
            Remove from the list
          </button>
        )}
      </div>
      <form
        className="cc-project"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <input aria-label="Project folder" list="cc-known-projects" placeholder="Add a project folder: /path/to/project or ~/…" value={adding} onChange={(e) => setAdding(e.target.value)} />
        <datalist id="cc-known-projects">
          {offered.map((k) => (
            <option key={k} value={k} />
          ))}
        </datalist>
        <button type="submit" className="btn-secondary btn-sm" disabled={!adding.trim()}>
          Add
        </button>
      </form>
      {error && <div className="text-bad">{error}</div>}
      {!kept.projects.length && <div className="hint m-0">Add the folders you open Claude Code in: each has its own .mcp.json and settings. The list offers the folders Claude Code has been used in.</div>}
    </section>
  );
}

/** Where a row's on or off is set, in words: its reason and the file. */
function Why({ why, setIn, home }: { why: string; setIn: string | null; home: string | null }) {
  return (
    <div className="cc-why faint">
      {why}
      {setIn && (
        <>
          {' · '}
          <code className="cc-path">{tilde(setIn, home)}</code>
        </>
      )}
    </div>
  );
}

/** The one-line description: the user's, else the server's or plugin's own, saved on leaving
 *  the field. */
function Description({ k, own, name, kept, setKept }: { k: string; own: string | null; name: string; kept: Kept; setKept: (f: (k: Kept) => Kept) => void }) {
  const d = descriptionOf(k, own, kept);
  const auto = own ?? kept.found[k] ?? '';
  const draft = useDraft(d.text, (text) => {
    const t = text.trim();
    setKept((kk) => {
      const notes = { ...kk.notes };
      // back to its own words: the user's note goes, so a newer description shows again
      if (t === auto) delete notes[k];
      else notes[k] = t;
      return { ...kk, notes };
    });
  });
  return (
    <div className="cc-desc">
      <input aria-label={`What ${name} does`} placeholder="What it does, in a line (yours, kept by Conduit)" {...draft} />
      {!d.mine && d.text && <span className="faint cc-desc-from">its own description</span>}
    </div>
  );
}

function Switch({ on, label, disabled, title, onFlip }: { on: boolean; label: string; disabled: boolean; title: string; onFlip: (on: boolean) => void }) {
  return (
    <button type="button" role="switch" className={`switch ${on ? 'on' : ''}`} aria-checked={on} aria-label={label} disabled={disabled} title={title} onClick={() => onFlip(!on)}>
      <span className="switch-knob" />
    </button>
  );
}

function ServerRow({
  s,
  home,
  project,
  busy,
  reach,
  kept,
  setKept,
  onFlip,
  onCheck,
  onCancel,
}: {
  s: Server;
  home: string | null;
  project: string | null;
  busy: boolean;
  reach: Check | undefined;
  kept: Kept;
  setKept: (f: (k: Kept) => Kept) => void;
  onFlip: (on: boolean) => void;
  onCheck: (confirm?: string) => void;
  onCancel: () => void;
}) {
  const st = STATE[s.state];
  const noProject = !project && s.toggle !== 'none';
  const locked = s.locked ?? (s.toggle === 'none' ? 'it cannot be switched here' : null);
  const where =
    s.toggle === 'perProject' ? "~/.claude.json, for this project only (as /mcp does)" : s.toggle === 'mcpjson' ? 'the settings file of the scope picked above' : '';
  const untrusted = s.state === 'untrusted';
  const ask = reach && reach !== 'running' && 'ask' in reach ? reach.ask : null;
  const done = reach && reach !== 'running' && !('ask' in reach) && !('refused' in reach) ? reach : null;
  const refused = reach && reach !== 'running' && 'refused' in reach ? reach.refused : null;
  return (
    <li className="cc-row">
      <div className="cc-head">
        <Switch
          on={s.on}
          label={`${s.name}: ${s.on ? 'on' : 'off'}`}
          disabled={busy || !!locked || noProject}
          title={locked ? `Cannot be switched here: ${locked}` : noProject ? 'Pick a project first' : `${s.on ? 'Turn off' : 'Turn on'}: writes ${where}`}
          onFlip={onFlip}
        />
        <span className="cc-name">{s.name}</span>
        <span className="badge" title={ORIGIN[s.origin].title}>
          {ORIGIN[s.origin].label}
        </span>
        <span className={`pill ${st.cls}`}>{st.label}</span>
        <ReachPill reach={reach} />
        <span className="spacer" />
        <button
          type="button"
          className="btn-ghost btn-sm"
          disabled={reach === 'running' || untrusted || !!ask}
          title={
            untrusted
              ? 'Not checked: Claude Code starts nothing this project defines until you trust the folder in Claude Code'
              : s.on
                ? 'Ask it: the MCP handshake and its list of tools'
                : `Claude Code would not ${s.transport === 'stdio' ? 'start' : 'reach'} it now: Conduit shows exactly what the check runs and asks first`
          }
          onClick={() => onCheck()}
        >
          {reach === 'running' ? 'Checking…' : 'Check'}
        </button>
      </div>
      <Why why={s.why} setIn={s.setIn} home={home} />
      <div className="cc-target">
        <span className="badge">{s.transport}</span> <code>{s.target || '(nothing to run)'}</code>
      </div>
      {(s.env.length > 0 || s.headers.length > 0) && (
        <div className="cc-names faint">
          {s.env.length > 0 && <span>env: {s.env.join(', ')}</span>}
          {s.headers.length > 0 && <span>headers: {s.headers.join(', ')}</span>}
          <span>(values hidden)</span>
        </div>
      )}
      <div className="cc-names faint">
        From <code className="cc-path">{tilde(s.file, home)}</code>
      </div>
      {ask && <AskBox name={s.name} ask={ask} home={home} onYes={() => onCheck(ask.fingerprint)} onNo={onCancel} />}
      {refused && <div className="cc-reach-detail text-bad">Not checked: {refused}</div>}
      {done && (done.error || done.toolNames.length > 0 || done.server) && (
        <div className="cc-reach-detail">
          {done.error && <div className={done.needsAuth ? 'text-warn' : 'text-bad'}>{done.error}</div>}
          {done.server && (
            <span className="faint">
              {done.server} · {done.ms} ms{' '}
            </span>
          )}
          {done.toolNames.length > 0 && (
            <details>
              <summary>{plural(done.toolNames.length, 'tool')}</summary>
              <div className="cc-tools mono">{done.toolNames.join(', ')}</div>
            </details>
          )}
        </div>
      )}
      <Description k={s.key} own={s.description} name={s.name} kept={kept} setKept={setKept} />
    </li>
  );
}

/** What a check would run or reach, exactly as written, and a yes or no before anything runs. */
function AskBox({ name, ask, home, onYes, onNo }: { name: string; ask: Ask; home: string | null; onYes: () => void; onNo: () => void }) {
  const command = ask.kind === 'command';
  return (
    <div className="cc-ask" role="group" aria-label={`Check ${name}?`}>
      <div>
        <b>{command ? 'Run this command to check it?' : 'Send requests to this address to check it?'}</b> {ask.why}
      </div>
      <pre className="cc-ask-text">{ask.text}</pre>
      <div className="cc-names">
        {command && ask.cwd && (
          <span>
            In <code className="cc-path">{tilde(ask.cwd, home)}</code>, with your login shell's environment.
          </span>
        )}
        {ask.env.length > 0 && <span>Sets env: {ask.env.join(', ')}.</span>}
        {ask.headers.length > 0 && <span>Sends headers: {ask.headers.join(', ')}.</span>}
      </div>
      {ask.vars.length > 0 && (
        <div className="text-warn cc-names">
          Fills {ask.vars.map((v) => `\${${v}}`).join(', ')} from your login shell{command ? '' : ', and sends the values to this address'}.
        </div>
      )}
      <div className="faint cc-names">{ask.remember ? 'Asked once: Conduit remembers this yes until the definition changes.' : 'Asked each time, while Claude Code would not do this itself.'}</div>
      <div className="cc-ask-actions">
        <button type="button" className="btn-primary btn-sm" onClick={onYes}>
          {command ? 'Run it' : 'Send them'}
        </button>
        <button type="button" className="btn-ghost btn-sm" onClick={onNo}>
          Cancel
        </button>
      </div>
    </div>
  );
}

function ReachPill({ reach }: { reach: Check | undefined }) {
  if (!reach) return null;
  if (reach === 'running') return <span className="pill live">Checking</span>;
  if ('ask' in reach) return <span className="pill warn">Asks first</span>;
  if ('refused' in reach) return <span className="pill">Not checked</span>;
  if (reach.needsAuth) return <span className="pill warn">Needs sign-in</span>;
  if (reach.reachable) return <span className="pill ok">Reachable · {plural(reach.tools ?? 0, 'tool')}</span>;
  return <span className="pill bad">Not reachable</span>;
}

function PluginRow({
  p,
  home,
  project,
  scope,
  busy,
  kept,
  setKept,
  onFlip,
}: {
  p: Plugin;
  home: string | null;
  project: string | null;
  scope: Scope;
  busy: boolean;
  kept: Kept;
  setKept: (f: (k: Kept) => Kept) => void;
  onFlip: (on: boolean) => void;
}) {
  const noScope = scope !== 'user' && !project;
  return (
    <li className="cc-row">
      <div className="cc-head">
        <Switch
          on={p.on}
          label={`${p.id}: ${p.on ? 'on' : 'off'}`}
          disabled={busy || !!p.locked || noScope}
          title={p.locked ? `Cannot be switched here: ${p.locked}` : noScope ? 'Pick a project, or the User scope' : `${p.on ? 'Turn off' : 'Turn on'}: writes enabledPlugins in the ${scope} settings`}
          onFlip={onFlip}
        />
        <span className="cc-name">{p.name}</span>
        {p.marketplace && <span className="faint">@{p.marketplace}</span>}
        {p.version && <span className="badge">{p.version}</span>}
        {p.installScope && (
          <span className="badge" title="Where it was installed">
            installed: {p.installScope}
          </span>
        )}
        <span className={`pill ${p.on ? 'ok' : ''}`}>{p.on ? 'On' : p.installed ? 'Off' : 'Not installed'}</span>
      </div>
      <Why why={p.why} setIn={p.setIn} home={home} />
      {p.settings.length > 1 && (
        <div className="cc-names faint">
          Named in: {p.settings.map((x) => `${x.scope} (${x.on ? 'on' : 'off'})`).join(' › ')}
        </div>
      )}
      {p.servers.length > 0 && <div className="cc-names faint">MCP servers: {p.servers.join(', ')}</div>}
      {p.error && <div className="text-bad">{p.error}</div>}
      <Description k={`plugin:${p.id}`} own={p.description} name={p.id} kept={kept} setKept={setKept} />
    </li>
  );
}
