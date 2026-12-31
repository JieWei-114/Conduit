import { useEffect, useMemo, useState } from 'react';
import { MeaningRule } from './Meaning';
import { CopyButton } from '../../components/AttemptLog';
import { LineChart } from '../../components/LineChart';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { plural } from '../../lib/text';
import { call, size, when, type Agent, type ToolInfo, type Topic } from './api';
import { PageTitle, ErrorLine, MarkdownField, useDraft, useLoad, useResetWhenGone } from './ui';

/** Where each panel keeps its saved items, and what lets the assistant use one. */
const GRANTS: { key: string; panel: string; flag: 'aiRead' | 'aiRun' }[] = [
  { key: 'conduit.db.conns.v1', panel: 'DB', flag: 'aiRead' },
  { key: 'conduit.redis.conns.v3', panel: 'Redis', flag: 'aiRead' },
  { key: 'conduit.kafka.conns.v1', panel: 'Kafka', flag: 'aiRead' },
  { key: 'conduit.pulsar.conns.v1', panel: 'Pulsar', flag: 'aiRead' },
  { key: 'conduit.logs.sources.v1', panel: 'Logs', flag: 'aiRead' },
  { key: 'conduit.config.sources.v1', panel: 'Config', flag: 'aiRead' },
  { key: 'conduit.metrics.sources.v1', panel: 'Metrics', flag: 'aiRead' },
  { key: 'conduit.deploy.targets.v1', panel: 'Deploy (Kubernetes)', flag: 'aiRead' },
  { key: 'conduit.deploy.ci.v1', panel: 'Deploy (pipelines)', flag: 'aiRead' },
  { key: 'conduit.commands.v1', panel: 'Commands', flag: 'aiRun' },
];
const WEBHOOK = 'conduit.webhook.aiRead.v1';

/** The groups tools are switched on and off by: a panel's (one you do not use costs nothing),
 *  the AI panel's own, and those every panel shares. */
const TOOL_GROUPS: [string, RegExp][] = [
  ['Tasks, notes and the inbox', /^((task|note|inbox|agent|skill|summary|session)_|briefing$|ask$|get$)/],
  ['HTTP, gRPC, WS/SSE, Webhook', /^(http|grpc|ws|webhook)_/],
  ['DB and Redis', /^(db|redis)_/],
  ['Kafka and Pulsar', /^(produce_|broker_topics$)/],
  ['Logs, Metrics and Config', /^(logs|metrics|config)_/],
  ['Diag', /^diag_/],
  ['Deploy and CI', /^(rollout|ci|deploy)_/],
  ['Commands', /^run_command$/],
  ['Utils', /^(utils|recipe)_/],
];
function categoryOf(tool: string): string {
  return TOOL_GROUPS.find(([, re]) => re.test(tool))?.[0] ?? 'Shared by every panel';
}

interface Settings {
  [k: string]: unknown;
}

