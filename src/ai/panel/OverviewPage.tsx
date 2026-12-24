import { useMemo, useState, type ReactNode } from 'react';
import { diffLines } from '../../lib/lineDiff';
import { goTo } from '../../lib/nav';
import { byWord, call, clientName, daysOn, dueOf, isIdle, openAiPage, useMinute, when, type Agent, type Attention, type OpenSession, type Summary, type Topic } from './api';
import { Blank, ByMark, ErrorLine, Prose, useLoad, useResetWhenGone } from './ui';
import { AI_TARGET_LABEL, aiNotNow, aiOpen, useAiWaiting } from '../assistant';

interface Item {
  id: string;
  ref: string;
  title: string;
  /** its next step, as its handoff says it */
  next?: string | null;
  extra: string | null;
  topic: string | null;
}

interface Status {
  open: number;
  inProgress: Item[];
  blocked: Item[];
  overdue: Item[];
  dueSoon: Item[];
  inbox: number;
  blocking: number;
  sessions: OpenSession[];
  doneThisWeek: number;
  /** every one, where the lists above stop at 20 */
  counts: { inProgress: number; blocked: number; overdue: number };
  paused: boolean;
  usage: { above: boolean; now: { calls: number; kb: number }; lines: { calls: number; kb: number } } | null;
  /** per panel: how many are saved, and how many of those the assistant may read */
  readable: Record<string, { saved: number; readable: number }>;
}

/** Who is working, in a few words: each name once with how many share it, the most first, then
 *  how many more ("Claude Code ×2, conduit, 3 more"). */
export function workingWords(open: Pick<OpenSession, 'project' | 'client'>[], shown = 2): string {
  const by = new Map<string, number>();
  for (const s of open) {
    const name = s.project || clientName(s.client) || 'an assistant';
    by.set(name, (by.get(name) ?? 0) + 1);
  }
  const names = [...by.entries()].sort((a, b) => b[1] - a[1]);
  const said = names.slice(0, shown).map(([n, c]) => (c > 1 ? `${n} ×${c}` : n));
  const rest = names.slice(shown).reduce((a, [, c]) => a + c, 0);
  return [...said, ...(rest ? [`${rest} more`] : [])].join(', ');
}

const PANEL_NAMES: Record<string, string> = { db: 'DB', redis: 'Redis', kafka: 'Kafka', pulsar: 'Pulsar', logs: 'Logs', metrics: 'Metrics', config: 'Config', deploy: 'Deploy' };

/** Said when the assistant may read nothing at all: its reads (logs, a database, a cluster)
 *  need a saved connection or source with AI can read ticked; where the user saved some, a way
 *  there. */
function ReadsNothing({ readable }: { readable: Status['readable'] }) {
  const panels = Object.entries(readable);
  if (panels.some(([, c]) => c.readable > 0)) return null;
  const saved = panels.filter(([, c]) => c.saved > 0);
  return (
    <div className="status warn ov-reads">
      <span className="grow">
        The AI assistant can read nothing yet: no saved connection or source is open to it, so its reads (logs, a database, Redis, a cluster) refuse, and it looks elsewhere.{' '}
        {saved.length ? 'Tick AI can read on the ones it may use:' : 'Save one first (an SLS query in Logs is a good start), then tick AI can read.'}
      </span>
      {saved.length ? (
        saved.map(([id, c]) => (
          <button key={id} type="button" className="btn-secondary btn-sm" onClick={() => goTo(id)}>
            {PANEL_NAMES[id] ?? id} ({c.saved} saved)
          </button>
        ))
      ) : (
        <button type="button" className="btn-secondary btn-sm" onClick={() => goTo('logs')}>
          Open Logs
        </button>
      )}
    </div>
  );
}

