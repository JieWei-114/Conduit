import { useEffect, useMemo, useRef, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { PageTitle, DateField, MarkdownField, RefChip, useDraft, useLoad } from './ui';
import { openNotesOf } from './NotesPage';
import { TopicTools } from './TopicTools';
import { goTo } from '../../lib/nav';
import { PRIORITIES, STATUSES, byWord, call, closed, daysOn, dueOf, useChanges, type Attention, type HandoffLine, type HistoryEntry, type Link, type Status, type Step, type Task, type Topic } from './api';

type Show = 'active' | Status | 'overdue' | 'done_week' | 'all';
const SHOWS: { id: Show; label: string }[] = [{ id: 'active', label: 'Active' }, ...STATUSES, { id: 'overdue', label: 'Overdue' }, { id: 'done_week', label: 'Done this week' }, { id: 'all', label: 'All' }];

/** What the Overview's cards count, read from what the server lists: open work past its due day
 *  that the user is not still on (snoozed), and work done in the last 7 days. */
export function matchesShow(t: Task, show: Show, now = new Date()): boolean {
  if (show === 'overdue') return !closed(t.status) && dueOf(t.due, now)?.level === 'over' && !(t.snoozeUntil && t.snoozeUntil >= daysOn(0, now));
  if (show === 'done_week') return t.status === 'done' && !!t.closedAt && now.getTime() - Date.parse(t.closedAt) <= 7 * 86_400_000;
  return true;
}
const LS = 'conduit.ai.tasks.view.v1';

/** Where a link can take the user: a Conduit panel by its id, or a web address. */
const LINK_KINDS: { id: string; label: string }[] = [
  { id: 'url', label: 'Web address' },
  { id: 'http', label: 'HTTP request' },
  { id: 'grpc', label: 'gRPC call' },
  { id: 'db', label: 'DB query' },
  { id: 'logs', label: 'Logs source' },
  { id: 'metrics', label: 'Metrics source' },
  { id: 'config', label: 'Config source' },
  { id: 'deploy', label: 'Deployment or pipeline' },
  { id: 'commands', label: 'Command' },
];

function loadView(): { show: Show; topic: string } {
  try {
    return { show: 'active', topic: '', ...JSON.parse(localStorage.getItem(LS) ?? '{}') };
  } catch {
    return { show: 'active', topic: '' };
  }
}

export default function TasksPage({ focus, show }: { focus?: string | null; show?: { show: string; n: number } | null }) {
  const [view, setView] = useState(loadView);
  const [q, setQ] = useState('');
  const [tasks, setTasks] = useState<Task[]>([]);
  const [topics, setTopics] = useState<Topic[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [newTitle, setNewTitle] = useState('');
  const seq = useRef(0);
  // opened on one task (from the overview, the inbox): shown, whatever its status
  useEffect(() => {
    if (!focus) return;
    setSelected(focus);
    setView((v) => ({ ...v, show: 'all', topic: '' }));
  }, [focus]);
  // opened from an overview card: on what it counts, every topic
  useEffect(() => {
    if (show && SHOWS.some((x) => x.id === show.show)) keepView({ show: show.show as Show, topic: '' });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [show]);

  const keepView = (v: typeof view) => {
    setView(v);
    try {
      localStorage.setItem(LS, JSON.stringify(v));
    } catch {
      /* kept for this visit only */
    }
  };

  const load = async () => {
    const n = ++seq.current;
    const status = view.show === 'active' || view.show === 'overdue' ? 'open,in_progress,blocked' : view.show === 'all' ? '' : view.show === 'done_week' ? 'done' : view.show;
    const qs = new URLSearchParams({ status, topic: view.topic, q: q.trim() });
    try {
      const [ts, tp] = await Promise.all([call<Task[]>('GET', `/tasks?${qs}`), call<Topic[]>('GET', '/tasks/topics')]);
      if (n !== seq.current) return;
      setTasks(ts.filter((t) => matchesShow(t, view.show)));
      setTopics(tp);
      setError('');
      // its topic renamed or deleted meanwhile: every topic again, not a list filtered on nothing
      if (view.topic && !tp.some((t) => t.name === view.topic && t.total > 0)) keepView({ ...view, topic: '' });
    } catch (e) {
      if (n === seq.current) setError((e as Error).message);
    }
  };
  // typing in the search waits for a pause
  useEffect(() => {
    const t = setTimeout(() => void load(), q ? 200 : 0);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view, q]);
  useChanges(['tasks', 'topics'], () => void load());

  const create = async () => {
    const title = newTitle.trim();
    if (!title) return;
    try {
      const t = await call<Task>('POST', '/tasks', { title, topic: view.topic || undefined });
      setNewTitle('');
      setSelected(t.id);
      await load();
    } catch (e) {
      setError((e as Error).message);
    }
  };

  // ticked in the list with sub-tasks still open: opened, asking first
  const [askClose, setAskClose] = useState<{ id: string; n: number } | null>(null);
  const toggleDone = async (t: Task) => {
    if (t.status !== 'done' && t.subOpen > 0) {
      setSelected(t.id);
      setAskClose({ id: t.id, n: Date.now() });
      return;
    }
    try {
      await call('PATCH', `/tasks/${t.id}`, { status: t.status === 'done' ? 'open' : 'done' });
    } catch (e) {
      setError((e as Error).message);
    }
  };

  // by topic, A to Z with no topic last: a topic keeps its place while its tasks change; within
  // one, the order the server gives (open by priority, due, then as added; closed after)
  const shownTopic = topics.find((t) => t.name === view.topic);
  const groups = useMemo(() => {
    const by = new Map<string, Task[]>();
    for (const t of tasks) {
      const k = t.topic ?? '';
      const list = by.get(k);
      if (list) list.push(t);
      else by.set(k, [t]);
    }
    return [...by.entries()].sort(([a], [b]) => (a === '' ? 1 : b === '' ? -1 : a.localeCompare(b, undefined, { sensitivity: 'base' })));
  }, [tasks]);
  // sub-tasks under their task, folded away when the user folds it (kept per task, on this device)
  const [folded, setFolded] = useState<Set<string>>(() => {
    try {
      return new Set(JSON.parse(localStorage.getItem('conduit.tasks.folded') ?? '[]'));
    } catch {
      return new Set();
    }
  });
  const fold = (ref: string) =>
    setFolded((f) => {
      const next = new Set(f);
      if (!next.delete(ref)) next.add(ref);
      try {
        localStorage.setItem('conduit.tasks.folded', JSON.stringify([...next]));
      } catch {
        // not kept: folded for now only
      }
      return next;
    });
  /** A topic's tasks as rows: each task, then its sub-tasks shown here; a sub-task whose task is
   *  not shown stands alone, saying what it is part of. */
  const tree = (ts: Task[]) => {
    const shown = new Set(ts.map((t) => t.ref));
    const rows: { t: Task; depth: 0 | 1 }[] = [];
    for (const t of ts) {
      if (t.parent && shown.has(t.parent)) continue;
      rows.push({ t, depth: 0 });
      // its parts in the order they were added (T2, T3, T4), as a checklist reads
      if (!t.parent && !folded.has(t.ref)) for (const s of ts.filter((s) => s.parent === t.ref).sort(byRef)) rows.push({ t: s, depth: 1 });
    }
    return rows;
  };
  // the task open stays open when it leaves what is shown (closed in the Active view): read alone
  const listed = tasks.find((t) => t.id === selected) ?? null;
  const alone = useLoad(() => (selected && !listed ? call<Task>('GET', `/tasks/${selected}`) : Promise.resolve(null)), ['tasks'], [selected, !!listed]).value;
  const current = listed ?? (alone && alone.id === selected ? alone : null);

  return (
    <div className={`tasks ${current || selected ? 'tasks-has-detail' : ''}`}>
      <div className="tasks-list">
        <PageTitle>Tasks</PageTitle>
        <input className="tasks-search" aria-label="Find tasks" placeholder="Find tasks…" value={q} spellCheck={false} onChange={(e) => setQ(e.target.value)} />
        <div className="tasks-bar">
          <select aria-label="Show" value={view.show} onChange={(e) => keepView({ ...view, show: e.target.value as Show })}>
            {SHOWS.map((s) => (
              <option key={s.id} value={s.id}>
                {s.id === 'active' ? 'Active (not closed)' : s.id === 'all' ? 'Every status' : s.label}
              </option>
            ))}
          </select>
          <select aria-label="Show topic" value={view.topic} onChange={(e) => keepView({ ...view, topic: e.target.value })}>
            <option value="">All topics</option>
            {topics
              .filter((t) => t.total > 0)
              .map((t) => (
                <option key={t.name} value={t.name}>
                  {t.name} ({t.open} open)
                </option>
              ))}
          </select>
        </div>
        {view.topic && <TopicTools key={view.topic} name={view.topic} topics={topics} onRenamed={(n) => keepView({ ...view, topic: n })} onDeleted={() => keepView({ ...view, topic: '' })} onError={setError} />}
        <form
          className="tasks-new"
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
        >
          <input aria-label="New task" placeholder={view.topic ? `New task in ${view.topic}…` : 'New task…'} value={newTitle} onChange={(e) => setNewTitle(e.target.value)} />
          <button className="btn-primary btn-sm" disabled={!newTitle.trim()}>
            Add
          </button>
        </form>
        {error && (
          <div className="status bad">
            <span role="status">{error}</span>
          </div>
        )}
        {tasks.length === 0 ? (
          <div className="tasks-empty">
            <div className="tasks-empty-title">{q ? 'No task has those words' : view.show === 'active' ? 'Nothing to do' : 'No tasks here'}</div>
            {shownTopic && !q && shownTopic.knowledge + shownTopic.notes > 0 ? (
              // a topic that holds notes but no task here: say what it holds, and where
              <div className="hint">
                {shownTopic.name} has {shownTopic.total ? 'no open tasks' : 'no tasks'}; it holds{' '}
                {[shownTopic.knowledge && `${shownTopic.knowledge} knowledge or lesson${shownTopic.knowledge === 1 ? '' : 's'}`, shownTopic.notes && `${shownTopic.notes} note${shownTopic.notes === 1 ? '' : 's'} or question${shownTopic.notes === 1 ? '' : 's'}`].filter(Boolean).join(' and ')}.{' '}
                <button type="button" className="btn-secondary btn-sm" onClick={() => void openNotesOf(shownTopic.name)}>
                  Open in Notes
                </button>
              </div>
            ) : (
              <div className="hint">{q ? 'Try fewer words, or show all statuses.' : 'Add one above, or let the AI assistant add them as it works (task_add).'}</div>
            )}
          </div>
        ) : (
          groups.map(([topic, ts]) => (
            <section key={topic} className="tasks-group" aria-label={topic || 'No topic'}>
              <div className="tasks-group-head">
                <span>{topic || 'No topic'}</span>
                <span className="faint">{ts.length}</span>
              </div>
              <ul className="tasks-rows">
                {tree(ts).map(({ t, depth }) => (
                  <TaskRow
                    key={t.id}
                    t={t}
                    depth={depth}
                    alone={!!t.parent && depth === 0}
                    folded={t.subTotal > 0 && ts.some((s) => s.parent === t.ref) ? folded.has(t.ref) : null}
                    onFold={() => fold(t.ref)}
                    active={t.id === selected}
                    onOpen={() => setSelected(t.id)}
                    onToggle={() => void toggleDone(t)}
                  />
                ))}
              </ul>
            </section>
          ))
        )}
      </div>
      <div className="tasks-detail">
        {current ? (
          <TaskDetail
            key={current.id}
            t={current}
            hidden={!listed}
            topics={topics}
            onBack={() => setSelected(null)}
            onDeleted={() => setSelected(null)}
            onOpen={setSelected}
            askClose={askClose?.id === current.id ? askClose.n : 0}
            onSaved={(saved) => setTasks((ts) => ts.map((x) => (x.id === saved.id ? saved : x)))}
          />
        ) : (
          <div className="tasks-empty">
            <div className="tasks-empty-title">{selected ? 'Not in this list' : 'Pick a task'}</div>
            <div className="hint">{selected ? 'It does not match what is shown: show all, or pick another.' : 'Its details, steps, links, how it was solved, and what changed open here.'}</div>
          </div>
        )}
      </div>
    </div>
  );
}

function TaskRow({
  t,
  depth = 0,
  alone = false,
  folded = null,
  onFold,
  active,
  onOpen,
  onToggle,
}: {
  t: Task;
  depth?: 0 | 1;
  /** a sub-task shown without its task */
  alone?: boolean;
  /** its sub-tasks shown under it: folded away or not; null: none shown */
  folded?: boolean | null;
  onFold?: () => void;
  active: boolean;
  onOpen: () => void;
  onToggle: () => void;
}) {
  const due = closed(t.status) ? null : dueOf(t.due);
  const doneSteps = t.steps.filter((s) => s.done).length;
  return (
    <li className={`task-row ${depth ? 'task-sub' : ''} ${active ? 'active' : ''} ${closed(t.status) ? 'task-closed' : ''}`}>
      {folded !== null ? (
        <button type="button" className="task-fold" aria-expanded={!folded} aria-label={`${folded ? 'Show' : 'Hide'} the sub-tasks of ${t.title}`} onClick={onFold}>
          {folded ? '▸' : '▾'}
        </button>
      ) : (
        <span className="task-fold" aria-hidden="true" />
      )}
      <input type="checkbox" checked={t.status === 'done'} aria-label={`${t.status === 'done' ? 'Open again' : 'Mark done'}: ${t.title}`} onChange={onToggle} />
      <button type="button" className="task-row-main" aria-current={active || undefined} onClick={onOpen}>
        <span className="task-row-title">
          {/* the dot's place is kept with no priority, so every number starts in one column */}
          {t.priority > 0 ? <span className={`prio prio-${t.priority}`} title={`${PRIORITIES[t.priority]} priority`} aria-label={`${PRIORITIES[t.priority]} priority`} /> : <span className="prio" aria-hidden="true" />}
          <span className="ref-no">{t.ref}</span>
          <span className="task-row-text" title={t.title}>
            {t.title}
          </span>
          {/* on the title's line: alone on a line of its own it doubled the row */}
          {t.createdBy === 'assistant' && (
            <span className="task-ai" title="Added by the AI assistant">
              AI
            </span>
          )}
        </span>
        <span className="task-row-meta">
          {t.status !== 'open' && t.status !== 'done' && <span className={`task-status s-${t.status}`}>{STATUSES.find((s) => s.id === t.status)?.label}</span>}
          {!closed(t.status) && t.next && (
            <span className="task-next" title="The next step, from its handoff">
              next: {t.next}
            </span>
          )}
          {due && <span className={`task-due due-${due.level}`}>{due.text}</span>}
          {t.subTotal > 0 && (
            <span className={`task-subs ${t.subOpen === 0 ? 'all-done' : ''}`} title={`${t.subTotal - t.subOpen} of ${t.subTotal} sub-tasks closed`}>
              {t.subTotal - t.subOpen}/{t.subTotal} sub-tasks
            </span>
          )}
          {alone && <span className="faint">part of {t.parent}</span>}
          {t.steps.length > 0 && (
            <span className="faint">
              {doneSteps}/{t.steps.length} steps
            </span>
          )}
          {t.tags.map((g) => (
            <span key={g} className="task-tag">
              #{g}
            </span>
          ))}
          {!t.aiMayEdit && (
            <span className="faint" title="The AI assistant may not change it without asking">
              locked
            </span>
          )}
        </span>
      </button>
    </li>
  );
}

/** The topic shown: renamed, or deleted (its tasks stay, without a topic). */
function TaskDetail({
  t: kept,
  hidden = false,
  topics,
  onBack,
  onDeleted,
  onSaved,
  onOpen,
  askClose = 0,
}: {
  t: Task;
  hidden?: boolean;
  topics: Topic[];
  onBack: () => void;
  onDeleted: () => void;
  onSaved: (t: Task) => void;
  /** open another task (its id) */
  onOpen: (id: string) => void;
  /** set (anew each time) when it was ticked done in the list with sub-tasks still open */
  askClose?: number;
}) {
  // a change shows at once, before the server has it; what the server says next replaces it
  const [local, setLocal] = useState<Partial<Task>>({});
  // while a save is on its way, what the server sends is older than what is shown: kept until
  // the saves are in
  const saving = useRef(0);
  useEffect(() => {
    if (!saving.current) setLocal({});
  }, [kept.updatedAt]);
  const t: Task = { ...kept, ...local };
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  const [history, setHistory] = useState<HistoryEntry[] | null>(null);
  const [newStep, setNewStep] = useState('');
  const resolutionRef = useRef<HTMLTextAreaElement>(null);
  const del = useArmedConfirm();
  const clearHistory = useArmedConfirm();
  // with sub-tasks, Delete asks which way: the question stays until it is answered, cancelled,
  // or left (Esc, a press elsewhere, or Tab taking the focus elsewhere), its first answer focused
  const [askDelete, setAskDelete] = useState(false);
  const askRef = useRef<HTMLDivElement>(null);
  const askToggleRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!askDelete) return;
    askRef.current?.querySelector<HTMLButtonElement>('button')?.focus();
    // not on blur: WebKit (the app's window on macOS) does not focus a button that is pressed, so
    // the focus leaves the group for the page as the press starts, and closing on that would take
    // the buttons away before the click lands on them
    const inside = (n: EventTarget | null) => n instanceof Node && (!!askRef.current?.contains(n) || !!askToggleRef.current?.contains(n));
    const press = (e: PointerEvent) => !inside(e.target) && setAskDelete(false);
    const focus = (e: FocusEvent) => !inside(e.target) && setAskDelete(false);
    // Esc on the document too: after a press in the group WebKit leaves the focus on the page,
    // where the group would never hear the key; taken before anything else that reads Esc
    const key = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || !(inside(e.target) || e.target === document.body || e.target === document.documentElement)) return;
      e.stopPropagation();
      setAskDelete(false);
    };
    document.addEventListener('pointerdown', press, true);
    document.addEventListener('focusin', focus);
    document.addEventListener('keydown', key, true);
    return () => {
      document.removeEventListener('pointerdown', press, true);
      document.removeEventListener('focusin', focus);
      document.removeEventListener('keydown', key, true);
    };
  }, [askDelete]);

  const save = async (change: Partial<Record<string, unknown>>) => {
    setLocal((l) => ({ ...l, ...(change as Partial<Task>) }));
    saving.current++;
    try {
      const saved = await call<Task>('PATCH', `/tasks/${t.id}`, change);
      // the last save in: the task as the server keeps it (tags as it cleaned them) is shown
      if (saving.current === 1) {
        onSaved(saved);
        setLocal({});
      }
      setError('');
      setSaved(true);
      setTimeout(() => setSaved(false), 1200);
      if (history) void loadHistory();
      return true;
    } catch (e) {
      // not saved: that change goes back to what is kept; others on their way stay
      setLocal((l) => Object.fromEntries(Object.entries(l).filter(([k]) => !(k in change))) as Partial<Task>);
      setError((e as Error).message);
      return false;
    } finally {
      saving.current--;
    }
  };
  const loadHistory = async () => {
    try {
      setHistory(await call<HistoryEntry[]>('GET', `/tasks/${t.id}/history`));
    } catch (e) {
      setError((e as Error).message);
    }
  };
  useChanges(['tasks'], () => history && void loadHistory());

  const title = useDraft(t.title, (v) => (v.trim() ? save({ title: v }) : (setError('A task needs a title.'), 'reset')));
  const topic = useDraft(t.topic ?? '', (v) => save({ topic: v }));

  const setSteps = (steps: Step[]) => void save({ steps });
  const setLinks = (links: Link[]) => void save({ links });
  // its sub-tasks, and the task it is part of (one level: one or the other)
  const subs = useLoad(() => (t.subTotal > 0 && !t.parent ? call<Task[]>('GET', `/tasks?parent=${t.id}`) : Promise.resolve([] as Task[])), ['tasks'], [t.id, t.subTotal]);
  const parent = useLoad(() => (t.parent ? call<Task>('GET', `/tasks/${t.parent}`) : Promise.resolve(null)), ['tasks'], [t.parent]).value;
  // what it may become part of: an open task of its own, not itself
  const [choosingParent, setChoosingParent] = useState(false);
  const candidates = useLoad(() => (choosingParent ? call<Task[]>('GET', '/tasks?status=open,in_progress,blocked') : Promise.resolve([] as Task[])), ['tasks'], [choosingParent]).value?.filter((x) => !x.parent && x.id !== t.id) ?? [];
  const [newSub, setNewSub] = useState('');
  const addSub = async () => {
    const title = newSub.trim();
    if (!title) return;
    try {
      await call('POST', '/tasks', { title, parent: t.id });
      setNewSub('');
      setError('');
    } catch (e) {
      setError((e as Error).message);
    }
  };
  // closing a task with open sub-tasks asks first
  const [closingAnyway, setClosingAnyway] = useState<Status | null>(askClose ? 'done' : null);
  useEffect(() => {
    if (askClose) setClosingAnyway('done');
  }, [askClose]);
  // why it needs a look, when it does: answered here (going on, done, not doing it)
  const look = useLoad(() => call<Attention[]>('GET', '/tasks/attention'), ['tasks']).value?.find((a) => a.task.id === t.id);
  const setStatus = (status: Status, sure = false) => {
    if (closed(status) && !closed(t.status) && t.subOpen > 0 && !sure) return setClosingAnyway(status);
    setClosingAnyway(null);
    void save({ status });
    // closed: the place to say how is next
    if (closed(status)) setTimeout(() => resolutionRef.current?.focus(), 0);
  };

  return (
    <div className="task-detail">
      <div className="task-detail-top">
        <button type="button" className="btn-ghost btn-sm task-back" onClick={onBack}>
          ← Tasks
        </button>
        <RefChip short={t.ref} />
        <span className="grow" />
        {saved && (
          <span className="faint" role="status">
            Saved
          </span>
        )}
        <button
          ref={askToggleRef}
          type="button"
          className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') || askDelete ? 'btn-on' : ''}`}
          aria-expanded={t.subTotal > 0 ? askDelete : undefined}
          title="Moves it to the recycle bin: restorable for 30 days"
          onBlur={del.disarm}
          onClick={async () => {
            // with sub-tasks, which way is asked below
            if (t.subTotal > 0) return setAskDelete(!askDelete);
            if (!del.isArmed('d')) return del.arm('d');
            try {
              await call('DELETE', `/tasks/${t.id}`);
              onDeleted();
            } catch (e) {
              setError((e as Error).message);
            }
          }}
        >
          {t.subTotal > 0 ? 'Delete…' : del.showsArmed('d') ? confirmLabel('delete it') : 'Delete'}
        </button>
      </div>
      {askDelete && t.subTotal > 0 && (
        <div
          ref={askRef}
          className="status warn task-ask"
          role="group"
          aria-label="Delete it with its sub-tasks?"
        >
          <span className="grow">
            It has {t.subTotal === 1 ? '1 sub-task' : `${t.subTotal} sub-tasks`}. Delete {t.subTotal === 1 ? 'it' : 'them'} too, or keep {t.subTotal === 1 ? 'it as a task' : 'them as tasks'} of {t.subTotal === 1 ? 'its' : 'their'} own?
          </span>
          {(['keep', 'delete'] as const).map((how) => (
            <button
              key={how}
              type="button"
              className={`btn-sm ${how === 'delete' ? 'btn-secondary btn-danger' : 'btn-secondary'}`}
              onClick={async () => {
                try {
                  await call('DELETE', `/tasks/${t.id}?subtasks=${how}`);
                  onDeleted();
                } catch (e) {
                  setError((e as Error).message);
                }
              }}
            >
              {how === 'delete' ? `Delete with ${t.subTotal === 1 ? 'it' : `all ${t.subTotal}`}` : `Keep ${t.subTotal === 1 ? 'it' : 'them'}`}
            </button>
          ))}
          <button type="button" className="btn-ghost btn-sm" onClick={() => setAskDelete(false)}>
            Cancel
          </button>
        </div>
      )}
      <textarea className="task-title-input" aria-label="Title" rows={1} {...title} onKeyDown={(e) => e.key === 'Enter' && (e.preventDefault(), (e.target as HTMLTextAreaElement).blur())} />
      {error && (
        <div className="status bad">
          <span role="status">{error}</span>
        </div>
      )}
      {parent && (
        <div className="task-parent">
          <span className="faint">Part of</span>
          <button type="button" className="btn-ghost btn-sm" onClick={() => onOpen(parent.id)}>
            <span className="ref-no">{parent.ref}</span>
            {parent.title}
          </button>
          {parent.subOpen === 0 && closed(t.status) && !closed(parent.status) && (
            <span className="status task-ask" role="status">
              <span className="grow">Every sub-task of {parent.ref} is closed.</span>
              <button
                type="button"
                className="btn-secondary btn-sm"
                onClick={async () => {
                  try {
                    await call('PATCH', `/tasks/${parent.id}`, { status: 'done' });
                    onOpen(parent.id);
                  } catch (e) {
                    setError((e as Error).message);
                  }
                }}
              >
                Close {parent.ref} too
              </button>
            </span>
          )}
        </div>
      )}
      {look && !closed(t.status) && (
        <div className="status warn task-ask task-look" role="status">
          <span className="grow">Needs a look: {look.why}.</span>
          <span className="task-look-acts">
            <button type="button" className="btn-ghost btn-sm" title="Not raised again for 3 days" onClick={() => void save({ snoozeUntil: daysOn(3) })}>
              Still on it
            </button>
            <button type="button" className="btn-secondary btn-sm" onClick={() => setStatus('done')}>
              Done
            </button>
            <button type="button" className="btn-secondary btn-sm" onClick={() => setStatus('wont_do')}>
              Won’t do
            </button>
          </span>
        </div>
      )}
      {closingAnyway && (
        <div className="status warn task-ask" role="status">
          <span className="grow">
            {t.subOpen === 1 ? '1 sub-task is' : `${t.subOpen} sub-tasks are`} still open. Close it anyway? {t.subOpen === 1 ? 'It stays' : 'They stay'} open.
          </span>
          <button type="button" className="btn-secondary btn-sm" onClick={() => setStatus(closingAnyway, true)}>
            Close it anyway
          </button>
          <button type="button" className="btn-ghost btn-sm" onClick={() => setClosingAnyway(null)}>
            Cancel
          </button>
        </div>
      )}
      {hidden && <div className="hint m-0 task-hidden">Not in the list as it is shown now (its status or topic is filtered out); it stays open here until you leave it.</div>}
      <div className="task-fields">
        <label htmlFor="task-status">Status</label>
        <select id="task-status" value={t.status} onChange={(e) => setStatus(e.target.value as Status)}>
          {STATUSES.map((s) => (
            <option key={s.id} value={s.id}>
              {s.label}
            </option>
          ))}
        </select>
        <label htmlFor="task-priority">Priority</label>
        <select id="task-priority" value={t.priority} onChange={(e) => void save({ priority: Number(e.target.value) })}>
          {PRIORITIES.map((p, i) => (
            <option key={p} value={i}>
              {p}
            </option>
          ))}
        </select>
        <label htmlFor="task-topic">Topic</label>
        {t.parent ? (
          <span className="task-field-note" id="task-topic">
            {t.topic ?? 'No topic'} <span className="faint">(its task&apos;s)</span>
          </span>
        ) : (
          <input id="task-topic" list="task-topics" placeholder="No topic" {...topic} onKeyDown={(e) => e.key === 'Enter' && (e.target as HTMLInputElement).blur()} />
        )}
        <datalist id="task-topics">
          {topics.map((p) => (
            <option key={p.name} value={p.name} />
          ))}
        </datalist>
        <label htmlFor="task-due">Due</label>
        <span className="task-due-field">
          <DateField id="task-due" value={t.due ?? null} onSave={(v) => void save({ due: v })} />
          {t.due && (
            <button type="button" className="btn-ghost btn-sm" aria-label="Clear the due date" onClick={() => void save({ due: null })}>
              ×
            </button>
          )}
        </span>
        <label htmlFor="task-parent">Part of</label>
        {t.subTotal > 0 ? (
          <span className="task-field-note task-wide" id="task-parent" title="A task with sub-tasks is not one (topic, task, sub-task: no deeper)">
            <span className="faint">Nothing: it has sub-tasks</span>
          </span>
        ) : (
          <select
            id="task-parent"
            className="task-wide"
            value={t.parent ?? ''}
            onFocus={() => setChoosingParent(true)}
            onMouseDown={() => setChoosingParent(true)}
            onChange={(e) => void save({ parent: e.target.value })}
          >
            <option value="">Nothing: a task of its own</option>
            {t.parent && !candidates.some((x) => x.ref === t.parent) && <option value={t.parent}>{parent ? `${parent.ref} ${parent.title}` : t.parent}</option>}
            {candidates.map((x) => (
              <option key={x.id} value={x.ref}>
                {x.ref} {x.title}
                {x.topic ? ` (${x.topic})` : ''}
              </option>
            ))}
          </select>
        )}
        <label htmlFor="task-tags">Tags</label>
        <TagsInput id="task-tags" tags={t.tags} onChange={(tags) => void save({ tags })} />
        <span className="task-fields-label">AI</span>
        <label className="check m-0" title="Off: a change the assistant wants waits in the inbox for you">
          <input type="checkbox" checked={t.aiMayEdit} onChange={(e) => void save({ aiMayEdit: e.target.checked })} />
          The AI assistant may change it
        </label>
      </div>
      {t.status === 'blocked' && (
        <>
          <label htmlFor="task-blocked">Blocked by</label>
          <MarkdownField id="task-blocked" label="Blocked by" value={t.blockedReason} save={(v) => save({ blockedReason: v })} rows={2} placeholder="What it waits for" />
        </>
      )}
      <div className="handoff-head">
        <label htmlFor="task-handoff" className="m-0">
          Where it stands
        </label>
        {t.handoffAt && (
          <span className="faint">
            handoff by {byWord(t.handoffBy ?? '')} {when(t.handoffAt)}
          </span>
        )}
      </div>
      <MarkdownField
        id="task-handoff"
        label="Where it stands"
        value={t.handoff}
        save={(v) => save({ handoff: v })}
        rows={5}
        placeholder={'What is done, the next step (Next: …), files, branch: written as the work goes, so any session can pick it up'}
      />
      {t.handoffLines > 0 && <HandoffLog t={t} onError={setError} />}
      <label htmlFor="task-details">Details</label>
      <MarkdownField id="task-details" label="Details" value={t.details} save={(v) => save({ details: v })} rows={5} placeholder="Context, and what done looks like" />

      {!t.parent && (
        <>
          <div className="task-section-head">
            Sub-tasks{' '}
            {t.subTotal > 0 && (
              <span className="faint">
                {t.subTotal - t.subOpen}/{t.subTotal}
              </span>
            )}
          </div>
          {(subs.value ?? []).length > 0 && (
            <ul className="task-subs-list">
              {[...(subs.value ?? [])].sort(byRef).map((s) => (
                <li key={s.id} className={closed(s.status) ? 'task-closed' : ''}>
                  <input
                    type="checkbox"
                    checked={s.status === 'done'}
                    aria-label={`${s.status === 'done' ? 'Open again' : 'Mark done'}: ${s.title}`}
                    onChange={() => void call('PATCH', `/tasks/${s.id}`, { status: s.status === 'done' ? 'open' : 'done' }).catch((e) => setError((e as Error).message))}
                  />
                  <button type="button" className="task-sub-open" onClick={() => onOpen(s.id)}>
                    <span className="ref-no">{s.ref}</span>
                    <span className={s.status === 'done' ? 'step-done' : ''}>{s.title}</span>
                  </button>
                  {s.status !== 'open' && s.status !== 'done' && <span className={`task-status s-${s.status}`}>{STATUSES.find((x) => x.id === s.status)?.label}</span>}
                </li>
              ))}
            </ul>
          )}
          <form
            className="tasks-new"
            onSubmit={(e) => {
              e.preventDefault();
              void addSub();
            }}
          >
            <input aria-label="New sub-task" placeholder="Add a sub-task (a part with its own status)…" value={newSub} onChange={(e) => setNewSub(e.target.value)} />
            <button className="btn-secondary btn-sm" disabled={!newSub.trim()}>
              Add
            </button>
          </form>
        </>
      )}

      <div className="task-section-head">
        Steps{' '}
        {t.steps.length > 0 && (
          <span className="faint">
            {t.steps.filter((s) => s.done).length}/{t.steps.length}
          </span>
        )}
      </div>
      <ul className="task-steps">
        {t.steps.map((s, i) => (
          <li key={s.id}>
            <input type="checkbox" checked={s.done} aria-label={`${s.done ? 'Not done' : 'Done'}: ${s.text}`} onChange={() => setSteps(t.steps.map((x) => (x.id === s.id ? { ...x, done: !x.done } : x)))} />
            <span className={s.done ? 'step-done' : ''}>{s.text}</span>
            <span className="grow" />
            <button type="button" className="btn-ghost btn-sm" aria-label={`Move up: ${s.text}`} disabled={i === 0} onClick={() => setSteps(swap(t.steps, i, i - 1))}>
              ↑
            </button>
            <button type="button" className="btn-ghost btn-sm" aria-label={`Move down: ${s.text}`} disabled={i === t.steps.length - 1} onClick={() => setSteps(swap(t.steps, i, i + 1))}>
              ↓
            </button>
            <button type="button" className="btn-ghost btn-sm" aria-label={`Remove: ${s.text}`} onClick={() => setSteps(t.steps.filter((x) => x.id !== s.id))}>
              ×
            </button>
          </li>
        ))}
      </ul>
      <form
        className="tasks-new"
        onSubmit={(e) => {
          e.preventDefault();
          if (!newStep.trim()) return;
          // its own id until the server gives one: two added at once stay two
          setSteps([...t.steps, { id: `new-${crypto.randomUUID()}`, text: newStep.trim(), done: false }]);
          setNewStep('');
        }}
      >
        <input aria-label="New step" placeholder="Add a step…" value={newStep} onChange={(e) => setNewStep(e.target.value)} />
        <button className="btn-secondary btn-sm" disabled={!newStep.trim()}>
          Add
        </button>
      </form>

      <div className="task-section-head">Links</div>
      <LinksEditor links={t.links} onChange={setLinks} />

      <label htmlFor="task-resolution" className={closed(t.status) && !t.resolution ? 'text-warn' : ''}>
        How it was solved{t.status === 'wont_do' ? ' (or why not)' : ''}
        {t.resolutionBy && t.resolution && <span className="faint"> · by {byWord(t.resolutionBy)}</span>}
      </label>
      <MarkdownField id="task-resolution" label="How it was solved" inputRef={resolutionRef} value={t.resolution} save={(v) => save({ resolution: v })} rows={3} placeholder={closed(t.status) ? 'What fixed it, or why it will not be done' : 'Filled in when it is closed'} />

      <div className="task-meta faint">
        Added by {byWord(t.createdBy)} {when(t.createdAt)} · changed {when(t.updatedAt)}
        {t.closedAt && (
          <>
            {' '}
            · closed by {byWord(t.closedBy)} {when(t.closedAt)}
          </>
        )}
      </div>

      <details
        className="task-history"
        onToggle={(e) => {
          if ((e.target as HTMLDetailsElement).open && !history) void loadHistory();
        }}
      >
        <summary>History</summary>
        <div className="hint">What changed and who changed it. Only you see it: the assistant never reads it.</div>
        {history === null ? (
          <div className="hint">Reading…</div>
        ) : history.length === 0 ? (
          <div className="hint">No history kept.</div>
        ) : (
          <>
            <ul className="task-history-list">
              {history.map((h) => (
                <li key={h.id}>
                  <span className="faint mono">{when(h.at)}</span>
                  <span>
                    <b>{byWord(h.by)}</b> {h.field === 'created' ? 'added it' : <>changed {h.field}</>}
                    {h.field !== 'created' && h.after != null && h.field !== 'details' && h.field !== 'steps' && h.field !== 'resolution' && <span className="faint"> → {h.after.slice(0, 80)}</span>}
                  </span>
                  <button
                    type="button"
                    className="btn-ghost btn-sm"
                    aria-label="Delete this entry"
                    onClick={async () => {
                      await call('DELETE', `/tasks/${t.id}/history?entry=${h.id}`).catch((e) => setError((e as Error).message));
                      void loadHistory();
                    }}
                  >
                    ×
                  </button>
                </li>
              ))}
            </ul>
            <button
              type="button"
              className={`btn-ghost btn-sm btn-danger ${clearHistory.showsArmed('h') ? 'btn-on' : ''}`}
              onBlur={clearHistory.disarm}
              onClick={async () => {
                if (!clearHistory.isArmed('h')) return clearHistory.arm('h');
                await call('DELETE', `/tasks/${t.id}/history`).catch((e) => setError((e as Error).message));
                void loadHistory();
              }}
            >
              {clearHistory.showsArmed('h') ? confirmLabel(`delete all ${history.length} entries`) : 'Delete all history'}
            </button>
          </>
        )}
      </details>
    </div>
  );
}