export default function RulesPage() {
  const rules = useLoad(() => call<{ values: Settings }>('GET', '/rules'), ['rules']);
  // a change shows at once; each gives way to what the server says once that change is saved
  // (a reload from before it was saved does not undo it), and only a change that failed goes back
  const [pending, setPending] = useState<Record<string, { value: unknown; saved: boolean }>>({});
  useEffect(() => setPending((p) => Object.fromEntries(Object.entries(p).filter(([, x]) => !x.saved))), [rules.value]);
  const v: Settings = { ...(rules.value?.values ?? {}), ...Object.fromEntries(Object.entries(pending).map(([k, x]) => [k, x.value])) };
  const set = async (change: Settings) => {
    const keys = Object.keys(change);
    setPending((p) => ({ ...p, ...Object.fromEntries(keys.map((k) => [k, { value: change[k], saved: false }])) }));
    const settle = (keep: boolean) =>
      setPending((p) => {
        const next = { ...p };
        for (const k of keys) {
          if (next[k]?.value !== change[k]) continue; // changed again since: that change settles it
          if (keep) next[k] = { ...next[k], saved: true };
          else delete next[k];
        }
        return next;
      });
    try {
      await call('PATCH', '/rules', change);
      settle(true);
      return true;
    } catch (e) {
      settle(false);
      rules.setError((e as Error).message);
      return false;
    }
  };
  const keepSessions = useDraft(String(v['keep.sessionsDays'] ?? 30), (d) => (/^\d+$/.test(d.trim()) ? set({ 'keep.sessionsDays': Number(d) }) : (rules.setError('Days are a whole number.'), false)));
  const keepClosed = useDraft(String(v['keep.closedTasksDays'] ?? 30), (d) => (/^\d+$/.test(d.trim()) ? set({ 'keep.closedTasksDays': Number(d) }) : (rules.setError('Days are a whole number.'), false)));
  const keepHistory = useDraft(String(v['keep.taskHistoryDays'] ?? 0), (d) => (/^\d+$/.test(d.trim()) ? set({ 'keep.taskHistoryDays': Number(d) }) : (rules.setError('Days are a whole number.'), false)));
  const paused = v.paused === true;
  return (
    <div className="ai-page rules">
      <div className="ai-page-head">
        <div>
          <PageTitle>Rules</PageTitle>
          <div className="hint m-0">How the AI assistant works through Conduit: what it may do by itself, what it is told, and how much it does.</div>
        </div>
      </div>
      <ErrorLine error={rules.error} />
      <section className={`pause-card ${paused ? 'pause-on' : ''}`} aria-label="Pause">
        <div className="grow">
          <b>{paused ? 'Every AI assistant is paused' : 'AI assistants may work'}</b>
          <div className="hint m-0">
            {paused ? 'Every session’s tools tell it you paused it, and to wait for you.' : 'Stops every session at once, until you resume. To stop one, pause it in Sessions.'}
          </div>
        </div>
        <button className={paused ? 'btn-primary' : 'btn-secondary btn-danger'} onClick={() => void set({ paused: !paused })}>
          {paused ? 'Resume all' : 'Pause every assistant'}
        </button>
      </section>

      <section className="rules-section" aria-label="What it may change by itself">
        <h3>What it may change by itself</h3>
        <div className="hint">What it may not change waits in your inbox as a proposal.</div>
        <label className="check">
          <input type="checkbox" checked={v['tasks.aiMayEditDefault'] === true} onChange={(e) => void set({ 'tasks.aiMayEditDefault': e.target.checked })} />
          New tasks let it change them, the ones it adds too (each task can say otherwise)
        </label>
        <label className="check">
          <input type="checkbox" checked={v['notes.aiDirect'] === true} onChange={(e) => void set({ 'notes.aiDirect': e.target.checked })} />
          It keeps the knowledge and lessons it learns without asking (else each waits in your inbox)
        </label>
      </section>

      <Tools disabled={(v['tools.disabled'] as string[]) ?? []} onChange={(d) => void set({ 'tools.disabled': d })} />
      <Grants />
      <Instructions />
      {/* only once the saved lines are known: a field showing the default would save it */}
      {rules.value && <Usage callsLine={Number(v['usage.callsPerMinute'] ?? 30)} kbLine={Number(v['usage.kbPerMinute'] ?? 512)} onLines={set} onError={rules.setError} />}
      <Tokens />

      <MeaningRule />

      <section className="rules-section" aria-label="Reminders">
        <h3>Reminders</h3>
        <div className="hint">
          A task needs a look when it is overdue, urgent and untouched for 3 days (high: 7), or in progress with where it stands not written for 7 days. It shows in Overview, and the assistant asks you about it once a session. “Still on it” puts it off for 3 days.
        </div>
        <label className="check">
          <input type="checkbox" checked={v['remind.daily'] !== false} onChange={(e) => void set({ 'remind.daily': e.target.checked })} />
          Once a day, a notification names them
        </label>
      </section>

      <section className="rules-section" aria-label="What is kept">
        <h3>What is kept</h3>
        <div className="rules-grid">
          <label htmlFor="keep-sessions">Ended sessions and their calls, days (0: kept)</label>
          <input id="keep-sessions" className="w-xs" inputMode="numeric" {...keepSessions} />
          <label htmlFor="keep-closed">Closed tasks, days after closing (0: kept)</label>
          <input id="keep-closed" className="w-xs" inputMode="numeric" {...keepClosed} />
          <label htmlFor="keep-history">Task history, days (0: kept)</label>
          <input id="keep-history" className="w-xs" inputMode="numeric" {...keepHistory} />
        </div>
      </section>
    </div>
  );
}