/** Where things stand, as of now, and what was written about recent work. */
export default function OverviewPage() {
  const status = useLoad(() => call<Status>('GET', '/overview/status'), ['tasks', 'inbox', 'sessions', 'rules', 'activity']);
  const s = status.value;
  const looks = useLoad(() => call<Attention[]>('GET', '/tasks/attention'), ['tasks']);
  // each task is listed once, under the first heading that has it
  const seen = new Set((looks.value ?? []).map((a) => a.task.id));
  const once = (items: Item[]) => {
    const mine = items.filter((t) => !seen.has(t.id));
    mine.forEach((t) => seen.add(t.id));
    return mine;
  };
  const lists = s && { overdue: once(s.overdue), dueSoon: once(s.dueSoon), blocked: once(s.blocked), inProgress: once(s.inProgress) };
  // a connection that never made a call (a client's probe beside the one it works in) is not work
  const open: OpenSession[] = (s?.sessions ?? []).filter((x) => x.calls > 0);
  const minute = useMinute();
  const active = open.filter((x) => !isIdle(x.lastAt, minute));
  const idle = open.length - active.length;
  const resume = async () => {
    try {
      await call('PATCH', '/rules', { paused: false });
    } catch (e) {
      status.setError((e as Error).message);
    }
  };
  return (
    <div className="ai-page">
      <div className="ai-page-head">
        <div>
          <h2>Overview</h2>
          <div className="hint m-0">Where things stand now, and the summaries of recent work.</div>
        </div>
      </div>
      <ErrorLine error={status.error} />
      {s?.readable && <ReadsNothing readable={s.readable} />}
      {s?.paused && (
        <div className="status bad ov-paused">
          <span role="status">The AI assistant is paused: every tool tells it to wait for you.</span>
          <button className="btn-secondary btn-sm" onClick={() => void resume()}>
            Resume
          </button>
        </div>
      )}
      {s?.usage?.above && (
        <div className="status ov-usage">
          <span role="status">
            Busy: {s.usage.now.calls} calls and {Math.round(s.usage.now.kb)} KB read this minute, above your lines ({s.usage.lines.calls} calls, {s.usage.lines.kb} KB). Nothing is stopped; see Rules.
          </span>
          <button className="btn-ghost btn-sm" onClick={() => openAiPage('rules')}>
            Rules
          </button>
        </div>
      )}
      {s && (
        <div className="ov-cards">
          <Card label="In progress" n={s.counts.inProgress} go="tasks" show="in_progress" />
          <Card label="Blocked" n={s.counts.blocked} go="tasks" show="blocked" />
          <Card label="Overdue" n={s.counts.overdue} go="tasks" show="overdue" level={s.counts.overdue ? 'bad' : undefined} />
          <Card label="Waiting for you" n={s.inbox} go="inbox" level={s.blocking ? 'bad' : s.inbox ? 'warn' : undefined} note={s.blocking ? `${s.blocking} blocking` : undefined} />
          <Card label="Working now" n={active.length} go="sessions" note={[workingWords(active), idle && `${idle} idle`].filter(Boolean).join(' · ') || undefined} />
          <Card label="Done this week" n={s.doneThisWeek} go="tasks" show="done_week" />
        </div>
      )}
      <NeedsALook load={looks} />
      <Prepared />
      {lists && (
        <>
          <TaskList title="Overdue" items={lists.overdue} level="bad" show="overdue" />
          <TaskList title="Due soon" items={lists.dueSoon} level="warn" show="active" />
          <TaskList title="In progress" items={lists.inProgress} show="in_progress" />
          <TaskList title="Blocked" items={lists.blocked} show="blocked" />
        </>
      )}
      <Summaries />
    </div>
  );
}

/** A number, opening its page on what it counts (`show`: the Tasks filter). */
function Card({ label, n, go, show, level, note }: { label: string; n: number; go: string; show?: string; level?: 'bad' | 'warn'; note?: string }) {
  return (
    <button type="button" className={`ov-card ${level ? `ov-${level}` : ''}`} onClick={() => openAiPage(go, undefined, show)}>
      <span className="ov-n">{n}</span>
      <span className="ov-label">{label}</span>
      {note && <span className="ov-note">{note}</span>}
    </button>
  );
}

