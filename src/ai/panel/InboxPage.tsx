import { useEffect, useMemo, useRef, useState } from 'react';
import { goTo } from '../../lib/nav';
import { NOTE_KINDS, PRIORITIES, REVIEW_KINDS, STATUSES, byWord, call, clientName, openAiPage, when, type InboxItem } from './api';
import { PageTitle, Blank, ErrorLine, Markdown, Prose, RefChip, useLoad, useResetWhenGone } from './ui';

/** What the user is asked: questions from the assistant, proposals for changes it may not make
 *  itself, and fields it asked the user to fill. Many are gone through by topic, by search and
 *  together; j/k move, x picks, a approves (or answers as recommended), r rejects, / finds. */
export default function InboxPage() {
  const [show, setShow] = useState<'open' | 'handled'>('open');
  const [many, setMany] = useState<string | null>(null);
  // proposals come with what they would change as it is now: a change to a task or a note
  // reloads the list, once for all of them
  const { value, error, reload, setError } = useLoad(() => call<InboxItem[]>('GET', `/inbox?show=${show}`), ['inbox', 'tasks', 'notes'], [show]);
  const items = value ?? [];
  // the item being decided: its buttons wait, so a second click does not send it again
  const [busy, setBusy] = useState<string | null>(null);
  const [q, setQ] = useState('');
  const [kind, setKind] = useState<'' | InboxItem['kind']>('');
  const [topic, setTopic] = useState<string>('');
  const topicOf = (it: InboxItem) => it.from?.topic ?? '';
  const topics = useMemo(() => [...new Set(items.map(topicOf))].sort((a, b) => (a === '' ? 1 : b === '' ? -1 : a.localeCompare(b))), [items]);
  useResetWhenGone(topic, value ? topics.map((t) => t || '(none)') : null, () => setTopic(''));
  const words = q.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const shown = items.filter(
    (it) =>
      (!kind || it.kind === kind) &&
      (!topic || topicOf(it) === (topic === '(none)' ? '' : topic)) &&
      words.every((w) => `${it.title} ${it.body?.question ?? ''} ${it.body?.why ?? ''}`.toLowerCase().includes(w)),
  );
  // by topic, the one without last; within one, as the server orders them (blocking first)
  const groups = useMemo(() => {
    const by = new Map<string, InboxItem[]>();
    for (const it of shown) by.set(topicOf(it), [...(by.get(topicOf(it)) ?? []), it]);
    return [...by.entries()].sort(([a], [b]) => (a === '' ? 1 : b === '' ? -1 : a.localeCompare(b)));
  }, [shown]);
  const flat = groups.flatMap(([, its]) => its);
  const open = show === 'open' ? flat.filter((it) => it.status === 'open') : [];
  // picked to decide together (many knowledge notes, many task changes)
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [why, setWhy] = useState('');
  const chosen = open.filter((it) => picked.has(it.id));
  const pick = (id: string, on: boolean) =>
    setPicked((s) => {
      const n = new Set(s);
      if (on) n.add(id);
      else n.delete(id);
      return n;
    });
  const decideMany = async (action: 'approve' | 'reject' | 'dismiss' | 'recommended', its: InboxItem[]) => {
    setBusy('many');
    try {
      const r = await call<{ done: number; items: { id: string; ok: boolean; error?: string }[] }>('POST', '/inbox/batch', { ids: its.map((x) => x.id), action, why });
      const failed = r.items.filter((x) => !x.ok);
      const did = { approve: 'Approved', reject: 'Rejected', dismiss: 'Dismissed', recommended: 'Answered' }[action];
      setMany(`${did} ${r.done} of ${its.length}${failed.length ? `; ${failed.length} not: ${failed[0].error}` : ''}`);
      setPicked(new Set(failed.map((x) => x.id)));
      setWhy('');
      await reload();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(null);
    }
  };
  const act = (id: string) => async (fn: () => Promise<unknown>) => {
    setBusy(id);
    try {
      await fn();
      await reload();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(null);
    }
  };
  // the keyboard: the item in focus, moved with j/k
  const [at, setAt] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  const search = useRef<HTMLInputElement>(null);
  // a new search, kind or topic starts again from its first item
  useEffect(() => setAt(0), [q, kind, topic, show]);
  const focused = open[Math.min(at, open.length - 1)];
  // brought into view when the keyboard moves to it; a click leaves the page where it is (moving
  // it under the pointer would make the click miss)
  const byKeys = useRef(false);
  // the item in focus shows once the keyboard is used; until then a, r and x act on nothing
  const [keyed, setKeyed] = useState(false);
  useEffect(() => {
    if (!byKeys.current) return;
    byKeys.current = false;
    list.current?.querySelector('.inbox-item.focused')?.scrollIntoView({ block: 'nearest' });
  }, [focused?.id]);
  const onKey = (e: React.KeyboardEvent) => {
    const t = e.target as HTMLElement;
    if (t.closest('input, textarea, select, [contenteditable]') || e.metaKey || e.ctrlKey || e.altKey) return;
    const press = (name: RegExp) =>
      [...(list.current?.querySelectorAll<HTMLButtonElement>('.inbox-item.focused button') ?? [])].find((b) => name.test(b.textContent ?? '') && !b.disabled)?.click();
    const move = (d: number) => {
      byKeys.current = true;
      // the first press shows where it is; the next ones move
      if (!keyed) setKeyed(true);
      else setAt((i) => Math.max(0, Math.min(i + d, open.length - 1)));
    };
    if (e.key === 'j') move(1);
    else if (e.key === 'k') move(-1);
    else if (['x', 'a', 'r'].includes(e.key) && !keyed) setKeyed(true);
    else if (e.key === 'x' && focused) pick(focused.id, !picked.has(focused.id));
    else if (e.key === 'a') press(/^(Approve|Keep \d+|Answer|Done)$/);
    else if (e.key === 'r') press(/^(Reject…|Drop it all)$/);
    else if (e.key === '/') search.current?.focus();
    else return;
    e.preventDefault();
  };
  const of = (k: InboxItem['kind']) => chosen.filter((it) => it.kind === k);
  const answerable = of('question').filter((it) => it.body?.recommended != null);
  return (
    <div className="ai-page" tabIndex={-1} onKeyDown={onKey}>
      <div className="ai-page-head">
        <div>
          <PageTitle>Inbox</PageTitle>
          <div className="hint m-0">What the AI assistant asks you, and the changes it may not make without your yes.</div>
        </div>
        <div className="seg seg-sm" role="group" aria-label="Show">
          <button type="button" className={show === 'open' ? 'on' : ''} aria-pressed={show === 'open'} onClick={() => setShow('open')}>
            Waiting
          </button>
          <button type="button" className={show === 'handled' ? 'on' : ''} aria-pressed={show === 'handled'} onClick={() => setShow('handled')}>
            Handled
          </button>
        </div>
      </div>
      <ErrorLine error={error} />
      {items.length > 0 && (
        <div className="inbox-filters">
          <input ref={search} aria-label="Find in the inbox" placeholder="Find in the inbox…  ( / )" value={q} onChange={(e) => setQ(e.target.value)} />
          <select aria-label="Kind" value={kind} onChange={(e) => setKind(e.target.value as typeof kind)}>
            <option value="">Every kind</option>
            <option value="question">Questions</option>
            <option value="proposal">Proposals</option>
            <option value="field">To fill</option>
          </select>
          <select aria-label="Topic" value={topic} onChange={(e) => setTopic(e.target.value)}>
            <option value="">Every topic</option>
            {topics.map((t) => (
              <option key={t || '(none)'} value={t || '(none)'}>
                {t || 'No topic'}
              </option>
            ))}
          </select>
        </div>
      )}
      {open.length > 1 && (
        <div className="inbox-batch" role="group" aria-label="Decide many">
          <label className="check">
            <input
              type="checkbox"
              checked={chosen.length === open.length}
              ref={(el) => {
                if (el) el.indeterminate = chosen.length > 0 && chosen.length < open.length;
              }}
              onChange={(e) => setPicked(e.target.checked ? new Set(open.map((p) => p.id)) : new Set())}
            />
            {chosen.length ? `${chosen.length} of ${open.length}` : `All ${open.length} shown`}
          </label>
          {chosen.length > 0 && (
            <>
              {of('proposal').length > 0 && (
                <>
                  <input className="inbox-batch-why" aria-label="Why (for a reject)" placeholder="Why, for a reject (optional)" value={why} onChange={(e) => setWhy(e.target.value)} />
                  <button className="btn-primary btn-sm" disabled={busy === 'many'} onClick={() => void decideMany('approve', of('proposal'))}>
                    Approve {of('proposal').length}
                  </button>
                  <button className="btn-secondary btn-sm" disabled={busy === 'many'} onClick={() => void decideMany('reject', of('proposal'))}>
                    Reject {of('proposal').length}
                  </button>
                </>
              )}
              {answerable.length > 0 && (
                <button className="btn-secondary btn-sm" disabled={busy === 'many'} title="Each with the option the assistant recommended" onClick={() => void decideMany('recommended', answerable)}>
                  Answer {answerable.length} as recommended
                </button>
              )}
              <button className="btn-ghost btn-sm" disabled={busy === 'many'} title="Take them out of the inbox without an answer" onClick={() => void decideMany('dismiss', chosen)}>
                Dismiss {chosen.length}
              </button>
            </>
          )}
          <span className="hint m-0 inbox-keys">j/k move · x pick · a approve · r reject</span>
        </div>
      )}
      {many && show === 'open' && (
        <div className="hint inbox-batch-done" role="status">
          {many}
        </div>
      )}
      {value && items.length === 0 ? (
        <Blank title={show === 'open' ? 'Nothing waits for you' : 'Nothing handled in the last 30 days'}>
          {show === 'open' ? 'When the assistant asks something, or wants a change it may not make itself, it comes here.' : undefined}
        </Blank>
      ) : value && shown.length === 0 ? (
        <Blank title="Nothing matches">Clear the search, the kind or the topic to see the rest.</Blank>
      ) : (
        <div ref={list}>
          {groups.map(([g, its]) => (
            <section key={g || '(none)'} aria-label={g || 'No topic'}>
              {groups.length > 1 && (
                <div className="tasks-group-head">
                  <span>{g || 'No topic'}</span>
                  <span className="faint">{its.length}</span>
                </div>
              )}
              <ul className="inbox-list">
                {its.map((it) => (
                  <li
                    key={it.id}
                    className={`inbox-item inbox-${it.kind} ${it.blocking && it.status === 'open' ? 'inbox-blocking' : ''} ${keyed && focused?.id === it.id ? 'focused' : ''}`}
                    onMouseDown={() => it.status === 'open' && setAt(open.findIndex((x) => x.id === it.id))}
                    onFocus={() => it.status === 'open' && setAt(open.findIndex((x) => x.id === it.id))}
                  >
                    <div className="inbox-item-head">
                      {open.length > 1 && it.status === 'open' && (
                        <input type="checkbox" aria-label={`Pick “${it.title}”`} checked={picked.has(it.id)} onChange={(e) => pick(it.id, e.target.checked)} />
                      )}
                      <span className="badge">{it.kind === 'question' ? 'Question' : it.kind === 'proposal' ? 'Proposal' : 'To fill'}</span>
                      {it.blocking && it.status === 'open' && <span className="badge badge-bad">waiting on you</span>}
                      <b className="grow inbox-title">{it.title}</b>
                      <span className="faint">{when(it.createdAt)}</span>
                    </div>
                    {(it.from?.client || (it.from?.topic && groups.length === 1)) && (
                      <div className="inbox-from">
                        {it.from?.topic && groups.length === 1 && <span className="chip">{it.from.topic}</span>}
                        {it.from?.client && (
                          <span className="chip chip-faint" title="The session that asked">
                            {[it.from.project, it.from.client && clientName(it.from.client)].filter(Boolean).join(' · ')}
                          </span>
                        )}
                      </div>
                    )}
                    {it.taskId && (
                      <button type="button" className="pod-toggle inbox-link" onClick={() => openAiPage('tasks', it.taskId!)}>
                        Open its task
                      </button>
                    )}
                    {it.status === 'open' ? (
                      <fieldset className="inbox-fieldset" disabled={busy === it.id} aria-busy={busy === it.id}>
                        {it.kind === 'question' ? (
                          <Question it={it} onAnswer={(picked, text) => act(it.id)(() => call('POST', `/inbox/${it.id}/answer`, { picked, text }))} />
                        ) : it.kind === 'proposal' ? (
                          <Proposal
                            it={it}
                            onApprove={(edited) => act(it.id)(() => call('POST', `/inbox/${it.id}/approve`, { edited }))}
                            onReject={(why) => act(it.id)(() => call('POST', `/inbox/${it.id}/reject`, { why }))}
                            onDismiss={() => act(it.id)(() => call('POST', `/inbox/${it.id}/dismiss`))}
                          />
                        ) : (
                          <Fields it={it} onDone={() => act(it.id)(() => call('POST', `/inbox/${it.id}/dismiss`))} />
                        )}
                      </fieldset>
                    ) : (
                      <Handled it={it} />
                    )}
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </div>
      )}
    </div>
  );
}

function Question({ it, onAnswer }: { it: InboxItem; onAnswer: (picked: number[], text: string) => void }) {
  const options: string[] = it.body.options ?? [];
  const multiple = !!it.body.multiple;
  const [picked, setPicked] = useState<number[]>(it.body.recommended != null ? [it.body.recommended] : []);
  const [text, setText] = useState('');
  // several picked are kept in the options' order, as they read, not the order clicked
  const toggle = (i: number) => setPicked((p) => (multiple ? (p.includes(i) ? p.filter((x) => x !== i) : [...p, i].sort((a, b) => a - b)) : [i]));
  return (
    <div className="inbox-body">
      <Prose text={it.body.question ?? ''} />
      {it.body.noteRef && (
        <div className="hint m-0 inbox-kept">
          <span>Kept in Notes with its answer once you give it:</span>
          <button type="button" className="btn-ghost btn-sm" onClick={() => openAiPage('notes', it.body.note)}>
            {it.body.noteRef}
          </button>
        </div>
      )}
      {options.length > 0 && (
        <div className="inbox-options" role={multiple ? 'group' : 'radiogroup'} aria-label="Options">
          {options.map((o, i) => (
            <label key={i} className={`inbox-option ${picked.includes(i) ? 'on' : ''}`}>
              {/* the one picked, clicked again, is unpicked: an answer in words only */}
              <input type={multiple ? 'checkbox' : 'radio'} name={`q-${it.id}`} checked={picked.includes(i)} onChange={() => toggle(i)} onClick={() => !multiple && picked.includes(i) && setPicked([])} />
              <span className="grow">{o}</span>
              {it.body.recommended === i && <span className="badge">recommended</span>}
            </label>
          ))}
        </div>
      )}
      {options.length > 0 && !multiple && picked.length > 0 && <div className="hint m-0">Click the picked one again to answer in words only.</div>}
      <textarea aria-label="Your answer" rows={2} placeholder={options.length ? (picked.length ? 'Anything to add (optional)' : 'Your answer in words, or pick one') : 'Your answer'} value={text} onChange={(e) => setText(e.target.value)} />
      <div className="inbox-actions">
        <button className="btn-primary btn-sm" disabled={!picked.length && !text.trim()} onClick={() => onAnswer(picked, text)}>
          Answer
        </button>
      </div>
    </div>
  );
}

/** Field by field: what it was, what the assistant would make it, and the user's edit. */
const LABELS: Record<string, string> = {
  title: 'Title',
  details: 'Details',
  status: 'Status',
  blockedReason: 'Blocked by',
  topic: 'Topic',
  priority: 'Priority',
  due: 'Due',
  resolution: 'How it was solved',
  aiMayEdit: 'AI may change it',
  tags: 'Tags',
  steps: 'Steps',
  links: 'Links',
  body: 'Text',
  kind: 'Kind',
  hidden: 'Kept from the AI',
  answer: 'Answer',
  standards: 'Standards',
  snoozeUntil: 'Not raised until',
  parent: 'Part of',
  name: 'Name',
  description: 'What it does',
};

/** A field's name as the panel shows it: its label, else its key in words ("blockedReason" →
 *  "Blocked reason"), so every row reads in the same sentence case. */
const labelOf = (k: string) => LABELS[k] ?? (k.replace(/([a-z])([A-Z])/g, '$1 $2').toLowerCase().replace(/^./, (c) => c.toUpperCase()) || k);

/** A value as the panel shows it, on both sides of the diff: a priority's name, a status's,
 *  a kind's, Yes or No, "none" for nothing set. */
function human(k: string, v: unknown, type: string): string {
  if (k === 'priority' && v != null && v !== '') return PRIORITIES[Number(v)] ?? shown(v);
  if (k === 'status' && typeof v === 'string') return STATUSES.find((x) => x.id === v)?.label ?? v;
  if (k === 'kind' && type.startsWith('note.') && typeof v === 'string') return NOTE_KINDS.find((x) => x.id === v)?.label ?? v;
  if (typeof v === 'boolean') return v ? 'Yes' : 'No';
  const text = shown(v);
  return text === '' ? 'none' : text;
}

/** The fields written at length (in Markdown): shown formatted. */
const LONG = ['details', 'body', 'resolution', 'answer', 'blockedReason', 'standards'];

function shown(v: unknown): string {
  if (v == null) return '';
  if (Array.isArray(v))
    return v
      .map((x: any) => {
        if (typeof x !== 'object' || x === null) return String(x);
        if ('text' in x) return `${x.done ? '☑' : '☐'} ${x.text}`;
        if ('ref' in x) return x.label ? `${x.label} (${x.ref})` : x.ref;
        return JSON.stringify(x);
      })
      .join('\n');
  return String(v);
}

/** The same, compared as the panel shows it (a step's id and order of keys aside). */
const same = (a: unknown, b: unknown) => shown(a) === shown(b);

function Proposal({ it, onApprove, onReject, onDismiss }: { it: InboxItem; onApprove: (edited?: unknown) => void; onReject: (why: string) => void; onDismiss: () => void }) {
  const type: string = it.body.type ?? '';
  const change: Record<string, unknown> = it.body.change ?? it.body.draft ?? {};
  const proposedOver: Record<string, unknown> = it.body.before ?? {};
  // what it is now: the task or note may have changed since the assistant proposed this
  const now = it.now;
  const gone = it.gone;
  const before: Record<string, unknown> = now ?? proposedOver;
  const drifted = !!now && Object.keys(change).some((k) => !same(now[k], proposedOver[k]));
  const [edit, setEdit] = useState<Record<string, string>>({});
  const [editing, setEditing] = useState(false);
  const [why, setWhy] = useState('');
  const [rejecting, setRejecting] = useState(false);
  // the kinds of what was memory before it became Notes, as Notes keeps them
  const asNow = (k: string) => (k === 'fact' || k === 'reference' ? 'knowledge' : k === 'decision' ? 'note' : k);
  const [review, setReview] = useState<any[]>(() => (it.body.items ?? []).map((x: any) => ({ ...x, kind: asNow(x.kind), keep: true })));
  // notes asked to be deleted: the user may leave some out (they stay)
  const delNotes: any[] = it.body.notes ?? [];
  const [leave, setLeave] = useState<Set<string>>(new Set());
  const goes = delNotes.filter((x) => !leave.has(x.note));

  const approve = () => {
    if (type === 'note.delete') return onApprove(leave.size ? { notes: goes.map((x) => x.note) } : undefined);
    if (type === 'session.review') return onApprove({ items: review.filter((x) => x.keep).map(({ keep: _k, ...x }) => x) });
    if (!editing || !Object.keys(edit).length) return onApprove(undefined);
    // the edited text fields over the proposed change; other fields as proposed
    const merged: Record<string, unknown> = { ...change };
    // a date cleared is no date (null), not an empty one
    for (const [k, v] of Object.entries(edit)) merged[k] = k === 'tags' ? v.split(/[\s,]+/).filter(Boolean) : k === 'priority' ? Number(v) : k === 'due' && !v.trim() ? null : v;
    onApprove(merged);
  };
  const rows: [string, unknown][] = Object.entries(change);
  const editable = ['title', 'details', 'resolution', 'blockedReason', 'body', 'topic', 'tags', 'due', 'kind', 'priority'];
  const field = (k: string, v: unknown) => {
    const label = `${labelOf(k)}, as you would have it`;
    const set = (x: string) => setEdit((e) => ({ ...e, [k]: x }));
    if (k === 'kind' && type.startsWith('note.'))
      return (
        <select aria-label={label} value={edit.kind ?? shown(v)} onChange={(e) => set(e.target.value)}>
          {NOTE_KINDS.filter((x) => x.id !== 'question').map((x) => (
            <option key={x.id} value={x.id}>
              {x.label}
            </option>
          ))}
        </select>
      );
    if (k === 'priority')
      return (
        <select aria-label={label} value={edit.priority ?? String(v ?? 0)} onChange={(e) => set(e.target.value)}>
          {PRIORITIES.map((p, i) => (
            <option key={p} value={i}>
              {p}
            </option>
          ))}
        </select>
      );
    if (k === 'due') return <input type="date" aria-label={label} value={edit[k] ?? shown(v)} onChange={(e) => set(e.target.value)} />;
    return <textarea aria-label={label} rows={k === 'details' || k === 'body' || k === 'resolution' ? 3 : 1} value={edit[k] ?? shown(v)} onChange={(e) => set(e.target.value)} />;
  };

  const creates = type.endsWith('.create');
  return (
    <div className="inbox-body">
      {gone && <div className="inbox-note bad" role="status">It is gone: deleted since the assistant proposed this. Reject or dismiss it.</div>}
      {drifted && <div className="inbox-note warn" role="status">Changed since the assistant proposed this. Now shows it as it is; approving sets what is proposed over it.</div>}
      {type === 'note.delete' ? (
        <NoteDeletes notes={delNotes} now={Array.isArray(it.now) ? it.now : []} leave={leave} onLeave={(id, left) => setLeave((l) => {
          const n = new Set(l);
          if (left) n.add(id);
          else n.delete(id);
          return n;
        })} />
      ) : type.endsWith('.delete') ? (
        <div className="inbox-delete">
          <b>{before.title as string}</b> would be deleted. {before.details || before.body ? <Prose className="faint" text={String(before.details ?? before.body)} /> : null}
        </div>
      ) : type === 'session.review' ? (
        <ul className="review-list">
          {review.map((x, i) => (
            <li key={i} className={x.keep ? '' : 'review-dropped'}>
              <label className="check m-0">
                <input type="checkbox" checked={x.keep} onChange={(e) => setReview((r) => r.map((y, j) => (j === i ? { ...y, keep: e.target.checked } : y)))} />
                <span className="badge">{x.part === 'learned' ? 'Learned' : x.part === 'mistake' ? 'Mistake' : 'Better next time'}</span>
              </label>
              <select aria-label="Keep as" value={x.kind} onChange={(e) => setReview((r) => r.map((y, j) => (j === i ? { ...y, kind: e.target.value } : y)))}>
                {REVIEW_KINDS.map((k) => (
                  <option key={k.id} value={k.id}>
                    {k.label}
                  </option>
                ))}
                {it.body.agent && <option value="standard">{`${it.body.agent}'s standard`}</option>}
              </select>
              <input aria-label="Title" value={x.title} onChange={(e) => setReview((r) => r.map((y, j) => (j === i ? { ...y, title: e.target.value } : y)))} />
              {x.body && <Prose className="faint review-body" text={x.body} />}
            </li>
          ))}
        </ul>
      ) : (
        <table className="diff-table">
          <thead>
            <tr>
              <th>Field</th>
              {!creates && <th>Now</th>}
              <th>{creates ? 'New' : 'Proposed'}</th>
            </tr>
          </thead>
          <tbody>
            {rows
              .map(([k, v]) => (
                <tr key={k}>
                  <td>{labelOf(k)}</td>
                  {!creates && <td className="diff-before">{LONG.includes(k) && shown(before[k]) ? <Markdown text={shown(before[k])} /> : <span className={shown(before[k]) === '' ? 'faint' : ''}>{human(k, before[k], type)}</span>}</td>}
                  <td className="diff-after">{editing && editable.includes(k) ? field(k, v) : LONG.includes(k) && shown(v) ? <Markdown text={shown(v)} /> : <span className={shown(v) === '' ? 'faint' : ''}>{human(k, v, type)}</span>}</td>
                </tr>
              ))}
          </tbody>
        </table>
      )}
      {rejecting && <textarea aria-label="Why not (the assistant reads it)" rows={2} placeholder="Why not (the assistant reads it; optional)" value={why} onChange={(e) => setWhy(e.target.value)} />}
      <div className="inbox-actions">
        {gone ? (
          <button className="btn-secondary btn-sm" onClick={onDismiss}>
            Dismiss
          </button>
        ) : (
          <button className="btn-primary btn-sm" disabled={(type === 'session.review' && !review.some((x) => x.keep)) || (type === 'note.delete' && !goes.length)} onClick={approve}>
            {type === 'session.review'
              ? `Keep ${review.filter((x) => x.keep).length}`
              : type === 'note.delete'
                ? `Delete ${goes.length === 1 ? '1 note' : `${goes.length} notes`}`
                : editing
                  ? 'Approve as edited'
                  : 'Approve'}
          </button>
        )}
        {!gone && !type.endsWith('.delete') && type !== 'session.review' && !editing && (
          <button className="btn-secondary btn-sm" onClick={() => setEditing(true)}>
            Edit, then approve
          </button>
        )}
        {rejecting ? (
          <button className="btn-secondary btn-sm btn-danger" onClick={() => onReject(why)}>
            Reject
          </button>
        ) : (
          <button className="btn-ghost btn-sm" onClick={() => setRejecting(true)}>
            {type === 'session.review' ? 'Drop it all' : 'Reject…'}
          </button>
        )}
      </div>
    </div>
  );
}

/** Notes the assistant asks to delete, each with its reason; knowledge and lessons show their
 *  whole text (what took longest to learn), the others theirs folded. Unticked, one stays. */
function NoteDeletes({ notes, now, leave, onLeave }: { notes: any[]; now: unknown[]; leave: Set<string>; onLeave: (id: string, left: boolean) => void }) {
  const kindOf = (k: string) => NOTE_KINDS.find((x) => x.id === k)?.one ?? 'note';
  return (
    <>
      <div className="hint m-0">Ticked notes go to the recycle bin, where you can restore them for 30 days. Untick any you want to keep.</div>
      <ul className="del-list">
        {notes.map((x, i) => {
          const gone = now.length > i && now[i] == null;
          const left = leave.has(x.note);
          const whole = x.kind === 'knowledge' || x.kind === 'lesson';
          const text = [String(x.body ?? '').trim(), x.answer ? `**Answer:** ${x.answer}` : ''].filter(Boolean).join('\n\n');
          return (
            <li key={x.note} className={`del-item ${left ? 'del-left' : ''} ${gone ? 'del-gone' : ''}`}>
              <input type="checkbox" aria-label={`Delete ${x.ref}`} checked={!left && !gone} disabled={gone} onChange={(e) => onLeave(x.note, !e.target.checked)} />
              <div className="del-main">
                <div className="del-head">
                  <span className="badge">{kindOf(x.kind).replace(/^./, (c: string) => c.toUpperCase())}</span>
                  <RefChip short={x.ref} />
                  <b>{x.title}</b>
                  {x.kind === 'lesson' && x.recurrences > 1 && <span className="text-warn">×{x.recurrences}</span>}
                  {x.topic && <span className="chip">{x.topic}</span>}
                </div>
                <div className="del-reason">
                  {x.reason === 'duplicate' ? `Duplicate of ${x.of}` : x.reason === 'merged' ? `Merged into ${x.of}` : x.reason === 'stale' ? 'Stale: no longer holds' : 'Answered'}
                  {x.ofTitle ? ` (“${x.ofTitle}”)` : ''}
                  {x.why ? ` — ${x.why}` : ''}
                </div>
                {gone && <div className="faint">Gone already: deleted since it was proposed.</div>}
                {text && !gone && (whole ? (
                  <div className="del-text">
                    <Markdown text={text} />
                  </div>
                ) : (
                  <details className="bin-text">
                    <summary>Text</summary>
                    <Markdown text={text} />
                  </details>
                ))}
              </div>
            </li>
          );
        })}
      </ul>
    </>
  );
}

function Fields({ it, onDone }: { it: InboxItem; onDone: () => void }) {
  const fields: { field: string; note: string }[] = it.body.fields ?? [];
  return (
    <div className="inbox-body">
      <ul className="inbox-fields">
        {fields.map((f) => (
          <li key={f.field}>
            <b>{f.field}</b> <span className="faint">{f.note}</span>
          </li>
        ))}
      </ul>
      <div className="inbox-actions">
        <button className="btn-primary btn-sm" onClick={() => goTo(String(it.body.panel ?? ''))}>
          Go to {it.body.panel}
        </button>
        <button className="btn-ghost btn-sm" onClick={onDone}>
          Done
        </button>
      </div>
    </div>
  );
}

function Handled({ it }: { it: InboxItem }) {
  const a = it.answer ?? {};
  const said =
    it.status === 'answered'
      ? [...(a.picked ?? []), a.text].filter(Boolean).join(' · ') || 'Done'
      : it.status === 'approved'
        ? `Approved${a.edited ? ', as you edited it' : ''}`
        : it.status === 'rejected'
          ? `Rejected${a.why ? `: ${a.why}` : ''}`
          : a.withdrawn
            ? `Withdrawn by the assistant${a.why ? `: ${a.why}` : ''}`
            : 'Dismissed';
  return (
    <div className="inbox-body faint">
      {said} · {when(it.handledAt)} {it.sessionId && <>· asked by {byWord('assistant')}</>}
    </div>
  );
}