function Tools({ disabled, onChange }: { disabled: string[]; onChange: (d: string[]) => void }) {
  const tools =
    useLoad(
      () =>
        fetch('/api/mcp/tools')
          .then((r) => r.json())
          .then((d) => d.tools as ToolInfo[]),
      ['activity'],
    ).value ?? [];
  const groups = useMemo(() => {
    const by = new Map<string, ToolInfo[]>();
    for (const t of tools) by.set(categoryOf(t.name), [...(by.get(categoryOf(t.name)) ?? []), t]);
    const order = [...TOOL_GROUPS.map(([g]) => g), 'Shared by every panel'];
    return [...by.entries()].sort((a, b) => order.indexOf(a[0]) - order.indexOf(b[0]));
  }, [tools]);
  const listed = tools.filter((t) => !disabled.includes(t.name)).reduce((n, t) => n + (t.tokens ?? 0), 0);
  const flip = (names: string[], on: boolean) => onChange(on ? disabled.filter((d) => !names.includes(d)) : [...new Set([...disabled, ...names])]);
  return (
    <section className="rules-section" aria-label="Tools">
      <h3>Tools</h3>
      <div className="hint">
        A tool switched off is left out of what the assistant is given, so it costs no context; one called anyway is refused. Switch off the
        panels you do not use. Now: <b>≈{listed.toLocaleString()} tokens</b> in every session's context.
      </div>
      {groups.map(([cat, ts]) => {
        const allOn = ts.every((t) => !disabled.includes(t.name));
        return (
          <div key={cat} className="tool-group">
            <label className="check tool-group-head">
              <input type="checkbox" checked={allOn} onChange={(e) => flip(ts.map((t) => t.name), e.target.checked)} />
              <b>{cat}</b>
              <span className="faint tool-tokens">≈{ts.reduce((n, t) => n + (t.tokens ?? 0), 0).toLocaleString()} tokens</span>
            </label>
            <ul className="tool-list">
              {ts.map((t) => (
                <li key={t.name} className={disabled.includes(t.name) ? 'tool-off' : ''}>
                  <label className="check m-0 tool-name" title={t.description}>
                    <input type="checkbox" checked={!disabled.includes(t.name)} onChange={(e) => flip([t.name], e.target.checked)} />
                    <span>
                      <span className="mono">{t.name}</span>
                      <span className="tool-desc faint">{firstSentence(t.description)}</span>
                    </span>
                  </label>
                  <span className="faint tool-tokens">≈{(t.tokens ?? 0).toLocaleString()}</span>
                  <span className="faint">{t.today ? `${t.today} today` : ''}</span>
                  <span className="faint">{t.lastUsed ? `last ${when(t.lastUsed)}` : 'not used yet'}</span>
                </li>
              ))}
            </ul>
          </div>
        );
      })}
    </section>
  );
}

/** Everything a panel lets the assistant use, from the window's own saved data; taking one back
 *  writes it there and reloads the window, so every panel reads it again. */
