import { useEffect, useState } from 'react';
import { confirmLabel, useArmedConfirm } from '../../hooks/useArmedConfirm';
import { NOTE_KINDS, byWord, call, openAiPage, when, type Meaning, type NearNote, type Note, type NoteKind, type Topic } from './api';
import { TopicTools } from './TopicTools';
import { Blank, ByMark, ErrorLine, MarkdownField, RefChip, useDraft, useLoad, useResetWhenGone, useSaver } from './ui';

const SORTS = [
  { id: 'newest', label: 'Newest first' },
  { id: 'oldest', label: 'Oldest first' },
  { id: 'changed', label: 'Last changed' },
  { id: 'title', label: 'A to Z' },
] as const;
const LS = 'conduit.notes.view.v1';

interface View {
  kind: NoteKind;
  topic: string;
  sort: string;
}

function keptView(): View {
  try {
    const v = JSON.parse(localStorage.getItem(LS) ?? 'null');
    if (v && NOTE_KINDS.some((k) => k.id === v.kind)) return { kind: v.kind, topic: String(v.topic ?? ''), sort: String(v.sort ?? 'newest') };
  } catch {
    /* none kept */
  }
  return { kind: 'knowledge', topic: '', sort: 'newest' };
}

/** Open Notes on a topic's notes, in the first tab that holds some (from a page where the topic
 *  has none of its own: Tasks, for a topic with no tasks). */
export async function openNotesOf(topic: string) {
  let kind: NoteKind = 'knowledge';
  try {
    const of = await call<Note[]>('GET', `/notes?topic=${encodeURIComponent(topic)}&limit=5000`);
    kind = NOTE_KINDS.find((k) => of.some((n) => n.kind === k.id))?.id ?? kind;
  } catch {
    /* the knowledge tab, then */
  }
  try {
    localStorage.setItem(LS, JSON.stringify({ ...keptView(), kind, topic }));
  } catch {
    /* opens as it was */
  }
  openAiPage('notes');
}

/** Notes: knowledge, lessons, questions and notes, each a tab; a topic is a label on any of them.
 *  None is given to the assistant every session: it is told how many there are, and the few
 *  that bear on what it starts. What it learns waits in the inbox for the user's yes. */
