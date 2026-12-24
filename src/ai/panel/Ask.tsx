import { useEffect, useRef, useState } from 'react';
import { call, openAiPage } from './api';
import { ErrorLine, useLoad } from './ui';

interface Source {
  ref: string;
  quote: string;
  /** the words are in the note */
  found: boolean;
}
interface Answer {
  question: string;
  sentences: { text: string; sources: Source[] }[];
  missing: string;
  read: { ref: string; id: string; title: string }[];
  writer: string;
  seconds: number;
}
const WRITERS = [
  { id: 'claude', label: 'Claude' },
  { id: 'codex', label: 'Codex' },
];
const nameOf = (id: string) => WRITERS.find((w) => w.id === id)?.label ?? id;

/** The search box, which also asks: Enter (or Ask) has the user's own Claude or Codex answer from
 *  the notes, above the list. Each sentence names the notes that say it, checked by Conduit. */
export function AskBar({ q, setQ, topic, placeholder, onOpen }: { q: string; setQ: (q: string) => void; topic: string; placeholder: string; onOpen: (id: string) => void }) {
  const rules = useLoad(() => call<Record<string, unknown>>('GET', '/rules'), ['rules']);
  const writer = String(rules.value?.['ask.writer'] ?? 'claude');
  const [answer, setAnswer] = useState<Answer | null>(null);
  const [error, setError] = useState('');
  const [asking, setAsking] = useState('');
  const turn = useRef<AbortController | null>(null);
  const stop = () => {
    turn.current?.abort();
    turn.current = null;
    setAsking('');
  };
  // left while it answers: its program stops too
  useEffect(() => () => turn.current?.abort(), []);
  const ask = async () => {
    const question = q.trim();
    if (!question) return;
    stop();
    const mine = new AbortController();
    turn.current = mine;
    setAsking(question);
    setAnswer(null);
    setError('');
    try {
      const a = await call<Answer>('POST', '/notes/ask', { q: question, topic }, mine.signal);
      if (turn.current === mine) setAnswer(a);
    } catch (e) {
      if (turn.current === mine) setError((e as Error).message);
    }
    if (turn.current === mine) stop();
  };
  const pick = (id: string) => void call('PATCH', '/rules', { 'ask.writer': id }).then(rules.reload, (e: Error) => setError(e.message));
  return (
    <>
      <form
        className="ask-bar"
        onSubmit={(e) => {
          e.preventDefault();
          void ask();
        }}
      >
        <input className="tasks-search" aria-label="Find notes" placeholder={placeholder} value={q} spellCheck={false} onChange={(e) => setQ(e.target.value)} />
        <button className="btn-secondary" disabled={!q.trim() || !!asking}>
          Ask
        </button>
      </form>
      {q.trim() && (
        <label className="ask-who">
          <span>Ask sends your question and the notes it finds to</span>
          <select aria-label="Who answers" value={writer} onChange={(e) => pick(e.target.value)}>
            {WRITERS.map((w) => (
              <option key={w.id} value={w.id}>
                {w.label}
              </option>
            ))}
          </select>
        </label>
      )}
      {asking && (
        <div className="ask-answer ask-waiting">
          <span role="status">{nameOf(writer)} is reading your notes…</span>
          <button type="button" className="btn-ghost btn-sm" onClick={stop}>
            Stop
          </button>
        </div>
      )}
      <ErrorLine error={error || rules.error} />
      {answer && <Said a={answer} topic={topic} onOpen={onOpen} onClose={() => setAnswer(null)} />}
    </>
  );
}

/** The answer as a note: the sentences found in the notes, each with where it is from. */
function asNote(a: Answer): string {
  const said = a.sentences.flatMap((s) => {
    const from = s.sources.filter((x) => x.found).map((x) => x.ref);
    return from.length ? [`- ${s.text} (${from.join(', ')})`] : [];
  });
  return said.join('\n');
}

function Said({ a, topic, onOpen, onClose }: { a: Answer; topic: string; onOpen: (id: string) => void; onClose: () => void }) {
  const [quotes, setQuotes] = useState(false);
  const [kept, setKept] = useState<{ note?: string; inbox?: string } | null>(null);
  const [error, setError] = useState('');
  const draft = asNote(a);
  const keep = () =>
    void call<{ note?: string; inbox?: string }>('POST', '/notes/draft', { kind: 'knowledge', title: a.question, body: draft, topic: topic || undefined }).then(
      (k) => (setKept(k), setError('')),
      (e: Error) => setError(e.message),
    );
  const note = (ref: string) => a.read.find((n) => n.ref === ref);
  return (
    <section className="ask-answer" aria-label="Answer">
      <div className="ask-head">
        <h3>{a.question}</h3>
        <button type="button" className="btn-ghost btn-sm" onClick={onClose}>
          Close
        </button>
      </div>
      {a.sentences.map((s, i) => {
        const checked = s.sources.some((x) => x.found);
        return (
          <div key={i} className={checked ? 'ask-said' : 'ask-said ask-unsure'}>
            <span>{s.text}</span>
            <span className="ask-refs">
              {s.sources.map((x) => (
                <button key={x.ref} type="button" className="ref-chip" title={`Open ${x.ref}: ${note(x.ref)?.title ?? ''}`} onClick={() => note(x.ref) && onOpen(note(x.ref)!.id)}>
                  {x.ref}
                </button>
              ))}
            </span>
            {!checked && <span className="ask-warn">Not found in your notes: check it yourself</span>}
            {quotes &&
              s.sources
                .filter((x) => x.found)
                .map((x) => (
                  <q key={x.ref} className="ask-quote">
                    {x.quote}
                  </q>
                ))}
          </div>
        );
      })}
      {(a.missing || !a.sentences.length) && (
        <div className="ask-missing">
          <b>{a.sentences.length ? 'Not in your notes:' : 'Your notes do not say.'}</b> {a.missing}
        </div>
      )}
      <div className="ask-foot">
        <span>
          {nameOf(a.writer)} read {a.read.length} {a.read.length === 1 ? 'note' : 'notes'} in {a.seconds} s
        </span>
        {draft && (
          <span className="ask-actions">
            <button type="button" className="btn-secondary btn-sm" aria-expanded={quotes} onClick={() => setQuotes(!quotes)}>
              {quotes ? 'Hide the original words' : 'Show the original words'}
            </button>
            {kept ? (
              <button type="button" className="btn-secondary btn-sm" onClick={() => (kept.inbox ? openAiPage('inbox') : onOpen(kept.note!))}>
                {kept.inbox ? 'In your Inbox: open it' : 'Kept: open it'}
              </button>
            ) : (
              <button type="button" className="btn-secondary btn-sm" title="Goes to your Inbox, to change and approve; the sentences not found in your notes are left out" onClick={keep}>
                Keep as a draft
              </button>
            )}
          </span>
        )}
      </div>
      <ErrorLine error={error} />
    </section>
  );
}