function Grants() {
  const read = () => {
    const out: { key: string; panel: string; name: string; flag: 'aiRead' | 'aiRun' }[] = [];
    for (const g of GRANTS) {
      try {
        const list = JSON.parse(localStorage.getItem(g.key) ?? '[]');
        if (Array.isArray(list)) for (const x of list) if (x?.[g.flag] === true) out.push({ key: g.key, panel: g.panel, name: String(x.name), flag: g.flag });
      } catch {
        /* a list that cannot be read lets nothing */
      }
    }
    let webhook = false;
    try {
      webhook = JSON.parse(localStorage.getItem(WEBHOOK) ?? 'false') === true;
    } catch {
      /* off */
    }
    return { items: out, webhook };
  };
  const [{ items, webhook }] = useState(read);
  const [busy, setBusy] = useState(false);
  const takeBack = async (which: 'all' | { key: string; name: string; flag: string }) => {
    setBusy(true);
    for (const g of GRANTS) {
      try {
        const list = JSON.parse(localStorage.getItem(g.key) ?? '[]');
        if (!Array.isArray(list)) continue;
        const next = list.map((x: any) => (which === 'all' || (which.key === g.key && which.name === x?.name) ? { ...x, [g.flag]: false } : x));
        localStorage.setItem(g.key, JSON.stringify(next));
      } catch {
        /* left as it is */
      }
    }
    if (which === 'all') localStorage.setItem(WEBHOOK, 'false');
    await (window as unknown as { __conduitFlush?: () => Promise<void> }).__conduitFlush?.();
    location.reload();
  };
  return (
    <section className="rules-section" aria-label="What it may read and run">
      <h3>What it may read and run</h3>
      <div className="hint">Everything a panel lets it use. Taking one back saves and reloads the window.</div>
      {items.length === 0 && !webhook ? (
        <div className="hint">Nothing: it may read nothing through a saved connection, and run no command.</div>
      ) : (
        <>
          <ul className="grant-list">
            {items.map((g) => (
              <li key={`${g.key}:${g.name}`}>
                <span className="badge">{g.panel}</span>
                <span className="grow">{g.name}</span>
                <span className="faint">{g.flag === 'aiRun' ? 'may run' : 'may read'}</span>
                <button className="btn-ghost btn-sm" disabled={busy} onClick={() => void takeBack(g)}>
                  Take back
                </button>
              </li>
            ))}
            {webhook && (
              <li>
                <span className="badge">Webhook</span>
                <span className="grow">Calls to the capture URL</span>
                <span className="faint">may read</span>
              </li>
            )}
          </ul>
          <button className="btn-secondary btn-sm btn-danger" disabled={busy} onClick={() => void takeBack('all')}>
            Take everything back
          </button>
        </>
      )}
    </section>
  );
}

function Instructions() {
  const all = useLoad(() => call<{ scope: string; name: string | null; body: string }[]>('GET', '/rules/instructions'), ['rules']);
  const topicsLoad = useLoad(() => call<Topic[]>('GET', '/tasks/topics'), ['topics']);
  const agentsLoad = useLoad(() => call<Agent[]>('GET', '/agents'), ['agents']);
  const topics = topicsLoad.value ?? [];
  const agents = agentsLoad.value ?? [];
  const [pick, setPick] = useState('global:');
  useResetWhenGone(pick, topicsLoad.value && agentsLoad.value ? ['global:', ...topics.map((t) => `topic:${t.name}`), ...agents.map((a) => `agent:${a.name}`)] : null, () => setPick('global:'));
  const [scope, name] = [pick.split(':')[0], pick.slice(pick.indexOf(':') + 1)];
  const body = all.value?.find((i) => i.scope === scope && (scope === 'global' || i.name?.toLowerCase() === name.toLowerCase()))?.body ?? '';
  return (
    <section className="rules-section" aria-label="Your instructions">
      <h3>Your instructions</h3>
      <div className="hint">Given to the assistant with its briefing, every time: global ones always, a topic's or an agent's when it works on them.</div>
      <ErrorLine error={all.error} />
      <select aria-label="Instructions for" value={pick} onChange={(e) => setPick(e.target.value)}>
        <option value="global:">Every session</option>
        {topics.map((t) => (
          <option key={t.name} value={`topic:${t.name}`}>
            Topic: {t.name}
          </option>
        ))}
        {agents.map((a) => (
          <option key={a.id} value={`agent:${a.name}`}>
            Agent: {a.name}
          </option>
        ))}
      </select>
      <InstructionsText key={pick} scope={scope} name={name} body={body} onError={all.setError} />
    </section>
  );
}