/** What a line Conduit noted says it is. */
const HANDOFF_KINDS: Record<HandoffLine['kind'], { label: string; tone: string } | undefined> = {
  note: undefined,
  interrupted: { label: 'Cut off', tone: 'warn' },
  compact: { label: 'Compacted', tone: '' },
  cleared: { label: 'Cleared', tone: '' },
  ended: { label: 'Ended', tone: '' },
};

/** A task's handoff log under its handoff: the lines writers added (each session its own, none
 *  overwriting another's) and those Conduit noted when a session was cut off, compacted or
 *  ended. The latest few, and all of them on asking. */
function HandoffLog({ t, onError }: { t: Task; onError: (e: string) => void }) {
  const [all, setAll] = useState<HandoffLine[] | null>(null);
  // a new line (a session wrote one, or was cut off): the whole list is read again when shown
  useEffect(() => setAll(null), [t.id, t.handoffLines, t.handoffLog[0]?.id]);
  const lines = all ?? t.handoffLog;
  const more = t.handoffLines - lines.length;
  return (
    <div className="handoff-log">
      <ul className="handoff-log-list" aria-label="Handoff log">
        {lines.map((l) => {
          const kind = HANDOFF_KINDS[l.kind];
          return (
            <li key={l.id}>
              <span className="faint mono" title={new Date(l.at).toLocaleString()}>
                {when(l.at)}
              </span>
              <span>
                {kind && <span className={`pill ${kind.tone} handoff-kind`}>{kind.label}</span>}
                <b>{l.by === 'conduit' ? 'Conduit' : byWord(l.by)}</b>
                {l.who && <span className="faint"> · {l.who}</span>}
                <span className="handoff-text">{l.text}</span>
              </span>
            </li>
          );
        })}
      </ul>
      {more > 0 && (
        <button
          type="button"
          className="btn-ghost btn-sm"
          onClick={() =>
            void call<HandoffLine[]>('GET', `/tasks/${t.id}/handoffs`)
              .then(setAll)
              .catch((e) => onError((e as Error).message))
          }
        >
          Show all {t.handoffLines} lines
        </button>
      )}
    </div>
  );
}

