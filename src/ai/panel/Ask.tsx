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
  /** pages of files: `F3P16` */
  pages: { ref: string; file: number; n: number; name: string; label: string; seen: boolean }[];
  writer: string;
  seconds: number;
}
export const WRITERS = [
  { id: 'claude', label: 'Claude' },
  { id: 'codex', label: 'Codex' },
];
const counted = (n: number, what: string) => `${n} ${what}${n === 1 ? '' : 's'}`;
export const nameOf = (id: string) => WRITERS.find((w) => w.id === id)?.label ?? id;

/** The search box, which also asks: Enter (or Ask) has the user's own Claude or Codex answer from
 *  the notes and files, above the list. Each sentence names the notes and pages that say it,
 *  checked by Conduit. */
export function AskBar({ q, setQ, topic, placeholder, onOpen }: { q: string; setQ: (q: string) => void; topic: string; placeholder: string; onOpen: (id: string) => void }) {
  const rules = useLoad(() => call<{ values: Record<string, unknown> }>('GET', '/rules'), ['rules']);
  const writer = String(rules.value?.values['ask.writer'] ?? 'claude');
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
        <div className="ask-who">
          <span>Ask sends your question and what it finds in your notes and files to {nameOf(writer)}.</span>
          <select aria-label="Who answers" value={writer} onChange={(e) => pick(e.target.value)}>
            {WRITERS.map((w) => (
              <option key={w.id} value={w.id}>
                {w.label}
              </option>
            ))}
          </select>
          <button type="button" className="btn-secondary btn-sm" disabled={!!asking} onClick={() => openAiPage('web', q.trim())}>
            Ask the web instead
          </button>
        </div>
      )}
      {asking && (
        <div className="ask-answer ask-waiting">
          <span role="status">{nameOf(writer)} is reading what was found…</span>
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

/** A source as it is named: a note's number; a file's, with its page. */
const shown = (a: Answer, ref: string) => {
  const p = a.pages.find((x) => x.ref === ref);
  return p ? `F${p.file} ${p.label}` : ref;
};

/** The answer as a note: the sentences found in the notes, each with where it is from. */
function asNote(a: Answer): string {
  const said = a.sentences.flatMap((s) => {
    const from = s.sources.filter((x) => x.found).map((x) => {
      const p = a.pages.find((y) => y.ref === x.ref);
      return p ? `${p.name}, ${p.label}` : x.ref;
    });
    return from.length ? [`- ${s.text} (${from.join(', ')})`] : [];
  });
  return said.join('\n');
}

function Said({ a, topic, onOpen, onClose }: { a: Answer; topic: string; onOpen: (id: string) => void; onClose: () => void }) {
  const [quotes, setQuotes] = useState(false);
  const draft = asNote(a);
  const titleOf = (ref: string) => a.read.find((n) => n.ref === ref)?.title ?? a.pages.find((p) => p.ref === ref)?.name ?? '';
  const open = (ref: string) => {
    const n = a.read.find((x) => x.ref === ref);
    if (n) onOpen(n.id);
    else openAiPage('sources', ref);
  };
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
                <button key={x.ref} type="button" className="ref-chip" title={`Open ${shown(a, x.ref)}: ${titleOf(x.ref)}`} onClick={() => open(x.ref)}>
                  {shown(a, x.ref)}
                </button>
              ))}
            </span>
            {!checked && <span className="ask-warn">Not found in your notes or files: check it yourself</span>}
            {checked && s.sources.every((x) => !x.found || a.pages.some((p) => p.ref === x.ref && p.seen)) && <span className="ask-warn">Read from a picture: check it against the page</span>}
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
          <b>{a.sentences.length ? 'Not in your notes or files:' : 'Your notes and files do not say.'}</b> {a.missing}
        </div>
      )}
      <div className="ask-foot">
        <span>
          {nameOf(a.writer)} read {[a.read.length && counted(a.read.length, 'note'), a.pages.length && counted(a.pages.length, 'page')].filter(Boolean).join(' and ') || 'nothing'} in {a.seconds} s
        </span>
        {draft && (
          <span className="ask-actions">
            <button type="button" className="btn-secondary btn-sm" aria-expanded={quotes} onClick={() => setQuotes(!quotes)}>
              {quotes ? 'Hide the original words' : 'Show the original words'}
            </button>
            <Keep title={a.question} body={draft} topic={topic} onOpen={onOpen} />
          </span>
        )}
      </div>
    </section>
  );
}

/** The answer kept as a draft, once: then a way to it. */
export function Keep({ title, body, topic, onOpen }: { title: string; body: string; topic: string; onOpen: (id: string) => void }) {
  const [kept, setKept] = useState<{ note?: string; inbox?: string } | null>(null);
  const [error, setError] = useState('');
  if (kept)
    return (
      <button type="button" className="btn-secondary btn-sm" onClick={() => (kept.inbox ? openAiPage('inbox') : onOpen(kept.note!))}>
        {kept.inbox ? 'In your Inbox: open it' : 'Kept: open it'}
      </button>
    );
  const keep = () =>
    void call<{ note?: string; inbox?: string }>('POST', '/notes/draft', { kind: 'knowledge', title, body, topic: topic || undefined }).then(
      (k) => (setKept(k), setError('')),
      (e: Error) => setError(e.message),
    );
  return (
    <>
      <button type="button" className="btn-secondary btn-sm" title="Goes to your Inbox, to change and approve; the sentences whose words were not found are left out" onClick={keep}>
        Keep as a draft
      </button>
      {error && <span className="text-warn">{error}</span>}
    </>
  );
}
