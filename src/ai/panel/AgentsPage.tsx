import { useEffect, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { CopyButton } from '../../components/AttemptLog';
import { call, openAiPage, when, type Agent, type Skill, type ToolInfo, type Topic } from './api';
import { PageTitle, Blank, ErrorLine, MarkdownField, useDraft, useLoad, useSaver } from './ui';
import { skillHint } from './clients';
import SkillTests from './SkillTests';

/** Specialist agents the user names ("use the reviewer"). Skills, the procedures any of them
 *  follows, have a page of their own. */
export default function AgentsPage({ focus = null }: { focus?: string | null }) {
  return <Agents focus={focus} />;
}

/** `focus`: an agent to open at once (from ⌘K), as Skills takes one. */
function Agents({ focus }: { focus: string | null }) {
  const { value, error, reload, setError } = useLoad(() => call<Agent[]>('GET', '/agents'), ['agents']);
  const templates = useLoad(() => call<Record<string, string>[]>('GET', '/agents/templates'), []).value ?? [];
  const [selected, setSelected] = useState<string | null>(focus);
  useEffect(() => {
    if (focus) setSelected(focus);
  }, [focus]);
  const [name, setName] = useState('');
  const [from, setFrom] = useState('');
  const list = value ?? [];
  const current = list.find((a) => a.id === selected) ?? null;
  const create = async () => {
    const t = templates.find((x) => x.name === from);
    try {
      const a = await call<Agent>('POST', '/agents', { name: name.trim() || t?.name, description: t?.description, steps: t?.steps, standards: t?.standards });
      setName('');
      setFrom('');
      setSelected(a.id);
      await reload();
    } catch (e) {
      setError((e as Error).message);
    }
  };
  return (
    <div className={`split ${selected ? 'split-has-detail' : ''}`}>
      <div className="split-list">
        <PageTitle>Agents</PageTitle>
        <form
          className="agent-new"
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
        >
          <input aria-label="New agent's name" placeholder="New agent…" value={name} onChange={(e) => setName(e.target.value)} />
          <select aria-label="Start from" value={from} onChange={(e) => setFrom(e.target.value)}>
            <option value="">Blank</option>
            {templates.map((t) => (
              <option key={t.name} value={t.name}>
                From {t.name}
              </option>
            ))}
          </select>
          <button className="btn-primary btn-sm" disabled={!name.trim() && !from}>
            Add
          </button>
        </form>
        <ErrorLine error={error} />
        {value && list.length === 0 ? (
          <Blank title="No agents yet">
            An agent is a specialist you name when you ask: "use the reviewer". Start from a template (reviewer, debugger, deployer, writer) and make it yours.
          </Blank>
        ) : (
          <ul className="tasks-rows">
            {list.map((a) => (
              <li key={a.id} className={`task-row ${a.id === selected ? 'active' : ''}`}>
                <button type="button" className="task-row-main" aria-current={a.id === selected || undefined} onClick={() => setSelected(a.id)}>
                  <span className="task-row-title">{a.name}</span>
                  <span className="task-row-meta">
                    <span className="clip-2">{a.description || 'No description yet'}</span>
                    {a.tools && <span>{a.tools.length} tools</span>}
                  </span>
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
      <div className="split-detail">
        {current ? <AgentDetail key={current.id} a={current} onBack={() => setSelected(null)} /> : <Blank title="Pick an agent">How it works, its standards, its skills and tools, and its own instructions open here.</Blank>}
      </div>
    </div>
  );
}

function AgentDetail({ a: kept, onBack }: { a: Agent; onBack: () => void }) {
  const { item: a, save, error, setError } = useSaver(kept, (change) => call('PATCH', `/agents/${kept.id}`, change));
  const [token, setToken] = useState<string | null>(null);
  const del = useArmedConfirm();
  const skillsLoad = useLoad(() => call<Skill[]>('GET', '/agents/skills'), ['agents']);
  const skills = skillsLoad.value ?? [];
  // names it lists that nothing has any more (from before skills renamed their agents' lists)
  const goneSkills = skillsLoad.value ? a.skills.filter((n) => !skills.some((s) => s.name === n)) : [];
  const topics = useLoad(() => call<Topic[]>('GET', '/tasks/topics'), ['topics']).value ?? [];
  const tools = useLoad(
    () =>
      fetch('/api/mcp/tools')
        .then((r) => r.json())
        .then((d) => d.tools as ToolInfo[]),
    [],
  ).value ?? [];
  const instr = useLoad(() => call<{ scope: string; name: string | null; body: string }[]>('GET', '/rules/instructions'), ['rules']);
  const mine = instr.value?.find((i) => i.scope === 'agent' && i.name?.toLowerCase() === a.name.toLowerCase())?.body ?? '';
  const name = useDraft(a.name, (v) => (v.trim() ? save({ name: v }) : (setError('An agent needs a name.'), 'reset')));
  const description = useDraft(a.description, (v) => save({ description: v }));
  const saveInstructions = (v: string) =>
    call('POST', '/rules/instructions', { scope: 'agent', name: a.name, body: v }).then(
      () => true,
      (e) => (setError((e as Error).message), false),
    );
  const toggle = (list: string[], x: string) => (list.includes(x) ? list.filter((y) => y !== x) : [...list, x]);
  const makeToken = async () => {
    try {
      const t = await call<{ token: string }>('POST', '/rules/tokens', { name: `${a.name} agent`, agent: a.name });
      setToken(t.token);
    } catch (e) {
      setError((e as Error).message);
    }
  };
  return (
    <div className="task-detail">
      <div className="task-detail-top">
        <button type="button" className="btn-ghost btn-sm task-back" onClick={onBack}>
          ← Agents
        </button>
        <span className="grow" />
        <CopyButton label="Copy as a Claude Code agent" title="Save it as .claude/agents/<name>.md, and Claude Code can run it as a subagent" text={() => call<string>('GET', `/agents/${a.id}/claude`)} />
        <button
          type="button"
          className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`}
          onBlur={del.disarm}
          onClick={async () => {
            if (!del.isArmed('d')) return del.arm('d');
            try {
              await call('DELETE', `/agents/${a.id}`);
              onBack();
            } catch (e) {
              setError((e as Error).message);
            }
          }}
        >
          {del.showsArmed('d') ? confirmLabel('delete it: its instructions go and its tokens stop working') : 'Delete'}
        </button>
      </div>
      <textarea className="task-title-input" aria-label="Name" rows={1} {...name} onKeyDown={(e) => e.key === 'Enter' && (e.preventDefault(), (e.target as HTMLTextAreaElement).blur())} />
      <div className="hint m-0">Tell your assistant "use the {a.name.toLowerCase()} agent": it reads this with agent_get and works by it.</div>
      <ErrorLine error={error} />
      <label htmlFor="ag-desc">What it does</label>
      <textarea id="ag-desc" rows={2} {...description} />
      <label htmlFor="ag-steps">How it works</label>
      <MarkdownField id="ag-steps" label="How it works" value={a.steps} save={(v) => save({ steps: v })} rows={7} placeholder="1. …" />
      <label htmlFor="ag-std">Its standards</label>
      <MarkdownField id="ag-std" label="Its standards" value={a.standards} save={(v) => save({ standards: v })} rows={5} placeholder="What its work must meet; how it reports" />
      <label htmlFor="ag-instr">Your instructions for it</label>
      <MarkdownField id="ag-instr" label="Your instructions for it" value={mine} save={saveInstructions} rows={3} placeholder="Given with it every time (like a CLAUDE.md for this agent)" />

      <div className="task-section-head">Skills it uses</div>
      {skills.length === 0 && goneSkills.length === 0 ? (
        <div className="hint">
          No skills yet.{' '}
          <button type="button" className="btn-ghost btn-sm" onClick={() => openAiPage('skills')}>
            Open Skills
          </button>
        </div>
      ) : (
        <div className="chips-pick">
          {skills.map((s) => (
            <label key={s.id} className={`chip-pick ${a.skills.includes(s.name) ? 'on' : ''}`}>
              <input type="checkbox" checked={a.skills.includes(s.name)} onChange={() => void save({ skills: toggle(a.skills, s.name) })} />
              {s.name}
            </label>
          ))}
          {goneSkills.map((n) => (
            <button key={n} type="button" className="chip-pick chip-gone" title="No skill has this name any more" onClick={() => void save({ skills: a.skills.filter((x) => x !== n) })}>
              <s>{n}</s> · remove
            </button>
          ))}
        </div>
      )}
      <div className="task-section-head">Topics it knows</div>
      <div className="chips-pick">
        {topics.map((t) => (
          <label key={t.name} className={`chip-pick ${a.topics.includes(t.name) ? 'on' : ''}`}>
            <input type="checkbox" checked={a.topics.includes(t.name)} onChange={() => void save({ topics: toggle(a.topics, t.name) })} />
            {t.name}
          </label>
        ))}
        {topics.length === 0 && <span className="hint m-0">No topics yet (tasks make them).</span>}
      </div>

      <div className="task-section-head">Tools</div>
      <div className="seg seg-sm" role="group" aria-label="Tools it may use">
        <button type="button" className={a.tools === null ? 'on' : ''} aria-pressed={a.tools === null} onClick={() => void save({ tools: null })}>
          Every tool
        </button>
        <button type="button" className={a.tools !== null ? 'on' : ''} aria-pressed={a.tools !== null} onClick={() => a.tools === null && void save({ tools: [] })}>
          Only these
        </button>
      </div>
      {a.tools !== null && (
        <>
          <div className="hint">Enforced for connections made with this agent's own token; otherwise guidance it is told.</div>
          <div className="chips-pick">
            {tools.map((t) => (
              <label key={t.name} className={`chip-pick mono ${a.tools!.includes(t.name) ? 'on' : ''}`} title={t.description}>
                <input type="checkbox" checked={a.tools!.includes(t.name)} onChange={() => void save({ tools: toggle(a.tools!, t.name) })} />
                {t.name}
              </label>
            ))}
          </div>
        </>
      )}
      <div className="task-section-head">Its own token</div>
      {token ? (
        <div className="token-once">
          <div className="hint m-0">Shown once: copy it now. A connection with it acts as {a.name}, with only its tools.</div>
          <div className="inline">
            <code className="mono grow cell-wrap">{token}</code>
            <CopyButton text={token} label="Copy" />
          </div>
        </div>
      ) : (
        <button className="btn-secondary btn-sm" onClick={() => void makeToken()}>
          Make a token for {a.name}
        </button>
      )}
      <div className="task-meta faint">
        Made {when(a.createdAt)} · changed {when(a.updatedAt)}
      </div>
    </div>
  );
}

/** Skills: procedures for a kind of work (the tools, the steps, the pitfalls) that every session
 *  follows when that work comes up, and the user calls as a prompt. */
export function Skills({ focus = null }: { focus?: string | null }) {
  const { value, error, reload, setError } = useLoad(() => call<Skill[]>('GET', '/agents/skills'), ['agents']);
  const [selected, setSelected] = useState<string | null>(focus);
  useEffect(() => {
    if (focus) setSelected(focus);
  }, [focus]);
  const [name, setName] = useState('');
  const list = value ?? [];
  const current = list.find((s) => s.id === selected) ?? null;
  const create = async () => {
    try {
      const s = await call<Skill>('POST', '/agents/skills', { name: name.trim() });
      setName('');
      setSelected(s.id);
      await reload();
    } catch (e) {
      setError((e as Error).message);
    }
  };
  return (
    <div className={`split ${selected ? 'split-has-detail' : ''}`}>
      <div className="split-list">
        <PageTitle>Skills</PageTitle>
        <form
          className="tasks-new"
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
        >
          <input aria-label="New skill's name" placeholder="New skill…" value={name} onChange={(e) => setName(e.target.value)} />
          <button className="btn-primary btn-sm" disabled={!name.trim()}>
            Add
          </button>
        </form>
        <ErrorLine error={error} />
        {value && list.length === 0 ? (
          <Blank title="No skills yet">A skill is a procedure for a kind of work (how to roll back, how to read slow queries). The assistant reads it with skill_get; Claude Code offers it as a slash command, Claude Desktop in its + menu.</Blank>
        ) : (
          <ul className="tasks-rows">
            {list.map((s) => (
              <li key={s.id} className={`task-row ${s.id === selected ? 'active' : ''}`}>
                <button type="button" className="task-row-main" aria-current={s.id === selected || undefined} onClick={() => setSelected(s.id)}>
                  <span className="task-row-title">{s.name}</span>
                  {s.description && <span className="task-row-meta clip-2">{s.description}</span>}
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
      <div className="split-detail">{current ? <SkillDetail key={current.id} s={current} onBack={() => setSelected(null)} /> : <Blank title="Pick a skill">Its procedure opens here.</Blank>}</div>
    </div>
  );
}

function SkillDetail({ s, onBack }: { s: Skill; onBack: () => void }) {
  const [error, setError] = useState('');
  const del = useArmedConfirm();
  const save = (change: Record<string, string>) =>
    call('PATCH', `/agents/skills/${s.id}`, change).then(
      () => (setError(''), true),
      (e) => (setError((e as Error).message), false),
    );
  const name = useDraft(s.name, (v) => (v.trim() ? save({ name: v }) : (setError('A skill needs a name.'), 'reset')));
  const description = useDraft(s.description, (v) => save({ description: v }));
  return (
    <div className="task-detail">
      <div className="task-detail-top">
        <button type="button" className="btn-ghost btn-sm task-back" onClick={onBack}>
          ← Skills
        </button>
        <span className="grow" />
        <button
          type="button"
          className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`}
          onBlur={del.disarm}
          onClick={async () => {
            if (!del.isArmed('d')) return del.arm('d');
            try {
              await call('DELETE', `/agents/skills/${s.id}`);
              onBack();
            } catch (e) {
              setError((e as Error).message);
            }
          }}
        >
          {del.showsArmed('d') ? confirmLabel('delete it') : 'Delete'}
        </button>
      </div>
      <textarea className="task-title-input" aria-label="Name" rows={1} {...name} onKeyDown={(e) => e.key === 'Enter' && (e.preventDefault(), (e.target as HTMLTextAreaElement).blur())} />
      <div className="hint m-0 skill-where">
        {skillHint(s.prompt).map((h) => (
          <span key={h.client}>
            {h.client}: <code>{h.how}</code>
          </span>
        ))}
      </div>
      <ErrorLine error={error} />
      <label htmlFor="sk-desc">When it applies</label>
      <textarea id="sk-desc" rows={2} {...description} />
      <label htmlFor="sk-body">The procedure</label>
      <MarkdownField id="sk-body" label="The procedure" value={s.body} save={(v) => save({ body: v })} rows={14} placeholder={'1. …\n2. …\nCheck: …'} />
      <SkillTests key={s.id} s={s} />
    </div>
  );
}