/** One scope's instructions: its own draft, so text typed for one is never saved to another. */
function InstructionsText({ scope, name, body, onError }: { scope: string; name: string; body: string; onError: (e: string) => void }) {
  return (
    <MarkdownField
      id="instructions"
      label="Instructions"
      value={body}
      save={(v) =>
        call('POST', '/rules/instructions', { scope, name, body: v }).then(
          () => true,
          (e) => (onError((e as Error).message), false),
        )
      }
      rows={6}
      placeholder="How you want it to work: what to always do, what never to do, and why."
    />
  );
}

/** Calls a minute over the last hour as the chart draws them: a minute with no call is 0, not a
 *  gap in the line. Minutes are the server's (UTC, `YYYY-MM-DDTHH:MM`). */
export function everyMinute(minutes: { minute: string; calls: number }[], now = Date.now()): { t: number; v: number }[] {
  const by = new Map(minutes.map((m) => [Date.parse(`${m.minute}:00Z`), m.calls]));
  const last = Math.floor(now / 60_000) * 60_000;
  return Array.from({ length: 60 }, (_, i) => {
    const t = last - (59 - i) * 60_000;
    return { t, v: by.get(t) ?? 0 };
  });
}

function Usage({ callsLine, kbLine, onLines, onError }: { callsLine: number; kbLine: number; onLines: (c: Settings) => Promise<boolean>; onError: (e: string) => void }) {
  const line = (key: string) => (d: string) => (/^\d+$/.test(d.trim()) ? onLines({ [key]: Number(d) }) : (onError('A line is a whole number.'), false));
  const calls = useDraft(String(callsLine), line('usage.callsPerMinute'));
  const kb = useDraft(String(kbLine), line('usage.kbPerMinute'));
  const u = useLoad(() => call<{ minutes: { minute: string; calls: number; bytes: number }[]; tools: { tool: string; calls: number; bytes: number }[]; above: boolean }>('GET', '/sessions/usage'), ['activity']);
  const lines = useMemo(() => [{ label: 'calls a minute', points: everyMinute(u.value?.minutes ?? []) }], [u.value]);
  return (
    <section className="rules-section" aria-label="Usage">
      <h3>Usage</h3>
      <div className="hint">Calls a minute over the last hour. Above your lines it shows amber here and in the overview; nothing is stopped: pause it if you want it to stop.</div>
      {u.value?.above && <div className="status">Above your lines this minute.</div>}
      {(u.value?.minutes.length ?? 0) > 0 ? <LineChart title="Calls a minute" lines={lines} above={callsLine} floor={0} limitLabel="Your line:" /> : <div className="hint">No calls in the last hour.</div>}
      {(u.value?.tools.length ?? 0) > 0 && (
        <ul className="usage-tools">
          {u.value!.tools.map((t) => (
            <li key={t.tool}>
              <span className="mono grow">{t.tool}</span>
              <span>{plural(t.calls, 'call')}</span>
              <span className="faint">{size(t.bytes)}</span>
            </li>
          ))}
        </ul>
      )}
      <div className="rules-grid">
        <label htmlFor="line-calls">Line: calls a minute</label>
        <input id="line-calls" className="w-xs" inputMode="numeric" {...calls} />
        <label htmlFor="line-kb">Line: KB read a minute</label>
        <input id="line-kb" className="w-xs" inputMode="numeric" {...kb} />
      </div>
    </section>
  );
}