function swap<T>(xs: T[], a: number, b: number): T[] {
  const out = xs.slice();
  [out[a], out[b]] = [out[b], out[a]];
  return out;
}

function when(iso: string): string {
  const d = new Date(iso);
  const today = new Date();
  return d.toDateString() === today.toDateString()
    ? d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
    : d.toLocaleDateString([], { month: 'short', day: 'numeric', year: d.getFullYear() === today.getFullYear() ? undefined : 'numeric' });
}

function TagsInput({ id, tags, onChange }: { id: string; tags: string[]; onChange: (tags: string[]) => void }) {
  const [text, setText] = useState('');
  const add = () => {
    const more = text
      .split(/[\s,]+/)
      .map((x) => x.trim().replace(/^#/, '').toLowerCase())
      .filter(Boolean);
    if (more.length) onChange([...new Set([...tags, ...more])]);
    setText('');
  };
  return (
    <span className="tags-input">
      {tags.map((g) => (
        <span key={g} className="task-tag">
          #{g}
          <button type="button" className="chip-x" aria-label={`Remove the tag ${g}`} onClick={() => onChange(tags.filter((x) => x !== g))}>
            ×
          </button>
        </span>
      ))}
      <input
        id={id}
        placeholder={tags.length ? '' : 'Add tags…'}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onBlur={add}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ',') {
            e.preventDefault();
            add();
          } else if (e.key === 'Backspace' && !text && tags.length) onChange(tags.slice(0, -1));
        }}
      />
    </span>
  );
}