export default function NotesPage({ focus = null }: { focus?: string | null }) {
  const [view, setView] = useState<View>(keptView);
  const keep = (v: View) => {
    setView(v);
    try {
      localStorage.setItem(LS, JSON.stringify(v));
    } catch {
      /* kept for this visit only */
    }
  };
  const [q, setQ] = useState('');
  const [selected, setSelected] = useState<string | null>(focus);
  const qs = new URLSearchParams({ kind: view.kind, topic: view.topic, sort: view.sort, q: q.trim() });
  const { value, error, reload, setError } = useLoad(() => call<Note[]>('GET', `/notes?${qs}`), ['notes', 'topics'], [view.kind, view.topic, view.sort, q]);
  const topicsLoad = useLoad(() => call<Topic[]>('GET', '/tasks/topics'), ['topics']);
  const topics = topicsLoad.value ?? [];
  useResetWhenGone(view.topic, topicsLoad.value?.filter((t) => t.knowledge + t.notes > 0 || t.total === 0).map((t) => t.name), () => keep({ ...view, topic: '' }));
  // how many each tab holds (of the topic shown), on its label
  const counts = useLoad(() => call<Note[]>('GET', `/notes?limit=5000&topic=${encodeURIComponent(view.topic)}`), ['notes'], [view.topic]).value;
  const count = (k: NoteKind) => (counts ?? []).filter((n) => n.kind === k).length;
  const openQs = (counts ?? []).filter((n) => n.kind === 'question' && n.status === 'open').length;
  // opened on one note from elsewhere (⌘K, a link): its tab
  useEffect(() => {
    if (!focus) return;
    setSelected(focus);
    void call<Note>('GET', `/notes/${focus}`).then(
      (n) => n.kind !== view.kind && keep({ ...view, kind: n.kind }),
      () => undefined,
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [focus]);
  const list = value ?? [];
  const meaning = useLoad(() => call<Meaning>('GET', '/notes/meaning'), ['meaning']);
  const near = useNear(q, view.topic, meaning.value?.state).filter((n) => !list.some((l) => l.id === n.id));
  // the note open stays open when it leaves what is shown (a question answered, moved to another
  // tab, another topic): read alone
  const listed = list.find((n) => n.id === selected) ?? null;
  const alone = useLoad(() => (selected && !listed ? call<Note>('GET', `/notes/${selected}`) : Promise.resolve(null)), ['notes'], [selected, !!listed]).value;
  const current = listed ?? (alone && alone.id === selected ? alone : null);

  const kind = NOTE_KINDS.find((k) => k.id === view.kind)!;
  const [newTitle, setNewTitle] = useState('');
  // the topic a new one gets: the one shown, else picked here
  const [newTopic, setNewTopic] = useState(view.topic);
  useEffect(() => setNewTopic(view.topic), [view.topic]);
  const create = async () => {
    const title = newTitle.trim();
    if (!title) return;
    try {
      const n = await call<Note>('POST', '/notes', { title, kind: view.kind, topic: newTopic.trim() || undefined });
      setNewTitle('');
      setSelected(n.id);
      await reload();
    } catch (e) {
      setError((e as Error).message);
    }
  };

  // questions: the open ones, then those answered, then those the assistant took back, under
  // their own heads
  const open = view.kind === 'question' ? list.filter((n) => n.status === 'open') : [];
  const answered = view.kind === 'question' ? list.filter((n) => n.status === 'answered') : [];
  const withdrawn = view.kind === 'question' ? list.filter((n) => n.status === 'withdrawn') : [];
  const row = (n: Note | NearNote) => (
    <li key={n.id} className={`task-row ${n.id === selected ? 'active' : ''} ${n.status === 'answered' || n.status === 'withdrawn' ? 'note-done' : ''}`}>
      <button type="button" className="task-row-main" aria-current={n.id === selected || undefined} onClick={() => setSelected(n.id)}>
        <span className="task-row-title">
          <span className="ref-no">{n.ref}</span>
          {n.title}
        </span>
        {'passage' in n && n.passage && <span className="note-passage">{n.passage}</span>}
        <span className="task-row-meta">
          {/* close in meaning: from every tab, so each says which it is of */}
          {'passage' in n && <span className="note-kind">{NOTE_KINDS.find((k) => k.id === n.kind)?.one}</span>}
          {n.kind === 'question' && n.asked && <span className="note-kind note-open">Waiting for you</span>}
          {n.recurrences > 1 && <span className="text-warn">×{n.recurrences}</span>}
          {n.stale && <span className="text-warn">may be stale</span>}
          {n.topic && <span>{n.topic}</span>}
          {n.status === 'answered' && n.answer && <span className="note-answer-line">{firstLine(n.answer)}</span>}
          {n.hidden && (
            <span className="note-hidden" title="Hidden from the AI: it never reads this one">
              hidden from AI
            </span>
          )}
          <ByMark by={n.createdBy} />
        </span>
      </button>
    </li>
  );

  return (
    <div className={`split ${selected ? 'split-has-detail' : ''}`}>
      <div className="split-list">
        <div className="seg notes-tabs" role="tablist" aria-label="Kind">
          {NOTE_KINDS.map((k) => (
            <button key={k.id} type="button" role="tab" title={k.about} className={view.kind === k.id ? 'on' : ''} aria-selected={view.kind === k.id} onClick={() => keep({ ...view, kind: k.id })}>
              {k.label}
              {/* questions: how many are open (the rest are answered) */}
              {counts && (
                <span className="notes-tab-count" title={k.id === 'question' ? `${openQs} open, ${count('question') - openQs} answered` : undefined}>
                  {k.id === 'question' ? openQs : count(k.id)}
                </span>
              )}
            </button>
          ))}
        </div>
        <div className="tasks-bar">
          <input className="tasks-search notes-search" aria-label="Find notes" placeholder={meaning.value?.state === 'ready' ? 'Words, or a question in your own words…' : `Find ${kind.label.toLowerCase()}…`} value={q} spellCheck={false} onChange={(e) => setQ(e.target.value)} />
        </div>
        <MeaningLine m={meaning.value} onChanged={meaning.reload} onError={setError} />
        <div className="tasks-bar">
          <select aria-label="Show topic" value={view.topic} onChange={(e) => keep({ ...view, topic: e.target.value })}>
            <option value="">Every topic</option>
            {/* the topics with notes; one with nothing at all is here too, to delete */}
            {topics
              .filter((t) => t.knowledge + t.notes > 0 || t.total === 0)
              .map((t) => (
                <option key={t.name} value={t.name}>
                  {t.name}
                  {t.knowledge + t.notes === 0 ? ' (empty)' : ''}
                </option>
              ))}
          </select>
          <select aria-label="Sort" value={view.sort} onChange={(e) => keep({ ...view, sort: e.target.value })}>
            {SORTS.map((s) => (
              <option key={s.id} value={s.id}>
                {s.label}
              </option>
            ))}
          </select>
        </div>
        {view.topic && <TopicTools key={view.topic} name={view.topic} topics={topics} onRenamed={(n) => keep({ ...view, topic: n })} onDeleted={() => keep({ ...view, topic: '' })} onError={setError} />}
        <form
          className="tasks-new notes-new"
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
        >
          <input aria-label={`New ${kind.one}`} placeholder={kind.placeholder} value={newTitle} onChange={(e) => setNewTitle(e.target.value)} />
          <input aria-label="Its topic" className="notes-new-topic" list="notes-new-topics" placeholder="Topic (optional)" value={newTopic} onChange={(e) => setNewTopic(e.target.value)} />
          <datalist id="notes-new-topics">
            {topics.map((t) => (
              <option key={t.name} value={t.name} />
            ))}
          </datalist>
          <button className="btn-primary btn-sm" disabled={!newTitle.trim()}>
            Add
          </button>
        </form>
        <ErrorLine error={error} />
        <Duplicates kind={view.kind} onMerged={(id) => setSelected(id)} onError={setError} />
        {value && list.length === 0 && near.length > 0 ? null : value && list.length === 0 ? (
          <Blank title={q ? `No ${kind.one} has those words` : `No ${kind.label.toLowerCase()} yet`}>
            {kind.about}. Add one above, or let the assistant: what it learns waits in your inbox for your yes.
          </Blank>
        ) : view.kind === 'question' ? (
          <>
            {open.length > 0 && <div className="tasks-group-head">Open · {open.length}</div>}
            <ul className="tasks-rows">{open.map(row)}</ul>
            {answered.length > 0 && <div className="tasks-group-head">Answered · {answered.length}</div>}
            <ul className="tasks-rows">{answered.map(row)}</ul>
            {withdrawn.length > 0 && <div className="tasks-group-head">Withdrawn · {withdrawn.length}</div>}
            <ul className="tasks-rows">{withdrawn.map(row)}</ul>
          </>
        ) : (
          <ul className="tasks-rows">{list.map(row)}</ul>
        )}
        {near.length > 0 && (
          <>
            <div className="tasks-group-head">Close in meaning, from every tab · {near.length}</div>
            <ul className="tasks-rows">{near.map(row)}</ul>
          </>
        )}
      </div>
      <div className="split-detail">
        {current ? (
          <NoteDetail key={current.id} n={current} hidden={!listed} topics={topics} onBack={() => setSelected(null)} />
        ) : (
          <Blank title={selected ? 'Not in this list' : 'Pick one'}>{selected ? 'It does not match what is shown.' : 'Its text, its topic, and a question’s answer open here.'}</Blank>
        )}
      </div>
    </div>
  );
}

/** The notes close in meaning to what is typed, once the typing rests: of every kind, since a
 *  question in one's own words does not know which tab its answer is in. */
function useNear(q: string, topic: string, state: Meaning['state'] | undefined): NearNote[] {
  const [found, setFound] = useState<{ q: string; notes: NearNote[] }>({ q: '', notes: [] });
  const asked = q.trim();
  const ready = state === 'ready' || state === 'reading';
  useEffect(() => {
    if (!asked || !ready) return;
    let current = true;
    const t = setTimeout(() => {
      // failing, the notes with the words are still shown
      call<NearNote[]>('GET', `/notes/near?${new URLSearchParams({ q: asked, topic })}`).then(
        (notes) => current && setFound({ q: asked, notes }),
        () => undefined,
      );
    }, 250);
    return () => {
      current = false;
      clearTimeout(t);
    };
  }, [asked, topic, ready]);
  // what was found for other words is not shown under these
  return ready && asked && found.q === asked ? found.notes : [];
}

const mb = (bytes: number) => Math.round(bytes / 1e6);

/** Search by meaning, under the search box: what it is and what it takes while it is off, how
 *  far it is while it gets ready, and a small way out when it is on. */
function MeaningLine({ m, onChanged, onError }: { m: Meaning | null; onChanged: () => void; onError: (e: string) => void }) {
  const off = useArmedConfirm();
  if (!m || !m.supported) return null;
  const set = async (on: boolean) => {
    try {
      await call('POST', '/notes/meaning', { on });
      onChanged();
    } catch (e) {
      onError((e as Error).message);
    }
  };
  const turnOff = (
    <button type="button" className="btn-ghost btn-sm" title="Deletes the model from this Mac. Your notes stay." onClick={() => (off.isArmed('off') ? void set(false) : off.arm('off'))} onMouseLeave={off.disarm} onBlur={off.disarm}>
      {off.showsArmed('off') ? confirmLabel('delete the model') : 'Turn off'}
    </button>
  );
  if (m.state === 'off')
    return (
      <div className="notes-meaning">
        <span>Find notes by asking in your own words, not only by exact words. Downloads a {mb(m.size)} MB model once; your notes stay on this Mac.</span>
        <button type="button" className="btn-sm" onClick={() => void set(true)}>
          Turn on
        </button>
      </div>
    );
  if (m.state === 'error')
    return (
      <div className="notes-meaning">
        <span className="text-warn" role="status">
          Search by meaning is not ready: {m.error}
        </span>
        <button type="button" className="btn-sm" onClick={() => void set(true)}>
          Try again
        </button>
        {turnOff}
      </div>
    );
  return (
    <div className="notes-meaning">
      <span role="status">
        {m.state === 'downloading' ? `Downloading the model: ${mb(m.got)} of ${mb(m.size)} MB` : m.state === 'reading' ? `Reading your notes: ${m.read} of ${m.toRead}` : 'Also finds notes by meaning'}
      </span>
      {turnOff}
    </div>
  );
}

const firstLine = (t: string) => t.split('\n').find((l) => l.trim()) ?? '';

/** A skill's name from a title: a name it already gives (`sls-log-triage`), else its words
 *  joined by `-`; empty when it has none in Latin letters (the user names it). */
function skillName(title: string): string {
  const given = title.match(/[a-z][a-z0-9]*(?:-[a-z0-9]+)+/i)?.[0];
  if (given) return given.toLowerCase();
  return (title.toLowerCase().match(/[a-z0-9]+/g) ?? []).slice(0, 5).join('-');
}

function NoteDetail({ n: kept, hidden, topics, onBack }: { n: Note; hidden: boolean; topics: Topic[]; onBack: () => void }) {
  const { item: n, save, error, setError } = useSaver(kept, (change) => call('PATCH', `/notes/${kept.id}`, change));
  const del = useArmedConfirm();
  const title = useDraft(n.title, (v) => (v.trim() ? save({ title: v }) : (setError('A note needs a title.'), 'reset')));
  const topic = useDraft(n.topic ?? '', (v) => save({ topic: v }));
  const question = n.kind === 'question';
  // what it is, made something else: a standing order becomes an instruction (followed every
  // time), steps for a kind of work a skill; the note goes once that is there
  const [toInstructions, setToInstructions] = useState(false);
  const moveToInstructions = async () => {
    const scope = n.topic ? 'topic' : 'global';
    try {
      const all = await call<{ scope: string; name: string | null; body: string }[]>('GET', '/rules/instructions');
      const there = all.find((i) => i.scope === scope && (scope === 'global' || (i.name ?? '').toLowerCase() === (n.topic ?? '').toLowerCase()))?.body.trim() ?? '';
      const block = n.body.trim() ? `${n.title}\n${n.body.trim()}` : n.title;
      await call('POST', '/rules/instructions', { scope, name: n.topic ?? '', body: there ? `${there}\n\n${block}` : block });
      await call('DELETE', `/notes/${n.id}?reason=${encodeURIComponent(`Moved to your instructions${n.topic ? ` for ${n.topic}` : ''}`)}`);
      onBack();
      openAiPage('rules');
    } catch (e) {
      setError((e as Error).message);
    }
  };
  const [asSkill, setAsSkill] = useState<string | null>(null);
  const makeSkill = async () => {
    const name = (asSkill ?? '').trim();
    if (!name) return;
    try {
      const s = await call<{ id: string }>('POST', '/agents/skills', { name, description: n.title, body: n.body });
      await call('DELETE', `/notes/${n.id}?reason=${encodeURIComponent(`Made into the skill ${name}`)}`);
      onBack();
      openAiPage('skills', s.id);
    } catch (e) {
      setError((e as Error).message);
    }
  };

  return (
    <div className="task-detail">
      <div className="task-detail-top">
        <button type="button" className="btn-ghost btn-sm task-back" onClick={onBack}>
          ← Notes
        </button>
        <RefChip short={n.ref} />
        <span className="grow" />
        {!question && (
          <>
            <button type="button" className="btn-ghost btn-sm" title="What you want followed every time belongs in your instructions" onClick={() => setToInstructions((v) => !v)}>
              Move to instructions
            </button>
            <button type="button" className="btn-ghost btn-sm" title="Steps to follow for a kind of work belong in a skill: every session can follow it, and you call it as a prompt" onClick={() => setAsSkill(asSkill === null ? skillName(n.title) : null)}>
              Make it a skill
            </button>
          </>
        )}
        <button
          type="button"
          className={`btn-ghost btn-sm btn-danger ${del.showsArmed('d') ? 'btn-on' : ''}`}
          title="Moves it to the recycle bin: restorable for 30 days"
          onBlur={del.disarm}
          onClick={async () => {
            if (!del.isArmed('d')) return del.arm('d');
            try {
              await call('DELETE', `/notes/${n.id}`);
              onBack();
            } catch (e) {
              setError((e as Error).message);
            }
          }}
        >
          {del.showsArmed('d') ? confirmLabel('delete it') : 'Delete'}
        </button>
      </div>
      {toInstructions && (
        <div className="status mem-to-skill">
          <span className="grow">Adds it to your instructions {n.topic ? `for ${n.topic}` : 'for every session'}, followed every time as written; this one then goes to the recycle bin.</span>
          <button type="button" className="btn-primary btn-sm" onClick={() => void moveToInstructions()}>
            Move it
          </button>
          <button type="button" className="btn-ghost btn-sm" onClick={() => setToInstructions(false)}>
            Cancel
          </button>
        </div>
      )}
      {asSkill !== null && (
        <div className="status mem-to-skill">
          <label htmlFor="note-skill-name" className="m-0">
            Skill name
          </label>
          <input id="note-skill-name" className="mono" value={asSkill} placeholder="sls-log-triage" onChange={(e) => setAsSkill(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && void makeSkill()} />
          <button type="button" className="btn-primary btn-sm" disabled={!asSkill.trim()} onClick={() => void makeSkill()}>
            Make it
          </button>
          <span className="hint m-0">Its title becomes what the skill is for, its text the procedure; this one then goes to the recycle bin.</span>
        </div>
      )}
      <textarea className="task-title-input" aria-label="Title" rows={1} {...title} onKeyDown={(e) => e.key === 'Enter' && (e.preventDefault(), (e.target as HTMLTextAreaElement).blur())} />
      <ErrorLine error={error} />
      {hidden && <div className="hint m-0 task-hidden">Not in the list as it is shown now; it stays open here until you leave it.</div>}
      {n.stale && (
        <div className="status warn task-ask" role="status">
          <span>May be stale: it {n.stale}. Update it, or delete it.</span>
        </div>
      )}
      {n.asked && (
        <div className="status warn task-ask" role="status">
          <span className="grow">The assistant asked you this; it waits in the inbox. Answer it there (with its options) or write the answer below.</span>
          <button type="button" className="btn-secondary btn-sm" onClick={() => openAiPage('inbox')}>
            Open the inbox
          </button>
        </div>
      )}
      <div className="task-fields">
        <label htmlFor="note-kind">Kind</label>
        <select id="note-kind" value={n.kind} onChange={(e) => void save({ kind: e.target.value })}>
          {NOTE_KINDS.map((k) => (
            <option key={k.id} value={k.id}>
              {k.one.replace(/^./, (c) => c.toUpperCase())}
            </option>
          ))}
        </select>
        <label htmlFor="note-topic">Topic</label>
        <input id="note-topic" list="note-topics" placeholder="No topic" {...topic} onKeyDown={(e) => e.key === 'Enter' && (e.target as HTMLInputElement).blur()} />
        <datalist id="note-topics">
          {topics.map((t) => (
            <option key={t.name} value={t.name} />
          ))}
        </datalist>
        <span className="task-fields-label">AI</span>
        <label className="check m-0 task-wide" title="The assistant never reads it, nor learns it is there">
          <input type="checkbox" checked={n.hidden} onChange={(e) => void save({ hidden: e.target.checked })} />
          Hide it from the AI assistant
        </label>
      </div>
      <label htmlFor="note-body">{question ? 'What is known so far' : n.kind === 'lesson' ? 'What went wrong, and the rule it became' : n.kind === 'knowledge' ? 'What to know' : 'The note'}</label>
      <MarkdownField id="note-body" label={question ? 'What is known so far' : 'The note'} value={n.body} save={(v) => save({ body: v })} rows={question ? 5 : 10} placeholder={question ? 'The context, what was tried, where to look' : 'The whole of it'} />
      {question && (
        <>
          <div className="note-answer-head">
            <label htmlFor="note-answer" className="m-0">
              Answer
            </label>
            {n.status === 'answered' ? (
              <span className="note-kind note-answered">Answered</span>
            ) : n.status === 'withdrawn' ? (
              <span className="note-kind note-answered" title="The assistant took the question back: no answer is needed">
                Withdrawn
              </span>
            ) : (
              <span className="note-kind note-open">{n.asked ? 'Waiting for you' : 'Open'}</span>
            )}
            {n.status === 'answered' && n.answeredBy && (
              <span className="faint">
                by {byWord(n.answeredBy)} {n.answeredAt && when(n.answeredAt)}
              </span>
            )}
            <span className="grow" />
            {(n.status === 'answered' || n.status === 'withdrawn') && (
              <button type="button" className="btn-ghost btn-sm" title="Open again: its answer stays, as a draft" onClick={() => void save({ status: 'open' })}>
                Open again
              </button>
            )}
            {n.status === 'open' && n.answer.trim() !== '' && (
              <button type="button" className="btn-secondary btn-sm" onClick={() => void save({ status: 'answered' })}>
                Mark answered
              </button>
            )}
          </div>
          <MarkdownField id="note-answer" label="Answer" value={n.answer} save={(v) => save({ answer: v })} rows={5} placeholder="Written in, it is answered" />
        </>
      )}
      <div className="task-meta faint">
        Written by {byWord(n.createdBy)} {when(n.createdAt)} · changed {when(n.updatedAt)}
        {n.recurrences > 1 && <> · learned {n.recurrences} times</>}
      </div>
    </div>
  );
}

const NOT_SAME = 'conduit.notes.notSame.v1';

/** A merge the user can take back, as the server keeps it. */
interface MergeRecord {
  id: string;
  at: string;
  into: { short: string; title: string; kind: string };
  notes: { short: string; title: string; kind: string }[];
}

/** Notes of this tab that may say the same, in groups where each is like every other: the user
 *  ticks those that go into the one kept (the newest unless another is picked; its text first,
 *  the others' added below), or sets the group aside as different (remembered on this device,
 *  until another note joins it). Merged notes are kept, and Merged recently takes a merge back. */
function Duplicates({ kind, onMerged, onError }: { kind: NoteKind; onMerged: (id: string) => void; onError: (e: string) => void }) {
  const groups = useLoad(() => call<Note[][]>('GET', '/notes/duplicates'), ['notes']).value ?? [];
  const merges = useLoad(() => call<MergeRecord[]>('GET', '/notes/merges'), ['notes']).value ?? [];
  const [open, setOpen] = useState(false);
  const [showMerged, setShowMerged] = useState(false);
  const [busy, setBusy] = useState('');
  const [said, setSaid] = useState('');
  // what an undo said belongs to the tab it was done in
  useEffect(() => setSaid(''), [kind]);
  const [kept, setKept] = useState<Record<string, string>>({});
  const [ticked, setTicked] = useState<Record<string, string[]>>({});
  const [apart, setApart] = useState<string[]>(() => {
    try {
      return JSON.parse(localStorage.getItem(NOT_SAME) ?? '[]');
    } catch {
      return [];
    }
  });
  // oldest first, as the server gives them: a group of two keeps the key a pair had before
  const key = (g: Note[]) => g.map((n) => n.id).join('|');
  const shown = groups.filter((g) => g[0]?.kind === kind && !apart.includes(key(g)));
  const recent = merges.filter((m) => (m.notes[0]?.kind ?? m.into.kind) === kind);
  if (!shown.length && !recent.length && !said) return null;
  const setAside = (g: Note[]) => {
    const next = [...apart, key(g)];
    setApart(next);
    try {
      localStorage.setItem(NOT_SAME, JSON.stringify(next));
    } catch {
      /* set aside for this visit */
    }
  };
  // the note kept in each group (the newest unless the user picks another) and those ticked to
  // go into it: nothing is ticked until the user ticks it
  const keptOf = (g: Note[]) => g.find((n) => n.id === kept[key(g)]) ?? g[g.length - 1];
  const tickedOf = (g: Note[]) => (ticked[key(g)] ?? []).filter((id) => id !== keptOf(g).id && g.some((n) => n.id === id));
  const tick = (g: Note[], id: string, on: boolean) => {
    const now = (ticked[key(g)] ?? []).filter((t) => t !== id);
    setTicked({ ...ticked, [key(g)]: on ? [...now, id] : now });
  };
  const merge = async (g: Note[]) => {
    const into = keptOf(g);
    setBusy(key(g));
    setSaid('');
    try {
      await call<{ note: Note; merge: string }>('POST', '/notes/merge', { from: tickedOf(g), into: into.id });
      onMerged(into.id);
    } catch (e) {
      onError((e as Error).message);
    } finally {
      setBusy('');
    }
  };
  const undo = async (m: MergeRecord) => {
    setBusy(m.id);
    setSaid('');
    try {
      const r = await call<{ restored: Note[]; into: Note | null; whole: boolean }>('POST', `/notes/merges/${encodeURIComponent(m.id)}/undo`, {});
      const back = r.restored.map((n) => n.ref).join(', ');
      // the note kept was changed since: the notes are back, but their text could not be told apart there
      setSaid(r.whole ? `${back} ${r.restored.length > 1 ? 'are' : 'is'} back.` : `${back} ${r.restored.length > 1 ? 'are' : 'is'} back; ${m.into.short} was changed since, so the text it took in is still there too.`);
      if (r.restored[0]) onMerged(r.restored[0].id);
    } catch (e) {
      onError((e as Error).message);
    } finally {
      setBusy('');
    }
  };
  const notes = shown.reduce((sum, g) => sum + g.length, 0);
  return (
    <>
      {shown.length > 0 && (
        <div className="status warn notes-dups">
          <span className="grow">
            {shown.length === 1 ? `${notes} notes` : `${shown.length} groups of notes`} may say the same thing.
          </span>
          <button type="button" className="btn-secondary btn-sm" aria-expanded={open} onClick={() => setOpen((o) => !o)}>
            {open ? 'Hide' : 'Review'}
          </button>
          {open && (
            <ul className="notes-dup-list">
              {shown.map((g) => {
                const into = keptOf(g);
                const chosen = tickedOf(g);
                return (
                  <li key={key(g)}>
                    <div className="notes-dup-rows grow">
                      {g.map((n) => {
                        const keep = n.id === into.id;
                        return (
                          <div key={n.id} className="notes-dup-row">
                            <label className="notes-dup-pick">
                              <input type="checkbox" aria-label={`Merge ${n.ref}`} disabled={keep} checked={!keep && chosen.includes(n.id)} onChange={(e) => tick(g, n.id, e.target.checked)} />
                              <span className="ref-no">{n.ref}</span>
                              <span className="notes-dup-title">
                                {n.title}
                                {n.body.trim() && <span className="faint notes-dup-body">{n.body.trim().slice(0, 140)}</span>}
                              </span>
                            </label>
                            <label className="notes-dup-keep faint">
                              <input type="radio" name={`keep-${key(g)}`} aria-label={`Keep ${n.ref}`} checked={keep} onChange={() => setKept({ ...kept, [key(g)]: n.id })} />
                              Keep
                            </label>
                          </div>
                        );
                      })}
                    </div>
                    <button type="button" className="btn-primary btn-sm" disabled={busy === key(g) || chosen.length === 0} title={chosen.length ? `The ticked notes are added to ${into.ref} and leave the list; Merged recently takes it back` : 'Tick the notes that say the same as the one kept'} onClick={() => void merge(g)}>
                      {chosen.length ? `Merge ${chosen.length} into ${into.ref}` : `Tick notes to merge into ${into.ref}`}
                    </button>
                    <button type="button" className="btn-ghost btn-sm" onClick={() => setAside(g)}>
                      Not the same
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
      {(recent.length > 0 || said) && (
        <div className="notes-merged faint">
          {recent.length > 0 && (
            <button type="button" className="btn-ghost btn-sm" aria-expanded={showMerged} onClick={() => setShowMerged((o) => !o)}>
              Merged recently · {recent.length}
            </button>
          )}
          {said && <span role="status">{said}</span>}
          {showMerged && recent.length > 0 && (
            <ul className="notes-dup-list">
              {recent.map((m) => (
                <li key={m.id}>
                  <span className="grow">
                    {m.notes.map((n) => n.short).join(', ')} into {m.into.short} “{m.into.title}” · {when(m.at)}
                  </span>
                  <button type="button" className="btn-secondary btn-sm" disabled={busy === m.id} onClick={() => void undo(m)}>
                    Undo
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </>
  );
}