function Tokens() {
  const tokens = useLoad(() => call<{ id: string; name: string; agent: string | null; createdAt: string; lastUsed: string | null; revokedAt: string | null }[]>('GET', '/rules/tokens'), ['rules']);
  const agentsLoad = useLoad(() => call<Agent[]>('GET', '/agents'), ['agents']);
  const agents = agentsLoad.value ?? [];
  const [name, setName] = useState('');
  const [agent, setAgent] = useState('');
  useResetWhenGone(agent, agentsLoad.value?.map((a) => a.name), () => setAgent(''));
  const [made, setMade] = useState<string | null>(null);
  const armed = useArmedConfirm();
  const make = async () => {
    try {
      const t = await call<{ token: string }>('POST', '/rules/tokens', { name: name.trim(), agent: agent || undefined });
      setMade(t.token);
      setName('');
    } catch (e) {
      tokens.setError((e as Error).message);
    }
  };
  return (
    <section className="rules-section" aria-label="Tokens">
      <h3>Tokens</h3>
      <div className="hint">A token is a password Conduit makes so that a program on this Mac may use it. It is free, and no account is needed. Henchmen needs one: name it Henchmen, leave Every tool, press Make, and paste it in Henchmen under Settings, Conduit. The default token (see Connect) may use every tool. A token made here can be for an agent: a connection with it acts as that agent, with only its tools. Only a hash is kept.</div>
      <ErrorLine error={tokens.error} />
      {made && (
        <div className="token-once">
          <div className="hint m-0">Shown once: copy it now.</div>
          <div className="inline">
            <code className="mono grow cell-wrap">{made}</code>
            <CopyButton text={made} label="Copy" />
            <button className="btn-ghost btn-sm" onClick={() => setMade(null)}>
              Done
            </button>
          </div>
        </div>
      )}
      <ul className="grant-list">
        {(tokens.value ?? []).map((t) => (
          <li key={t.id} className={t.revokedAt ? 'tool-off' : ''}>
            <span className="grow">{t.name}</span>
            <span className="faint">{t.agent ? `as ${t.agent}` : 'every tool'}</span>
            <span className="faint">{t.revokedAt ? `revoked ${when(t.revokedAt)}` : t.lastUsed ? `used ${when(t.lastUsed)}` : 'not used yet'}</span>
            {!t.revokedAt && (
              <>
                <button
                  className={`btn-ghost btn-sm ${armed.showsArmed(`r-${t.id}`) ? 'btn-on' : ''}`}
                  title="A new secret for this token, same name and agent; the old one stops working and the sessions using it end"
                  onBlur={armed.disarm}
                  onClick={() => {
                    if (!armed.isArmed(`r-${t.id}`)) return armed.arm(`r-${t.id}`);
                    armed.disarm();
                    void call<{ token: string }>('POST', `/rules/tokens/${t.id}/replace`)
                      .then((n) => setMade(n.token))
                      .catch((e) => tokens.setError((e as Error).message));
                  }}
                >
                  {armed.showsArmed(`r-${t.id}`) ? confirmLabel('replace it') : 'Replace'}
                </button>
                <button
                  className={`btn-ghost btn-sm btn-danger ${armed.showsArmed(`x-${t.id}`) ? 'btn-on' : ''}`}
                  title="It stops working, and the sessions using it end"
                  onBlur={armed.disarm}
                  onClick={() => {
                    if (!armed.isArmed(`x-${t.id}`)) return armed.arm(`x-${t.id}`);
                    armed.disarm();
                    void call('POST', `/rules/tokens/${t.id}/revoke`).catch((e) => tokens.setError((e as Error).message));
                  }}
                >
                  {armed.showsArmed(`x-${t.id}`) ? confirmLabel('revoke it') : 'Revoke'}
                </button>
              </>
            )}
          </li>
        ))}
      </ul>
      <form
        className="agent-new"
        onSubmit={(e) => {
          e.preventDefault();
          if (name.trim()) void make();
        }}
      >
        <input aria-label="New token's name" placeholder="New token's name (where it is used)" value={name} onChange={(e) => setName(e.target.value)} />
        <select aria-label="For" value={agent} onChange={(e) => setAgent(e.target.value)}>
          <option value="">Every tool</option>
          {agents.map((a) => (
            <option key={a.id} value={a.name}>
              As {a.name}
            </option>
          ))}
        </select>
        <button className="btn-secondary btn-sm" disabled={!name.trim()}>
          Make
        </button>
      </form>
    </section>
  );
}

/** The first sentence of a tool's description: enough to say what it is for. */
function firstSentence(text: string): string {
  const m = text.match(/^.*?[.:;](\s|$)/);
  return (m ? m[0] : text).replace(/[.:;]\s*$/, '').trim();
}