function LinksEditor({ links, onChange }: { links: Link[]; onChange: (links: Link[]) => void }) {
  const [kind, setKind] = useState('url');
  const [ref, setRef] = useState('');
  const [label, setLabel] = useState('');
  const open = (l: Link) => {
    if (l.kind === 'url') return;
    goTo(l.kind);
  };
  return (
    <>
      {links.length > 0 && (
        <ul className="task-links">
          {links.map((l) => (
            <li key={l.id}>
              <span className="badge">{LINK_KINDS.find((k) => k.id === l.kind)?.label ?? l.kind}</span>
              {l.kind === 'url' ? (
                <span className="mono cell-wrap">{l.label || l.ref}</span>
              ) : (
                <button type="button" className="pod-toggle" title={`Open the ${l.kind} panel`} onClick={() => open(l)}>
                  {l.label || l.ref}
                </button>
              )}
              {l.label && l.kind === 'url' && <span className="faint mono cell-wrap">{l.ref}</span>}
              <span className="grow" />
              <button type="button" className="btn-ghost btn-sm" aria-label={`Remove the link ${l.label || l.ref}`} onClick={() => onChange(links.filter((x) => x.id !== l.id))}>
                ×
              </button>
            </li>
          ))}
        </ul>
      )}
      <form
        className="task-link-new"
        onSubmit={(e) => {
          e.preventDefault();
          if (!ref.trim()) return;
          onChange([...links, { id: `new-${crypto.randomUUID()}`, kind, ref: ref.trim(), label: label.trim() }]);
          setRef('');
          setLabel('');
        }}
      >
        <select aria-label="Link to" value={kind} onChange={(e) => setKind(e.target.value)}>
          {LINK_KINDS.map((k) => (
            <option key={k.id} value={k.id}>
              {k.label}
            </option>
          ))}
        </select>
        <input aria-label="Link target" placeholder={kind === 'url' ? 'https://…' : 'Its saved name'} value={ref} onChange={(e) => setRef(e.target.value)} />
        <input aria-label="Link label" placeholder="Label (optional)" value={label} onChange={(e) => setLabel(e.target.value)} />
        <button className="btn-secondary btn-sm" disabled={!ref.trim()}>
          Add
        </button>
      </form>
    </>
  );
}

/** Tasks in the order they were added: T2 before T10. */
const byRef = (a: Task, b: Task) => Number(a.ref.slice(1)) - Number(b.ref.slice(1));