/** What the assistant prepared in the panels that the user has not run, sent or turned down yet. */
function Prepared() {
  const waiting = useAiWaiting();
  useMinute();
  if (!waiting.length) return null;
  return (
    <section className="ov-list ov-prepared" aria-label="Prepared for you to run">
      <div className="tasks-group-head">
        <span>Prepared for you to run</span>
        <span className="faint">{waiting.length}</span>
      </div>
      <ul>
        {waiting.map((w) => (
          <li key={w.id}>
            <span className="ov-prepared-what">
              {w.note || `Something in ${AI_TARGET_LABEL[w.target]}`}
              <span className="faint">
                {' '}
                · {AI_TARGET_LABEL[w.target]}
                {w.at ? ` · ${when(new Date(w.at).toISOString())}` : ''}
              </span>
            </span>
            <span className="ov-prepared-actions">
              <button className="btn-secondary btn-sm" onClick={() => aiOpen(w.target, w.id)}>
                Open
              </button>
              <button className="btn-ghost btn-sm" title="Tell the assistant you turned it down; nothing is run or saved" onClick={() => aiNotNow(w.id)}>
                Not now
              </button>
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}

/** How many of a list show before the rest is asked for. */
const FIRST = 5;

/** A task on a line of its own: its number and title, under them what matters about it here, and
 *  what to do with it at the end, in the same place on every line. */
function TaskLine({ t, about, tone, children }: { t: Pick<Item, 'id' | 'ref' | 'title' | 'topic'>; about?: string | null; tone?: 'bad' | 'warn'; children?: ReactNode }) {
  return (
    <li className="ov-line">
      <button type="button" className="ov-line-main" title={t.title} onClick={() => openAiPage('tasks', t.id)}>
        <span className="ref-no">{t.ref}</span>
        <span className="ov-line-title">{t.title}</span>
        <span className="ov-line-about">
          {about && <span className={tone ? `text-${tone}` : ''}>{about}</span>}
          {about && t.topic ? ' · ' : ''}
          {t.topic}
        </span>
      </button>
      {children && <span className="ov-line-actions">{children}</span>}
    </li>
  );
}

/** `extra` is the due date on the dated lists, and why it is blocked on the blocked one. */
function TaskList({ title, items, level, show }: { title: string; items: Item[]; level?: 'bad' | 'warn'; show: string }) {
  const [all, setAll] = useState(false);
  if (!items.length) return null;
  return (
    <section className="ov-list" aria-label={title}>
      <div className="tasks-group-head">
        <button type="button" className="ov-head" title="Show them in Tasks" onClick={() => openAiPage('tasks', undefined, show)}>
          {title}
        </button>
      </div>
      <ul>
        {(all ? items : items.slice(0, FIRST)).map((t) => {
          const due = t.extra ? dueOf(t.extra) : null;
          return <TaskLine key={t.id} t={t} about={due?.text ?? t.extra ?? (t.next && `Next: ${t.next}`)} tone={due ? level : undefined} />;
        })}
      </ul>
      {items.length > FIRST && (
        <button type="button" className="btn-ghost btn-sm ov-more" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? 'Show fewer' : `Show ${items.length - FIRST} more`}
        </button>
      )}
    </section>
  );
}

/** The latest summary of each scope; one at a time, with its versions and what changed. */
function Summaries() {
  const latest = useLoad(() => call<Summary[]>('GET', '/overview/summaries'), ['summaries']);
  const topicsLoad = useLoad(() => call<Topic[]>('GET', '/tasks/topics'), ['topics']);
  const agentsLoad = useLoad(() => call<Agent[]>('GET', '/agents'), ['agents']);
  const [pick, setPick] = useState<string>('global:');
  // every topic and agent may have one: those with one first, the others to write a first
  const withOne = new Set((latest.value ?? []).filter((s) => s.scope !== 'global').map((s) => `${s.scope}:${s.name}`));
  const without = [...(topicsLoad.value ?? []).map((t) => `topic:${t.name}`), ...(agentsLoad.value ?? []).map((a) => `agent:${a.name}`)].filter((k) => !withOne.has(k));
  useResetWhenGone(pick, latest.value && topicsLoad.value && agentsLoad.value ? ['global:', ...withOne, ...without] : null, () => (setPick('global:'), setEditing(null), setCompare(null)));
  const [scope, name] = [pick.split(':')[0], pick.slice(pick.indexOf(':') + 1)];
  const versions = useLoad(() => call<Summary[]>('GET', `/overview/summaries?scope=${scope}&name=${encodeURIComponent(name)}`), ['summaries'], [pick]);
  const [editing, setEditing] = useState<string | null>(null);
  const [compare, setCompare] = useState<number | null>(null);
  const list = latest.value ?? [];
  const vs = versions.value ?? [];
  const current = vs[0];
  const save = async () => {
    if (editing == null) return;
    try {
      await call('POST', '/overview/summaries', { scope, name, body: editing });
      setEditing(null);
    } catch (e) {
      versions.setError((e as Error).message);
    }
  };
  const older = compare != null ? vs.find((v) => v.id === compare) : undefined;
  const diff = useMemo(() => (older && current ? diffLines(older.body.split('\n'), current.body.split('\n')) : null), [older, current]);
  const label = (s: Summary) => (s.scope === 'global' ? 'Overall' : `${s.scope === 'topic' ? 'Topic' : 'Agent'}: ${s.name}`);
  return (
    <section className="ov-summaries" aria-label="Summaries">
      <div className="ai-page-head">
        <h3>Summaries</h3>
        <select aria-label="Summary of" value={pick} onChange={(e) => (setPick(e.target.value), setEditing(null), setCompare(null))}>
          <option value="global:">Overall</option>
          {list
            .filter((s) => s.scope !== 'global')
            .map((s) => (
              <option key={`${s.scope}:${s.name}`} value={`${s.scope}:${s.name}`}>
                {label(s)}
              </option>
            ))}
          {without.length > 0 && (
            <optgroup label="None yet">
              {without.map((k) => (
                <option key={k} value={k}>
                  {k.startsWith('topic:') ? 'Topic' : 'Agent'}: {k.slice(k.indexOf(':') + 1)}
                </option>
              ))}
            </optgroup>
          )}
        </select>
      </div>
      <ErrorLine error={versions.error} />
      {editing != null ? (
        <>
          <textarea aria-label="Summary" rows={14} value={editing} onChange={(e) => setEditing(e.target.value)} />
          <div className="inbox-actions">
            <button className="btn-primary btn-sm" disabled={!editing.trim()} onClick={() => void save()}>
              Save as a new version
            </button>
            <button className="btn-ghost btn-sm" onClick={() => setEditing(null)}>
              Cancel
            </button>
          </div>
        </>
      ) : current ? (
        <div className="ov-summary">
          <div className="ov-summary-meta faint">
            Version {vs.length} · {byWord(current.createdBy)} {when(current.createdAt)} <ByMark by={current.createdBy} />
            <span className="grow" />
            <button className="btn-ghost btn-sm" onClick={() => setEditing(current.body)}>
              Edit
            </button>
          </div>
          {diff ? (
            <pre className="ov-diff" aria-label="What changed">
              {diff.map((d, i) => (
                <span key={i} className={d.op === '+' ? 'diff-add' : d.op === '-' ? 'diff-del' : ''}>
                  {d.op === '+' ? '+ ' : d.op === '-' ? '− ' : '  '}
                  {d.text}
                  {'\n'}
                </span>
              ))}
            </pre>
          ) : (
            <Prose text={current.body} className="ov-summary-body" />
          )}
          {vs.length > 1 && (
            <div className="ov-versions">
              <span className="faint">Earlier versions:</span>
              {vs.slice(1, 12).map((v, i) => (
                <button key={v.id} type="button" className={`btn-ghost btn-sm ${compare === v.id ? 'btn-on' : ''}`} aria-pressed={compare === v.id} onClick={() => setCompare(compare === v.id ? null : v.id)} title="Show what changed since it">
                  v{vs.length - 1 - i} · {when(v.createdAt)}
                </button>
              ))}
            </div>
          )}
        </div>
      ) : (
        <Blank title="No summary yet">
          Ask your assistant to wrap up (the <code>wrap-up</code> prompt, or <code>summary_write</code>), or write one yourself.{' '}
          <button className="btn-ghost btn-sm" onClick={() => setEditing('')}>
            Write one
          </button>
        </Blank>
      )}
    </section>
  );
}

/** Tasks that need a look, and why: each goes on ("still on it", asked again in 3 days), or is
 *  opened to be closed with how it went, or not done. */
function NeedsALook({ load }: { load: ReturnType<typeof useLoad<Attention[]>> }) {
  const items = load.value ?? [];
  if (!items.length && !load.error) return null;
  const stillOn = async (id: string) => {
    try {
      await call('PATCH', `/tasks/${id}`, { snoozeUntil: daysOn(3) });
    } catch (e) {
      load.setError((e as Error).message);
    }
  };
  return (
    <section className="ov-list ov-look" aria-label="Needs a look">
      <ErrorLine error={load.error} />
      <div className="tasks-group-head">
        <span>Needs a look</span>
        <span className="faint">{items.length}</span>
      </div>
      <div className="hint m-0">These have waited a while. Still doing it? You are asked again in 3 days. Finished or not doing it? Open it and close it.</div>
      <ul>
        {items.map(({ task: t, why }) => (
          <TaskLine key={t.id} t={t} about={why} tone="warn">
            <button type="button" className="btn-secondary btn-sm" title="Not raised again for 3 days" onClick={() => void stillOn(t.id)}>
              Still on it
            </button>
            <button type="button" className="btn-secondary btn-sm" onClick={() => openAiPage('tasks', t.id)}>
              Open
            </button>
          </TaskLine>
        ))}
      </ul>
    </section>
  );
}
